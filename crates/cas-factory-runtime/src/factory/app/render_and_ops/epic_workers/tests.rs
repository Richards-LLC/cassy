use super::*;
use crate::factory::relay_token::worker_tests::EpicWorkerTestHooks;
use crate::factory_isolation::WORKER_CLEANUP_STAGED;
use cas_types::{Task, TaskStatus};
use tempfile::TempDir;

// app-test #[tokio::test]
pub async fn dead_pane_recycle_reports_and_retries_retirement_failure_cas_f501() {
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    for busy in [true, false] {
        let project = env.home().join(if busy { "busy" } else { "shutdown-failure" });
        std::fs::create_dir_all(&project).unwrap();
        let cas_dir = crate::store::init_cas_dir(&project).unwrap();
        let agents = open_agent_store(&cas_dir).unwrap();
        let mut agent = cas_types::Agent::new_with_role("old-id".into(), "dead-worker".into(), cas_types::AgentRole::Worker);
        agent.pid = Some(i32::MAX as u32);
        cas_runtime::process_liveness::stamp_pid_fingerprint(&mut agent, i32::MAX as u32);
        agent.last_heartbeat = chrono::Utc::now() - chrono::Duration::hours(1);
        agents.register(&agent).unwrap();
        let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
        if busy {
            conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        } else {
            conn.execute_batch("CREATE TRIGGER fail_retirement BEFORE UPDATE OF status ON agents
                    WHEN NEW.status = 'shutdown'
                    BEGIN SELECT RAISE(ABORT, 'injected retirement failure'); END;").unwrap();
        }
        let mut app = FactoryApp::for_test_at(cas_dir.clone());
        let result = {
            let _budget = cas_store::wait_budget::bound_waits_for(std::time::Duration::from_millis(1));
            app.shutdown_worker_for_recycle("dead-worker").await
        };
        let status_before_retry: String = conn.query_row("SELECT status FROM agents WHERE id = ?", [&agent.id], |row| row.get(0)).unwrap();
        conn.execute_batch(if busy { "ROLLBACK" } else { "DROP TRIGGER fail_retirement" }).unwrap();
        let (done, receive) = std::sync::mpsc::channel();
        crate::factory::daemon::runtime::store_worker::global().submit("retirement retry sentinel", move || { done.send(()).unwrap(); });
        receive.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        app.join_worker_worktree_cleanups();
        result.unwrap();
        assert!(app.error_message.as_deref().is_some_and(|error| error.contains(&agent.id)));
        if !busy {
            assert_eq!(status_before_retry, "stale", "failed shutdown falls back to stale");
        }
        assert_eq!(agents.get(&agent.id).unwrap().status, cas_types::AgentStatus::Shutdown);
    }
}

// app-test #[test]
pub fn exit_joins_held_cleanup_before_releasing_name_cas_af63() {
    use std::sync::mpsc;
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (release, held) = mpsc::channel::<()>();
    let handle = std::thread::spawn(move || {
        let _ = held.recv();
        CrashCleanupOutcome { worktree: None }
    });
    let (returned, observe) = mpsc::channel();
    let gate = std::thread::spawn(move || {
        let returned_before_release = observe.recv_timeout(std::time::Duration::from_secs(2)).is_ok();
        drop(release);
        returned_before_release
    });
    let mut app = FactoryApp::for_test_at(_env.home().join("project/.cas"));
    app.register_worker_cleanup(WorkerCleanupJob::new("held-worker".into(), handle));
    app.join_worker_worktree_cleanups();
    let _ = returned.send(());
    assert!(!gate.join().unwrap(), "exit returned while cleanup still held");
    assert!(!app.worker_worktree_cleanups_pending());
    assert!(!app.crash_cleanup_pending("held-worker"));
}

// app-test #[tokio::test]
pub async fn staged_cleanup_adoption_waits_for_file_commit_cas_c35a() {
    for legacy in [false, true] {
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let root = crate::store::init_cas_dir(&env.home().join("project")).unwrap();
        let store = open_agent_store(&root).unwrap();
        let mut agent = cas_types::Agent::new("pending-stage-id".into(), "pending-stage".into());
        agent.metadata.insert("clone_path".into(), root.join("worktrees/pending-stage").display().to_string());
        store.register(&agent).unwrap();
        let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        conn.execute_batch("CREATE TRIGGER fail_cleanup_mark BEFORE UPDATE ON agents
                WHEN NEW.metadata LIKE '%shutdown_target_cleanup_staged%'
                BEGIN SELECT RAISE(ABORT, 'fixture: stage mark refused'); END;").unwrap();
        assert!(FactoryApp::stage_dead_worker_cleanup(&root, std::slice::from_ref(&agent)).is_err());
        conn.execute_batch("DROP TRIGGER fail_cleanup_mark").unwrap();
        let mut app = FactoryApp::for_test_at(root.clone());
        if legacy {
            let path = std::fs::read_dir(root.join("worker-cleanups/incoming")).unwrap().next().unwrap().unwrap().path();
            let mut request: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            request.as_object_mut().unwrap().remove("staging_complete");
            std::fs::write(path, serde_json::to_vec(&request).unwrap()).unwrap();
            // An old unmarked intent gets one registry read. Its negative
            // result must survive later ticks, just like a new pending file.
            app.resume_deferred_worker_cleanups();
            assert!(!app.worker_worktree_cleanups_pending());
        }
        // A database mark alone must not make an incomplete file adoptable.
        // It also must not strand the file when the staging call is retried.
        agent.metadata.insert(WORKER_CLEANUP_STAGED.into(), "true".into());
        store.update(&agent).unwrap();
        app.resume_deferred_worker_cleanups();
        assert!(!app.worker_worktree_cleanups_pending(), "adoption must use file readiness, not reread the database mark");
        FactoryApp::stage_dead_worker_cleanup(&root, std::slice::from_ref(&agent)).unwrap();
        app.resume_deferred_worker_cleanups();
        assert!(app.worker_worktree_cleanups_pending(), "a retry must commit the existing intent even if its database mark is set");
        app.join_worker_worktree_cleanups();
        assert_eq!(std::fs::read_dir(root.join("worker-cleanups/incoming")).unwrap().count(), 0);
    }
}

// app-test #[tokio::test]
pub async fn idle_cleanup_queue_is_not_reopened_every_tick() {
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let root = crate::store::init_cas_dir(&env.home().join("project")).unwrap();
    let incoming = root.join("worker-cleanups/incoming");
    std::fs::create_dir_all(&incoming).unwrap();
    let settled = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    std::fs::File::open(&incoming).unwrap().set_modified(settled).unwrap();
    let lock = root.join("worker-cleanups/.staging.lock");
    let mut app = FactoryApp::for_test_at(root.clone());
    app.poll_worker_worktree_cleanups();
    std::fs::remove_file(&lock).unwrap();
    // A minute of 10 ms control ticks on an idle queue.
    for _ in 0..6_000 { app.poll_worker_worktree_cleanups(); }
    assert!(!lock.exists(), "an unchanged idle queue must not be locked or written each tick");

    let request = DeferredWorkerCleanup {
        occurrence: uuid::Uuid::new_v4().to_string(),
        agent: cas_types::Agent::new("queued-id".into(), "queued-worker".into()),
        additional_agents: Vec::new(), tasks: Vec::new(), worktree: None, staging_complete: Some(true),
        sweep_candidate_refs: false,
    };
    request.persist_at(&incoming.join(format!("{}.json", request.occurrence))).unwrap();
    app.poll_worker_worktree_cleanups();
    assert!(app.worker_worktree_cleanups_pending(), "a new queue entry is still adopted on the next tick");
    app.join_worker_worktree_cleanups();
}

// app-test #[tokio::test]
pub async fn restart_replays_deferred_cleanup_intent_cas_af63<W: EpicWorkerTestHooks>() {
    use crate::bounded_process::Command;
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let repo = env.home().join("project");
    std::fs::create_dir(&repo).unwrap();
    for args in [vec!["init", "-q"], vec!["config", "user.name", "Fixture"],
        vec!["config", "user.email", "fixture@example.invalid"]] {
        assert!(Command::new("git").args(args).current_dir(&repo).status().unwrap().success());
    }
    std::fs::write(repo.join(".gitignore"), "target/\n").unwrap();
    assert!(Command::new("git").args(["add", ".gitignore"]).current_dir(&repo).status().unwrap().success());
    assert!(Command::new("git").args(["commit", "-qm", "fixture"]).current_dir(&repo).status().unwrap().success());
    let root = crate::store::init_cas_dir(&repo).unwrap();
    let mut manager = WorktreeManager::new(&repo, crate::worktree::WorktreeConfig {
        enabled: true, base_path: root.join("worktrees").to_string_lossy().into_owned(),
        branch_prefix: "factory/".into(), auto_merge: false,
        cleanup_on_close: false, promote_entries_on_merge: false,
    }).unwrap();
    for (name, disposition) in [
        ("held-wip", "wip"), ("held-unowned", "unowned"), ("dead-recycle", "duplicates"), ("dead-shutdown", "staged"), ("stage-retry", "retry"), ("stage-upgrade", "upgrade"),
        ("interrupted-worker", "interrupted"), ("failed-worker", "error"),
    ] {
        manager.create_for_worker(name).unwrap();
        let plan = manager.worker_removal_plan(name).unwrap();
        let worker = plan.worktree.path.clone();
        let mut agent = cas_types::Agent::new(format!("{name}-id"), name.into());
        agent.metadata.insert("clone_path".into(), worker.display().to_string());
        let mut tasks = Vec::new();
        if disposition == "wip" {
            let mut task = Task::new("unfinished-task".into(), "Still working".into());
            task.assignee = Some(agent.id.clone());
            task.status = TaskStatus::InProgress;
            tasks.push(task);
        }
        if disposition == "unowned" {
            let target = crate::factory_scratch::worker_target_dir(&worker);
            std::fs::create_dir_all(&target).unwrap();
            std::fs::write(target.join("unverified.log"), "preserve").unwrap();
        }
        if disposition == "retry" || disposition == "upgrade" {
            let agents = open_agent_store(&root).unwrap();
            agent.role = cas_types::AgentRole::Worker;
            agent.status = cas_types::AgentStatus::Stale;
            agent.pid = Some(i32::MAX as u32);
            cas_runtime::process_liveness::stamp_pid_fingerprint(&mut agent, i32::MAX as u32);
            agent.last_heartbeat = chrono::Utc::now() - chrono::Duration::hours(1);
            agents.register(&agent).unwrap();
            let mut sibling = agent.clone();
            sibling.id = format!("{name}-other-id");
            sibling.metadata.insert("clone_path".into(), root.join("worktrees/other-checkout").display().to_string());
            agents.register(&sibling).unwrap();
            let mut task = Task::new(format!("{name}-task"), "Still working".into());
            task.assignee = Some(agent.id.clone());
            task.status = TaskStatus::InProgress;
            let tasks = crate::store::open_task_store_cached(&root).unwrap();
            tasks.add(&task).unwrap();
            // Reconstruct a partial batch through the actual staging API.
            FactoryApp::stage_dead_worker_cleanup(&root, std::slice::from_ref(&agent)).unwrap();
            let incoming = root.join("worker-cleanups/incoming");
            let mut original = std::fs::read_dir(&incoming).unwrap().next().unwrap().unwrap().path();
            if disposition == "upgrade" {
                // Before stable IDs/file readiness, a failed metadata mark
                // left a random-ID intent behind. Retry must reuse it.
                let mut legacy: serde_json::Value = serde_json::from_slice(&std::fs::read(&original).unwrap()).unwrap();
                let occurrence = uuid::Uuid::new_v4().to_string();
                legacy["occurrence"] = occurrence.clone().into();
                legacy.as_object_mut().unwrap().remove("staging_complete");
                let path = incoming.join(format!("{occurrence}.json"));
                std::fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
                std::fs::remove_file(original).unwrap();
                original = path;
                let mut current = agents.get(&agent.id).unwrap();
                current.metadata.remove(WORKER_CLEANUP_STAGED);
                agents.update(&current).unwrap();
            }
            let captured = std::fs::read(&original).unwrap();
            let saved = root.join("worker-cleanups/saved");
            std::fs::rename(&incoming, &saved).unwrap();
            std::fs::write(&incoming, "not a directory").unwrap();
            let failed = cas_recovery::dead_workers::retire_dead_worker_for_shutdown(&root, name, None);
            std::fs::remove_file(&incoming).unwrap();
            std::fs::rename(saved, &incoming).unwrap();
            assert!(failed.is_err(), "an undurable snapshot must fail shutdown");
            assert_eq!(tasks.get(&task.id).unwrap().assignee, task.assignee, "failed staging retains WIP bindings");
            cas_recovery::dead_workers::retire_dead_worker_for_shutdown(&root, name, None).unwrap();
            assert_eq!(std::fs::read_dir(&incoming).unwrap().count(), 2, "partial retry stages each registration once");
            let mut before: serde_json::Value = serde_json::from_slice(&captured).unwrap();
            let mut after: serde_json::Value = serde_json::from_slice(&std::fs::read(original).unwrap()).unwrap();
            before.as_object_mut().unwrap().remove("staging_complete");
            after.as_object_mut().unwrap().remove("staging_complete");
            assert_eq!(after, before, "retry must not overwrite original task facts");
            let mut app = FactoryApp::for_test_at(root.clone());
            for _ in 0..2 { app.resume_deferred_worker_cleanups(); app.join_worker_worktree_cleanups(); }
            continue;
        }
        if disposition == "duplicates" || disposition == "staged" {
            let agents = open_agent_store(&root).unwrap();
            agent.role = cas_types::AgentRole::Worker;
            agent.pid = Some(i32::MAX as u32);
            cas_runtime::process_liveness::stamp_pid_fingerprint(&mut agent, i32::MAX as u32);
            agent.status = if disposition == "staged" { cas_types::AgentStatus::Stale } else { cas_types::AgentStatus::Shutdown };
            agent.last_heartbeat = chrono::Utc::now() - chrono::Duration::hours(1);
            agents.register(&agent).unwrap();
            let mut sibling = agent.clone();
            sibling.id = format!("{name}-sibling-registration");
            sibling.registered_at += chrono::Duration::seconds(1);
            sibling.last_heartbeat += chrono::Duration::seconds(1);
            agents.register(&sibling).unwrap();
            let matching: Vec<_> = agents.list(None).unwrap().into_iter().filter(|row| row.name == name).collect();
            let mut task = Task::new(format!("{name}-task"), "Still working".into());
            task.assignee = Some(matching[1].id.clone());
            task.status = TaskStatus::InProgress;
            crate::store::open_task_store_cached(&root).unwrap().add(&task).unwrap();
            drop(crate::factory_target_cache::owner::acquire(&root, &worker).unwrap().unwrap());
            let target = crate::factory_scratch::worker_target_dir(&worker);
            let proof = target.join("worker-check.log");
            std::fs::write(&proof, "preserve").unwrap();
            let mut app = FactoryApp::for_test_at(root.clone());
            if disposition == "staged" {
                cas_recovery::dead_workers::retire_dead_worker_for_shutdown(&root, name, None).unwrap();
                assert_eq!(std::fs::read_dir(root.join("worker-cleanups/incoming")).unwrap().count(), 1,
                    "registrations sharing one checkout must stage one cleanup with all owner facts");
                let parked = crate::store::open_task_store_cached(&root).unwrap().get(&task.id).unwrap();
                assert!(parked.assignee.is_none(), "MCP cleanup releases the binding after capturing it");
                app.shutdown_worker(name, true).await.unwrap();
                let (done, receive) = std::sync::mpsc::channel();
                crate::factory::daemon::runtime::store_worker::submit_write("staged cleanup sentinel", move || {
                    let _ = done.send(());
                    Ok::<_, String>(())
                });
                receive.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
                app.poll_worker_worktree_cleanups();
            } else {
                app.shutdown_worker_for_recycle(name).await.unwrap();
            }
            // The batch has one immutable intent for this shared checkout.
            for _ in 0..2 { app.poll_worker_worktree_cleanups(); app.join_worker_worktree_cleanups(); }
            assert!(proof.is_file(), "{disposition}: original WIP facts must protect retired output");
            app.resume_deferred_worker_cleanups();
            assert!(!app.worker_worktree_cleanups_pending(), "completed holds do not replay");
            continue;
        }
        let request = DeferredWorkerCleanup {
            occurrence: uuid::Uuid::new_v4().to_string(), agent, additional_agents: Vec::new(), tasks,
            staging_complete: None,
            sweep_candidate_refs: false,
            worktree: Some((plan.worktree, if disposition == "error" {
                // A missing repository makes worktree removal return an I/O error.
                repo.join("missing-repository")
            } else { plan.repo_root })),
        };
        let path = request.path(&root);
        let mut first = FactoryApp::for_test_at(root.clone());
        if disposition == "interrupted" {
            // A crash after intent persistence, before the job runs.
            request.persist(&root).unwrap();
            assert!(path.is_file(), "an interrupted job keeps its intent");
        } else {
            first.start_worker_cleanup(request);
            first.join_worker_worktree_cleanups();
            if disposition == "error" {
                assert!(path.is_file(), "I/O errors keep their recovery intent");
                std::fs::remove_file(path).unwrap();
                continue;
            }
            assert!(worker.exists(), "{name}: deliberate holds preserve output");
            if disposition == "unowned" {
                // pin: ownership refusal must preserve the fixture evidence bytes exactly.
                assert_eq!(std::fs::read_to_string(crate::factory_scratch::worker_target_dir(&worker).join("unverified.log")).unwrap(), "preserve");
            }
            assert!(!path.exists(), "{name}: a deliberate hold must complete its intent");
        }
        drop(first);
        let mut restarted = FactoryApp::for_test_at(root.clone());
        restarted.resume_deferred_worker_cleanups();
        if disposition == "interrupted" {
            assert!(restarted.crash_cleanup_pending(name), "startup restores the name fence");
            restarted.join_worker_worktree_cleanups();
            assert!(!worker.exists(), "restart finishes interrupted cleanup");
            assert!(!path.exists(), "completed recovery removes its intent");
            assert!(!restarted.crash_cleanup_pending(name));
        } else {
            assert!(!restarted.worker_worktree_cleanups_pending(), "completed holds do not replay");
        }
        restarted.resume_deferred_worker_cleanups();
        assert!(!restarted.worker_worktree_cleanups_pending(), "a completed intent replays only once");
    }
}

/// Shutdown must give control back while Git inside target retirement is held.
/// The same name cannot be relaunched underneath that outstanding cleanup.
#[cfg(unix)]
// app-test #[tokio::test]
pub async fn held_worktree_cleanup_leaves_control_and_reserves_name_cas_f9f7() {
    use std::io::{Read, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::mpsc;
    use std::time::Duration;

    for dead in [false, true] {
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let repo = env.home().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git").args(args)
            .current_dir(&repo).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    };
    git(&["init", "-q"]);
    git(&["config", "user.name", "Fixture"]);
    git(&["config", "user.email", "fixture@example.invalid"]);
    std::fs::write(repo.join(".gitignore"), "target/\n").unwrap();
    git(&["add", ".gitignore"]);
    git(&["commit", "--allow-empty", "-qm", "fixture"]);
    let cas = crate::store::init_cas_dir(&repo).unwrap();
    let mut manager = WorktreeManager::new(&repo, crate::worktree::WorktreeConfig {
        enabled: true, base_path: cas.join("worktrees").to_string_lossy().into_owned(),
        branch_prefix: "factory/".into(), auto_merge: false,
        cleanup_on_close: false, promote_entries_on_merge: false,
    }).unwrap();
    let name = "held-cleanup";
    manager.create_for_worker(name).unwrap();
    let worker = manager.worker_removal_plan(name).unwrap().worktree.path;
    drop(crate::factory_target_cache::owner::acquire(&cas, &worker).unwrap().unwrap());
    let target = crate::factory_scratch::worker_target_dir(&worker);
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("worker-check.log"), "preserve proof").unwrap();
    let agents = open_agent_store(&cas).unwrap();
    let mut agent = cas_types::Agent::new("fixture-agent".into(), name.into());
    agent.role = cas_types::AgentRole::Worker;
    if dead {
        agent.pid = Some(i32::MAX as u32);
        cas_runtime::process_liveness::stamp_pid_fingerprint(&mut agent, i32::MAX as u32);
        agent.status = cas_types::AgentStatus::Shutdown;
    }
    agent.metadata.insert("clone_path".into(), worker.display().to_string());
    agents.register(&agent).unwrap();
    let entered = env.home().join("entered");
    let release = env.home().join("release");
    for path in [&entered, &release] {
        let path = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    }
    let monitor = env.home().join("fsmonitor");
    std::fs::write(&monitor, format!(
        "#!/bin/sh\nif mkdir '{}' 2>/dev/null; then\nprintf x > '{}'\nread signal < '{}'\nfi\nprintf 'token\\0'\n",
        env.home().join("once").display(), entered.display(), release.display(),
    )).unwrap();
    std::fs::set_permissions(&monitor, std::fs::Permissions::from_mode(0o700)).unwrap();
    git(&["config", "extensions.worktreeConfig", "true"]);
    git(&["-C", worker.to_str().unwrap(), "config", "--worktree", "core.fsmonitor", monitor.to_str().unwrap()]);
    let (returned_tx, returned_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (entered_tx, entered_rx) = mpsc::channel();
    let gate = std::thread::spawn(move || {
        std::fs::File::open(entered).unwrap().read_exact(&mut [0]).unwrap();
        entered_tx.send(()).unwrap();
        // This is a responsiveness deadline, not a sleep to order the test.
        // On the old path it releases Git so the failing test cannot hang.
        let returned_while_held = returned_rx.recv_timeout(Duration::from_secs(2)).is_ok();
        if returned_while_held { let _ = release_rx.recv_timeout(Duration::from_secs(10)); }
        std::fs::File::create(release).unwrap().write_all(b"continue\n").unwrap();
        returned_while_held
    });
    let mut app = FactoryApp::for_test_at(cas.clone());
    app.set_worktree_manager_for_test(manager);
    if !dead {
    let pty = cas_mux::Pty::spawn(name, cas_mux::PtyConfig {
        command: "/bin/sleep".into(), args: vec!["300".into()],
        cwd: Some(worker.clone()), env: vec![], env_remove: vec![], rows: 24, cols: 80,
    }).unwrap();
    app.adopt_worker_pane_for_test(cas_mux::Pane::with_pty(
        name, cas_mux::PaneKind::Worker, pty, 24, 80, cas_mux::SupervisorCli::Codex,
    ).unwrap());
    }
    app.shutdown_worker(name, true).await.unwrap();
    let (flushed_tx, flushed_rx) = mpsc::channel();
    crate::factory::daemon::runtime::store_worker::submit_write("cleanup regression sentinel", move || {
        let _ = returned_tx.send(());
        let _ = flushed_tx.send(());
        Ok::<_, String>(())
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        app.poll_worker_worktree_cleanups();
        if entered_rx.try_recv().is_ok() { break; }
        assert!(std::time::Instant::now() < deadline, "retirement reached the held Git call");
        std::thread::park_timeout(Duration::from_millis(1));
    }
    let recovery_path = app.worktree_cleanup_jobs.first().and_then(|job| job.recovery_path.clone());
    let intent_durable = recovery_path.as_ref().is_some_and(|path| path.is_file());
    let reserved = app.crash_cleanup_pending(name);
    let _ = release_tx.send(());
    let lane_free = gate.join().unwrap();
    flushed_rx.recv_timeout(Duration::from_secs(10)).expect("store write lane finishes after release");
    assert!(lane_free, "dead={dead}: target retirement blocked the store write lane");
    assert!(intent_durable, "cleanup intent must be durable before retirement I/O");
    let recovery_path = recovery_path.unwrap();
    if dead {
        let mut queued = agent.clone();
        queued.id = format!("{}-next", agent.id);
        agents.register(&queued).unwrap();
        FactoryApp::stage_dead_worker_cleanup(&cas, std::slice::from_ref(&queued)).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !app.worktree_cleanup_jobs[0].handle.is_finished() {
            assert!(std::time::Instant::now() < deadline, "released cleanup finishes before handoff");
            std::thread::park_timeout(Duration::from_millis(1));
        }
        app.poll_worker_worktree_cleanups();
        assert!(app.crash_cleanup_pending(name), "the next queued cleanup inherits the name fence in the same pass");
    }
    assert!(reserved, "a late cleanup must not remove a same-name replacement");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while app.worker_worktree_cleanups_pending() && std::time::Instant::now() < deadline {
        app.poll_worker_worktree_cleanups();
        std::thread::park_timeout(Duration::from_millis(1));
    }
    assert_eq!(worker.exists(), dead, "dead registrations retain their checkout; live shutdown reclaims it");
    assert!(!target.exists(), "target retirement finishes before checkout removal");
    assert!(!recovery_path.exists(), "successful cleanup removes its recovery intent");
    assert!(!app.crash_cleanup_pending(name), "completed cleanup releases the name");
    assert_eq!(app.worktree_manager().unwrap().worker_removal_plan(name).is_none(), !dead);
    }
}

// app-test #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
pub async fn cas_50713_stale_reset_releases_cloud_then_replacement_starts_without_claim_lost<W: EpicWorkerTestHooks>() {
    use std::sync::{Arc, Mutex};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    for (initial_owner, unregistered) in [("old-session", false), ("old-session", true),
        ("new-session", false), ("new-session", true)] {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let (_temp, cas_dir) = seeded_cas_dir();
        let server = MockServer::start().await;
        let holder = Arc::new(Mutex::new(Some(initial_owner.to_string())));
        let state = Arc::clone(&holder);
        let originally_renewed = chrono::Utc::now();
        Mock::given(wiremock::matchers::path_regex("^/api/agents/tasks/"))
            .respond_with(move |request: &wiremock::Request| {
                let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap_or_default();
                let caller = body["agent_id"].as_str().unwrap_or_default();
                let action = request.url.path().rsplit('/').next().unwrap();
                let mut owner = state.lock().unwrap();
                let lock = |id: &str| serde_json::json!({
                    "id":"lock-id", "task_id":"cas-reset", "agent_id":id, "status":"active",
                    "expires_at":(chrono::Utc::now()+chrono::Duration::minutes(10)).to_rfc3339(),
                    "renewed_at":originally_renewed.to_rfc3339(), "renewal_count":0, "epoch":1,
                    "claim_reason":null
                });
                let (status, answer) = match action {
                    "lock" => (200, serde_json::json!({"lock":owner.as_deref().map(lock)})),
                    "release" => {
                        if owner.as_deref() == Some(caller) { *owner = None; }
                        (200, serde_json::json!({"status":"success"}))
                    }
                    "claim" if owner.as_deref().is_some_and(|id| id != caller) => (409,
                        serde_json::json!({"error":"already_claimed", "owner_agent_id":owner.clone(),
                            "expires_at":(chrono::Utc::now()+chrono::Duration::minutes(10)).to_rfc3339()})),
                    "claim" => {
                        *owner = Some(caller.into());
                        (200, serde_json::json!({"status":"success", "result":"claimed", "lock":lock(caller)}))
                    }
                    "renew" => (200, serde_json::json!({"lock":lock(caller)})),
                    _ => (404, serde_json::json!({"error":"unexpected route"})),
                };
                ResponseTemplate::new(status).set_body_json(answer)
            }).mount(&server).await;
        std::fs::write(
            cas_dir.join("config.toml"),
            r#"[project]
    canonical_id = "github.com/acme/widget"
    [verification]
    enabled = false
    "#,
        )
        .unwrap();
        std::fs::write(
            cas_dir.join("cloud.json"),
            serde_json::json!({
                "endpoint":server.uri(), "token":"test-token"
            })
            .to_string(),
        )
        .unwrap();
        let tasks = open_task_store_cached(&cas_dir).unwrap();
        let mut task = task_with("cas-reset", Some("dead-worker"), TaskStatus::InProgress);
        task.notes = "Prior WIP must survive reset".into();
        tasks.add(&task).unwrap();
        let agents = open_agent_store(&cas_dir).unwrap();
        let mut old = cas_types::Agent::new("old-session".into(), "dead-worker".into());
        agents.register(&old).unwrap();
        agents.try_claim(&task.id, &old.id, 600, None).unwrap();
        old.status = cas_types::AgentStatus::Shutdown;
        old.pid = None;
        old.last_heartbeat = chrono::Utc::now() - chrono::Duration::minutes(20);
        agents.register(&old).unwrap();
        if unregistered { agents.unregister(&old.id).unwrap(); }
        agents
            .register(&cas_types::Agent::new(
                "new-session".into(),
                "replacement".into(),
            ))
            .unwrap();
        let root = cas_dir.clone();
        assert!(
            tokio::task::spawn_blocking(move || assign_task_to_new_worker(
                &root,
                "cas-reset",
                "replacement"
            ))
            .await
            .unwrap()
        );
        if initial_owner == "old-session" {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while holder.lock().unwrap().is_some() {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            }).await.expect("background cloud release must settle the retired owner");
        }
        assert_eq!(
            holder.lock().unwrap().as_deref(),
            if initial_owner == "old-session" {
                None
            } else {
                Some("new-session")
            },
            "reset must release only retired cloud owners, preserving a concurrent replacement"
        );
        assert!(
            tasks
                .get(&task.id)
                .unwrap()
                .notes
                .contains("Prior WIP must survive reset")
        );
        W::start(&cas_dir, "new-session", &task.id, Some(true)).await.unwrap();
        assert_eq!(holder.lock().unwrap().as_deref(), Some("new-session"));
        let root = cas_dir.clone();
        let report = tokio::task::spawn_blocking(move || {
            crate::cloud::peer_claims::renew_agent_claims(&root, "new-session")
        })
        .await
        .unwrap();
        assert!(report.conflicts.is_empty());
        assert!(
            !crate::store::open_prompt_queue_store(&cas_dir)
                .unwrap()
                .peek_all(100)
                .unwrap()
                .iter()
                // pin: this alarm class is the externally observed false-conflict regression.
                .any(|row| row.prompt.contains("PEER CLAIM LOST"))
        );
    }
}

fn seeded_cas_dir() -> (TempDir, std::path::PathBuf) {
    let temp = TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    (temp, cas_dir)
}

fn task_with(id: &str, assignee: Option<&str>, status: TaskStatus) -> Task {
    let mut t = Task::new(id.to_string(), format!("title {id}"));
    t.assignee = assignee.map(str::to_string);
    t.status = status;
    t
}

// app-test #[test]
pub fn targeted_shutdown_selects_every_same_session_duplicate_identity() {
    let worker = |id: &str, session: &str| {
        let mut agent = cas_types::Agent::new(id.into(), "knowledge-worker".into());
        agent.role = cas_types::AgentRole::Worker;
        agent.factory_session = Some(session.into());
        agent
    };
    let rows = vec![
        worker("parent", "factory-a"),
        worker("nested-1", "factory-a"),
        worker("nested-2", "factory-a"),
        worker("other-factory", "factory-b"),
    ];

    let selected =
        worker_registry_rows_for_shutdown(&rows, "knowledge-worker", Some("factory-a"));
    let ids: std::collections::HashSet<_> =
        selected.iter().map(|agent| agent.id.as_str()).collect();
    assert_eq!(
        ids,
        std::collections::HashSet::from(["parent", "nested-1", "nested-2"])
    );
}

// app-test #[test]
pub fn worker_has_open_tasks_true_when_assigned_and_not_closed() {
    let (_temp, cas_dir) = seeded_cas_dir();
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    store
        .add(&task_with("t-open", Some("agent-a"), TaskStatus::Open))
        .unwrap();

    assert!(worker_has_open_tasks(&cas_dir, "agent-a", &[]));
}

// app-test #[test]
pub fn worker_has_open_tasks_true_for_in_progress() {
    let (_temp, cas_dir) = seeded_cas_dir();
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    store
        .add(&task_with(
            "t-inprog",
            Some("agent-b"),
            TaskStatus::InProgress,
        ))
        .unwrap();

    assert!(worker_has_open_tasks(&cas_dir, "agent-b", &[]));
}

// app-test #[test]
pub fn worker_has_open_tasks_false_when_only_closed_tasks() {
    let (_temp, cas_dir) = seeded_cas_dir();
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    store
        .add(&task_with("t-done", Some("agent-c"), TaskStatus::Closed))
        .unwrap();

    assert!(!worker_has_open_tasks(&cas_dir, "agent-c", &[]));
}

// app-test #[test]
pub fn worker_has_open_tasks_false_when_open_task_belongs_to_other_agent() {
    let (_temp, cas_dir) = seeded_cas_dir();
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    store
        .add(&task_with("t-other", Some("agent-other"), TaskStatus::Open))
        .unwrap();

    assert!(!worker_has_open_tasks(&cas_dir, "agent-d", &[]));
}

fn claimed_qa_fixture(cas_dir: &std::path::Path) -> cas_types::QaPass {
    let store = open_task_store_cached(cas_dir).unwrap();
    let mut task = task_with("cas-qa3172", Some("dead-reviewer"), TaskStatus::InProgress);
    task.labels.push("qa-pass".to_string());
    task.notes = "prior review evidence".into();
    task.branch = Some("factory/prior-review".into());
    store.add(&task).unwrap();
    let now = chrono::Utc::now();
    let opened = cas_store::open_qa_pass(
        cas_dir,
        &cas_store::NewQaPass {
            task_id: "cas-delivery3172",
            implementer_agent_id: "implementer",
            branch: "factory/implementer",
            bound_head: "aaaa1111",
            deadline_at: now + chrono::Duration::minutes(45),
            max_rounds: 3,
        },
        now,
    )
    .unwrap();
    let cas_store::QaPassOpen::Dispatched(pass) = opened else {
        panic!("new round");
    };
    cas_store::set_qa_task(cas_dir, &pass.id, "cas-qa3172").unwrap();
    cas_store::claim_qa_pass(cas_dir, "cas-delivery3172", "dead-reviewer", now).unwrap()
}

fn assert_pending_qa(cas_dir: &std::path::Path, before: &cas_types::QaPass) {
    let pass = cas_store::latest_qa_pass(cas_dir, &before.task_id, chrono::Utc::now()).unwrap().unwrap();
    assert_eq!(pass.id, before.id);
    assert_eq!(pass.round, before.round);
    assert_eq!(pass.deadline_at, before.deadline_at);
    assert_eq!(pass.state, cas_types::QaPassState::Pending);
    assert!(pass.reviewer_agent_id.is_none());
}

// app-test #[tokio::test]
pub async fn spawn_workers_replaces_dead_qa_reviewer_same_round_cas_3172<W: EpicWorkerTestHooks>() {
    use cas_store::SpawnQueueStore;
    use rmcp::handler::server::wrapper::Parameters;
    let mut guard = crate::test_env_guard::TestEnvGuard::temp_home();
    let bin = guard.home().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    crate::test_paths::warm_stub(
        &bin.join("codex"),
        "#!/bin/sh\nprintf 'codex-cli 0.0.0-test\\n'\n",
    );
    let auth = guard.home().join(".codex/auth.json");
    std::fs::create_dir_all(auth.parent().unwrap()).unwrap();
    std::fs::write(auth, "{}").unwrap();
    guard.set(
        "PATH",
        format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        ),
    );
    let (_temp, cas_dir) = seeded_cas_dir();
    let before = claimed_qa_fixture(&cas_dir);
    let agents = open_agent_store(&cas_dir).unwrap();
    agents
        .register(&cas_types::Agent::new_with_role(
            "supervisor-id".into(),
            "supervisor".into(),
            cas_types::AgentRole::Supervisor,
        ))
        .unwrap();
    let service = W::new(&cas_dir, "supervisor-id");
    let req = serde_json::from_value(serde_json::json!({"action":"spawn_workers", "task_id":"cas-qa3172", "count":1, "cli":"codex"})).unwrap();
    service.factory_request(Parameters(req)).await.expect("MCP accepts replacement spawn");
    let queue = crate::store::open_spawn_queue_store(&cas_dir).unwrap();
    let queued = queue.peek(1).unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].task_id.as_deref(), Some("cas-qa3172"));
    // The PTY boot is omitted; invoke exactly the preassignment seam that
    // early registration and finish_worker_spawn call with the queued id.
    assert!(assign_task_to_new_worker(&cas_dir, queued[0].task_id.as_deref().unwrap(), "replacement-reviewer"));
    assert_pending_qa(&cas_dir, &before);
    let task = open_task_store_cached(&cas_dir).unwrap().get("cas-qa3172").unwrap();
    assert_eq!(task.status, TaskStatus::Open);
    assert_eq!(task.assignee.as_deref(), Some("replacement-reviewer"));
    assert!(task.notes.contains("prior review evidence"));
    assert_eq!(task.branch.as_deref(), Some("factory/prior-review"));
    agents
        .register(&cas_types::Agent::new_with_role(
            "replacement-id".into(),
            "replacement-reviewer".into(),
            cas_types::AgentRole::Worker,
        ))
        .unwrap();
    W::start(&cas_dir, "replacement-id", "cas-qa3172", None)
        .await
        .expect("replacement starts same round now, not at deadline");
    let pass = cas_store::latest_qa_pass(&cas_dir, &before.task_id, chrono::Utc::now())
        .unwrap()
        .unwrap();
    assert_eq!(pass.id, before.id);
    assert_eq!(pass.deadline_at, before.deadline_at);
    assert_eq!(pass.reviewer_agent_id.as_deref(), Some("replacement-reviewer"));
}

// app-test #[test]
pub fn qa_claim_tracks_shutdown_and_aborted_preassignment_cas_3172() {
    for aborted in [false, true] {
        let (_temp, cas_dir) = seeded_cas_dir();
        let before = claimed_qa_fixture(&cas_dir);
        if aborted { release_preassign_if_bound(&cas_dir, "cas-qa3172", "dead-reviewer"); }
        else { assert_eq!(release_worker_task_bindings(&cas_dir, "dead-reviewer", &[]), 1); }
        assert_pending_qa(&cas_dir, &before);
        assert_eq!(open_task_store_cached(&cas_dir).unwrap().get("cas-qa3172").unwrap().assignee, None);
    }
}

// app-test #[test]
pub fn qa_claim_survives_live_holder_and_mismatched_cleanup_cas_3172() {
    let (_temp, cas_dir) = seeded_cas_dir();
    let before = claimed_qa_fixture(&cas_dir);
    open_agent_store(&cas_dir)
        .unwrap()
        .register(&cas_types::Agent::new_with_role(
            "live-id".into(),
            "dead-reviewer".into(),
            cas_types::AgentRole::Worker,
        ))
        .unwrap();
    assert!(!assign_task_to_new_worker(
        &cas_dir,
        "cas-qa3172",
        "replacement"
    ));
    release_preassign_if_bound(&cas_dir, "cas-qa3172", "other-worker");
    let pass = cas_store::latest_qa_pass(&cas_dir, &before.task_id, chrono::Utc::now()).unwrap().unwrap();
    assert_eq!(pass.state, cas_types::QaPassState::Claimed);
    assert_eq!(pass.reviewer_agent_id.as_deref(), Some("dead-reviewer"));
}

fn spawn_result_for_test(name: &str, cwd: &std::path::Path) -> crate::factory::app::WorkerSpawnResult {
    crate::factory::app::WorkerSpawnResult {
        worker_name: name.into(), cwd: cwd.into(), cas_root: None, worktree: None,
        worktree_created: false, target_seed: None, target_seed_warning: None,
    }
}

/// A failed launch must not leave the task held by a worker that never
/// existed, nor arm its prompt for a later launch of the same name.
// app-test #[test]
pub fn failed_launch_releases_its_task_and_startup_prompt() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (temp, cas_dir) = seeded_cas_dir();
    let store = open_task_store_cached(&cas_dir).unwrap();
    store.add(&task_with("cas-fail", None, TaskStatus::Open)).unwrap();
    let mut app = FactoryApp::for_test_at(cas_dir);
    // An occupied pane name fails the launch before it consumes the prompt.
    let pty = cas_mux::Pty::spawn("ghost", cas_mux::PtyConfig {
        command: "/bin/sh".into(), args: vec!["-c".into(), "exit 0".into()],
        cwd: Some(temp.path().into()), env: vec![], env_remove: vec![], rows: 24, cols: 80,
    }).unwrap();
    app.adopt_worker_pane_for_test(cas_mux::Pane::with_pty(
        "ghost", cas_mux::PaneKind::Worker, pty, 24, 80, cas_mux::SupervisorCli::Codex,
    ).unwrap());

    let launch = app.finish_worker_spawn(
        spawn_result_for_test("ghost", temp.path()), None, None, Some("cas-fail".into()),
    );

    assert!(launch.is_err());
    let task = store.get("cas-fail").unwrap();
    assert_eq!((task.assignee, task.status), (None, TaskStatus::Open));
    let next = app.mux.build_add_worker_config("ghost", temp.path().into(), None, "supervisor", None, None);
    assert!(!next.args.iter().any(|arg| arg.contains("cas-fail")), "stale prompt: {:?}", next.args);
}

#[cfg(unix)]
// app-test #[test]
pub fn provisioning_reuses_deleted_predecessor_slot_and_failed_launch_releases_it() {
    use crate::factory_scratch::worker_target_dir;
    use crate::factory::app::{WorkerSpawnPrep, WorktreePrep};

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
    let (temp, cas_dir) = seeded_cas_dir();
    let repo = temp.path().canonicalize().unwrap();
    let cas_dir = cas_dir.canonicalize().unwrap();
    let artifacts = env.home().join("artifacts");
    std::fs::write(
        cas_dir.join("config.toml"),
        format!("[factory]\nartifacts_root = {:?}\nspawn_min_free_gib = 0\n", artifacts),
    )
    .unwrap();
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git")
            .current_dir(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    git(&["init", "-b", "main"]);
    std::fs::write(repo.join("Cargo.toml"), "[workspace]\n").unwrap();
    git(&["add", "Cargo.toml"]);
    git(&[
        "-c", "user.name=Fixture", "-c", "user.email=fixture@example.test", "commit", "-m", "fixture",
    ]);

    let task_id = "cas-repair";
    let provision = |name: &str| {
        WorkerSpawnPrep {
            worker_name: name.into(),
            worktree_info: Some(WorktreePrep {
                worktree_path: cas_dir.join("worktrees").join(name),
                branch_name: format!("factory/{name}"),
                parent_branch: "main".into(),
                base_ref: None,
                repo_root: repo.clone(),
                cas_dir: cas_dir.clone(),
            }),
            warnings: Vec::new(),
            base_provenance: None,
        }
        .run_for_task(Some(task_id))
        .unwrap()
    };
    let predecessor = provision("predecessor").cwd;
    let slot = worker_target_dir(&predecessor);
    std::fs::write(slot.join("build.log"), b"predecessor evidence").unwrap();
    git(&["worktree", "remove", predecessor.to_str().unwrap()]);
    assert!(!predecessor.exists());
    assert_eq!(worker_target_dir(&predecessor), slot);

    let mut replacement = provision("replacement");
    let checkout = replacement.cwd.clone();
    assert_eq!(worker_target_dir(&checkout), slot);
    assert!(!slot.join("build.log").exists());
    let evidence = crate::config::project_factory_artifacts_root(&cas_dir, &artifacts).join(task_id);
    assert!(walkdir::WalkDir::new(evidence).into_iter().flatten().any(|entry| {
        entry.file_name() == "build.log" && std::fs::read(entry.path()).unwrap() == b"predecessor evidence"
    }));

    replacement.worktree.as_mut().unwrap().branch = "factory/misbound".into();
    let mut app = FactoryApp::for_test_at(cas_dir);
    assert!(app.finish_worker_spawn(replacement, None, None, Some(task_id.into())).is_err());
    assert!(checkout.join("Cargo.toml").is_file());
    assert_ne!(worker_target_dir(&checkout), slot);
}

/// cas-0299 (Nov 29: five spawns onto rejected deliveries each needed a
/// manual transfer adopt_branch): spawn pre-assignment starts the worker
/// on the declined, pushed delivery and rebinds the task's start to it. No
/// delivery, or one whose branch is gone, keeps the fresh lane.
// app-test #[test]
pub fn spawn_onto_declined_delivery_starts_on_its_tip_cas_0299() {
    use super::spawn_base_tests::{commit_file, without_spawn_disk_floor};

    // Launch preflight reads ambient PATH: re-exec with a private harness.
    const CHILD: &str = "CAS_0299_SPAWN_ADOPT_CHILD";
    if std::env::var_os(CHILD).is_none() {
        use std::os::unix::fs::PermissionsExt;
        let cas = crate::test_env_guard::fake_cas_on_path();
        let codex = cas.bin().join("codex");
        std::fs::write(&codex, "#!/bin/sh\nprintf 'codex-cli 0.0.0-test\\n'\n").unwrap();
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o700)).unwrap();
        let test = format!("ui::{}::spawn_onto_declined_delivery_starts_on_its_tip_cas_0299", module_path!().split_once("::").unwrap().1);
        let output = crate::bounded_process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &test, "--nocapture"])
            .env("PATH", cas.path())
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(output.status.success(), "{}\n{}",
            String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        return;
    }
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let project = env.home().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let git = |root: &std::path::Path, args: &[&str]| {
        let output = crate::bounded_process::Command::new("git").arg("-C").arg(root).args(args).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    };
    git(&project, &["init", "-qb", "main"]);
    git(&project, &["config", "user.name", "Adopt fixture"]);
    git(&project, &["config", "user.email", "adopt@example.test"]);
    std::fs::write(project.join(".gitignore"), ".cas/\n.mcp.json\n").unwrap();
    git(&project, &["add", ".gitignore"]);
    git(&project, &["commit", "-qm", "base"]);
    let base = git(&project, &["rev-parse", "HEAD"]);
    let cas_dir = crate::store::init_cas_dir(&project).unwrap();
    std::fs::write(cas_dir.join("config.toml"), "[project]\ncanonical_id = 'adopt-fixture'\n").unwrap();
    let origin = env.home().join("origin.git");
    git(&project, &["init", "-q", "--bare", origin.to_str().unwrap()]);
    git(&project, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(&project, &["push", "-q", "origin", "main"]);
    // The exited worker pushed its delivery; its local branch went with its worktree.
    let delivered = "factory/exited-worker-cas-ad01";
    git(&project, &["switch", "-qc", delivered]);
    std::fs::write(project.join("delivery.txt"), "declined delivery\n").unwrap();
    git(&project, &["add", "delivery.txt"]);
    git(&project, &["commit", "-qm", "cas-ad01: delivery"]);
    let anchor = git(&project, &["rev-parse", "HEAD"]);
    git(&project, &["push", "-q", "origin", delivered]);
    git(&project, &["switch", "-q", "main"]);
    git(&project, &["branch", "-qD", delivered]);

    let target = cas_types::WorkTarget {
        repo_selector: "project:adopt-fixture".into(), target_branch: "main".into(),
    };
    let mut manager = WorktreeManager::new(&project, WorktreeConfig {
        enabled: true, base_path: env.home().join("worktrees").to_string_lossy().into_owned(),
        branch_prefix: "factory/".into(), auto_merge: false,
        cleanup_on_close: false, promote_entries_on_merge: false,
    }).unwrap();
    let mut app = FactoryApp::for_test_at(cas_dir.clone());
    // (task, worker, its delivery branch, worker branch after spawn)
    for (id, worker, delivery, expected) in [
        ("cas-ad01", "adopting-worker", Some(delivered), "factory/adopting-worker-cas-ad01"),
        ("cas-ad02", "fresh-worker", None, "factory/fresh-worker"),
        ("cas-ad03", "refused-worker", Some("factory/gone-worker-cas-ad03"), "factory/refused-worker"),
    ] {
        let mut task = task_with(id, None, TaskStatus::Open);
        task.deliverables.work_target = Some(target.clone());
        if let Some(branch) = delivery {
            task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
                work_target: target.clone(), assignee: "exited-worker".into(),
                branch: branch.into(), base_sha: base.clone(),
            });
            task.deliverables.parked_branch = Some(branch.into());
            task.deliverables.mint_or_append(&anchor);
            task.deliverables.decline_factory_branch_anchor();
        }
        crate::store::open_task_store(&cas_dir).unwrap().add(&task).unwrap();
        let worktree = manager.create_for_worker(worker).unwrap();
        let checkout = worktree.path.clone();
        let result = crate::factory::app::WorkerSpawnResult {
            worker_name: worker.into(), cwd: checkout.clone(), cas_root: None,
            worktree: Some(worktree), worktree_created: true,
            target_seed: None, target_seed_warning: None,
        };
        app.finish_worker_spawn(result, None, Some(cas_mux::WorkerSpec::codex_default(worker)), Some(id.into()))
            .unwrap();

        let task = crate::store::open_task_store(&cas_dir).unwrap().get(id).unwrap();
        assert_eq!(task.assignee.as_deref(), Some(worker), "{id}");
        assert_eq!(git(&checkout, &["branch", "--show-current"]), expected, "{id}");
        let start = task.deliverables.factory_branch_start.as_ref();
        if id == "cas-ad01" {
            assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), anchor);
            let start = start.unwrap();
            assert_eq!((start.assignee.as_str(), start.branch.as_str()), (worker, expected));
        } else {
            assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), base, "{id}");
            assert!(start.is_none_or(|start| start.assignee == "exited-worker"), "{id}: {start:?}");
        }
    }

    // cas-7cf0 (Nov 30: cas-cc6b, cas-624d6, cas-11dd): a retired worker's
    // delivery meets a fresh spawn right after the stale-assignee reset.
    let mut takeover = |id: &str, worker: &str, branch: &str, delivery: &str| {
        let mut task = task_with(id, Some("retired-worker"), TaskStatus::Open);
        task.deliverables.work_target = Some(target.clone());
        task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: target.clone(), assignee: "retired-worker".into(),
            branch: branch.into(), base_sha: base.clone(),
        });
        task.deliverables.parked_branch = Some(branch.into());
        task.deliverables.mint_or_append(delivery);
        let store = crate::store::open_task_store(&cas_dir).unwrap();
        store.add(&task).unwrap();
        let worktree = manager.create_for_worker(worker).unwrap();
        let checkout = worktree.path.clone();
        let result = crate::factory::app::WorkerSpawnResult {
            worker_name: worker.into(), cwd: checkout.clone(), cas_root: None,
            worktree: Some(worktree), worktree_created: true,
            target_seed: None, target_seed_warning: None,
        };
        app.finish_worker_spawn(result, None, Some(cas_mux::WorkerSpec::codex_default(worker)), Some(id.into()))
            .unwrap();
        (store.get(id).unwrap().deliverables, checkout)
    };
    // A stale local ref (origin holds the delivery) does not mask origin's.
    let stale = "factory/retired-worker-cas-ad04";
    git(&project, &["push", "-q", "origin", &format!("{anchor}:refs/heads/{stale}")]);
    git(&project, &["branch", "-q", stale, &base]);
    let (_, checkout) = takeover("cas-ad04", "stale-taker", stale, &anchor);
    assert_eq!(git(&checkout, &["branch", "--show-current"]), "factory/stale-taker-cas-ad04");
    assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), anchor);

    // A delivery already in main is not adopted: the fresh lane and the
    // task's recorded delivery stay as they were.
    let landed = "factory/retired-worker-cas-ad05";
    git(&project, &["switch", "-qc", landed]);
    commit_file(&project, "landed.txt", "landed delivery");
    let landed_tip = git(&project, &["rev-parse", "HEAD"]);
    git(&project, &["push", "-q", "origin", landed]);
    git(&project, &["switch", "-q", "main"]);
    git(&project, &["merge", "-q", "--no-ff", "-m", "merge landed delivery", landed]);
    git(&project, &["push", "-q", "origin", "main"]);
    git(&project, &["branch", "-qD", landed]);
    let (deliverables, checkout) = takeover("cas-ad05", "landed-taker", landed, &landed_tip);
    assert_eq!(git(&checkout, &["branch", "--show-current"]), "factory/landed-taker");
    assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), git(&project, &["rev-parse", "origin/main"]));
    assert_eq!(deliverables.factory_branch_anchor.as_deref(), Some(landed_tip.as_str()));
    assert_eq!(deliverables.factory_branch_start.unwrap().assignee, "retired-worker");

    // A delivery cut before main moved on takes main in: the delivery stays
    // the first parent, its anchor moves to history and the start rebinds.
    let diverged = "factory/retired-worker-cas-ad06";
    git(&project, &["switch", "-qc", diverged, &base]);
    commit_file(&project, "diverged.txt", "diverged delivery");
    let diverged_tip = git(&project, &["rev-parse", "HEAD"]);
    git(&project, &["push", "-q", "origin", diverged]);
    git(&project, &["switch", "-q", "main"]);
    git(&project, &["branch", "-qD", diverged]);
    let main_tip = git(&project, &["rev-parse", "origin/main"]);
    let (deliverables, checkout) = takeover("cas-ad06", "diverged-taker", diverged, &diverged_tip);
    assert_eq!(git(&checkout, &["branch", "--show-current"]), "factory/diverged-taker-cas-ad06");
    assert_eq!(git(&checkout, &["rev-parse", "HEAD^1"]), diverged_tip);
    assert_eq!(git(&checkout, &["rev-parse", "HEAD^2"]), main_tip);
    let head = git(&checkout, &["rev-parse", "HEAD"]);
    assert_eq!(deliverables.factory_branch_anchor.as_deref(), Some(head.as_str()));
    assert!(deliverables.historical_factory_branch_anchors.contains(&diverged_tip));
    let start = deliverables.factory_branch_start.unwrap();
    assert_eq!(
        (start.assignee.as_str(), start.branch.as_str(), start.base_sha.as_str()),
        ("diverged-taker", "factory/diverged-taker-cas-ad06", main_tip.as_str()),
    );

    let id = "cas-b038";
    let worker = "retargeted-worker";
    let retired = "epic/retired";
    let source = "factory/exited-worker-cas-b038";
    let current_hooks = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.codex/hooks.json"));
    let mut stale_hooks: serde_json::Value = serde_json::from_str(current_hooks).unwrap();
    stale_hooks["hooks"]["PostToolUse"][0]["matcher"] = serde_json::json!("^Bash$");
    std::fs::create_dir_all(project.join(".codex")).unwrap();
    git(&project, &["switch", "-qc", retired]);
    commit_file(&project, ".codex/hooks.json", &stale_hooks.to_string());
    commit_file(&project, "epic-only.txt", "retired epic work");
    let retired_base = git(&project, &["rev-parse", "HEAD"]);
    git(&project, &["switch", "-qc", source]);
    commit_file(&project, "delivery.txt", "retargeted delivery");
    let old_tip = git(&project, &["rev-parse", "HEAD"]);
    git(&project, &["push", "-q", "origin", source]);

    let mut task = task_with(id, None, TaskStatus::AwaitingMerge);
    let old_target = cas_types::WorkTarget { target_branch: retired.into(), ..target.clone() };
    task.deliverables.work_target = Some(old_target.clone());
    task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target: old_target, assignee: "exited-worker".into(),
        branch: source.into(), base_sha: retired_base,
    });
    task.deliverables.parked_branch = Some(source.into());
    task.deliverables.mint_or_append(&old_tip);
    let store = crate::store::open_task_store(&cas_dir).unwrap();
    store.add(&task).unwrap();

    git(&project, &["switch", "-q", "main"]);
    git(&project, &["branch", "-qD", retired, source]);
    std::fs::create_dir_all(project.join(".codex")).unwrap();
    commit_file(&project, ".codex/hooks.json", current_hooks);
    git(&project, &["push", "-q", "origin", "main"]);
    let main = git(&project, &["rev-parse", "origin/main"]);
    assert_eq!(git(&project, &["rev-parse", "main"]), main);
    let stale_checkout = env.home().join("stale-hooks-control");
    let stale_checkout = stale_checkout.to_str().unwrap();
    git(&project, &["worktree", "add", "--detach", stale_checkout, &old_tip]);
    let refused = cas_pty::prepare_codex_project_hooks_in(
        &env.home().join("probe.toml"), std::path::Path::new(stale_checkout),
        &cas_pty::CodexHookIdentity::known(cas_pty::CodexHookHashing::OnFailureAware),
    ).unwrap_err().to_string();
    assert_eq!(refused.split_once(':').map(|(code, _)| code), Some("codex_main_checkout_hooks_stale"));
    git(&project, &["worktree", "remove", stale_checkout]);

    let previous_update = task.updated_at;
    task.updated_at = chrono::Utc::now();
    task.deliverables.work_target = Some(target.clone());
    task.deliverables.work_target_pinned = true;
    cas_store::correct_parked_delivery_proof_scope(
        &cas_dir, &task, previous_update, "supervisor", "Retired epic lane",
    ).unwrap();

    without_spawn_disk_floor(&project);
    app.set_worktree_manager_for_test(manager);
    let result = app.prepare_worker_spawn(Some(worker), true, Some(id)).unwrap()
        .run_for_task(Some(id)).unwrap();
    let checkout = result.cwd.clone();
    assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), main);
    app.finish_worker_spawn(result, None, Some(cas_mux::WorkerSpec::codex_default(worker)), Some(id.into()))
        .unwrap();

    let adopted = store.get(id).unwrap();
    let start = adopted.deliverables.factory_branch_start.unwrap();
    assert_eq!(start.work_target, target);
    assert_eq!(start.base_sha, main);
    assert_eq!(git(&checkout, &["branch", "--show-current"]), start.branch);
    assert_eq!(git(&checkout, &["rev-parse", "HEAD^1"]), main);
    let head = git(&checkout, &["rev-parse", "HEAD"]);
    assert_eq!(adopted.deliverables.factory_branch_anchor.as_deref(), Some(head.as_str()));
    assert!(adopted.deliverables.historical_factory_branch_anchors.contains(&old_tip));
    assert_eq!(git(&checkout, &["diff", "--name-only", &main, "HEAD"]), "delivery.txt");
    assert_eq!(git(&checkout, &["show", "HEAD:delivery.txt"]), git(&project, &["show", &format!("{old_tip}:delivery.txt")]));
    assert_eq!(git(&checkout, &["rev-parse", &format!("origin/{source}")]), old_tip);
}

/// The row a same-name predecessor received must not swallow the
/// replacement's assignment; one launch still gets exactly one row.
// app-test #[test]
pub fn same_name_relaunch_gets_its_own_assignment_row() {
    // Launch preflight reads ambient PATH: re-exec with a private harness.
    const CHILD: &str = "CAS_SAME_NAME_RELAUNCH_CHILD";
    if std::env::var_os(CHILD).is_none() {
        use std::os::unix::fs::PermissionsExt;
        let cas = crate::test_env_guard::fake_cas_on_path();
        let codex = cas.bin().join("codex");
        std::fs::write(&codex, "#!/bin/sh\nprintf 'codex-cli 0.0.0-test\\n'\n").unwrap();
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o700)).unwrap();
        let test = format!("ui::{}::same_name_relaunch_gets_its_own_assignment_row", module_path!().split_once("::").unwrap().1);
        let output = crate::bounded_process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &test, "--nocapture"])
            .env("PATH", cas.path())
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(output.status.success(), "{}\n{}",
            String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        return;
    }
    let name = "reused-name";
    for respawn in [false, true] {
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let project = env.home().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let cas_dir = crate::store::init_cas_dir(&project).unwrap();
        let mut worker = cas_types::Agent::new("old-id".into(), name.into());
        worker.role = cas_types::AgentRole::Worker;
        worker.factory_session = Some("relaunch".into());
        open_agent_store(&cas_dir).unwrap().register(&worker).unwrap();
        let task = task_with("cas-relaunch", Some(name), TaskStatus::Open);
        open_task_store_cached(&cas_dir).unwrap().add(&task).unwrap();
        let received = crate::task_assignment::enqueue(&cas_dir, &task).unwrap().unwrap();
        let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
        queue.record_recipient_transport_delivered(received, name).unwrap();
        queue.mark_transport_delivered(received).unwrap();

        let mut app = FactoryApp::for_test_at(cas_dir.clone());
        app.set_factory_session("relaunch".into());
        let spec = cas_mux::WorkerSpec::codex_default(name);
        if respawn {
            app.respawn_worker_with_spec(name, None, Some(spec)).unwrap();
        } else {
            app.finish_worker_spawn(spawn_result_for_test(name, &project), None, Some(spec), None).unwrap();
        }

        let fresh = crate::task_assignment::enqueue(&cas_dir, &task).unwrap().unwrap();
        assert_ne!(fresh, received, "respawn={respawn}: the replacement got no row");
        assert_eq!(crate::task_assignment::enqueue(&cas_dir, &task).unwrap(), Some(fresh));
    }
}

// --- cas-6913 / cas-7a94: spawn-time task pre-assignment ------------

// app-test #[test]
pub fn failed_qa_release_keeps_binding_for_retry_cas_3172() {
    for recovery in ["spawn", "shutdown", "abort"] {
        let (_temp, cas_dir) = seeded_cas_dir();
        let before = claimed_qa_fixture(&cas_dir);
        let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER reject_qa_release BEFORE UPDATE ON qa_passes
                WHEN OLD.state = 'claimed' AND NEW.state = 'pending'
                BEGIN SELECT RAISE(ABORT, 'injected QA release failure'); END;",
        )
        .unwrap();
        let recover = || match recovery {
            "spawn" => {
                assign_task_to_new_worker(&cas_dir, "cas-qa3172", "replacement");
            }
            "shutdown" => {
                release_worker_task_bindings(&cas_dir, "dead-reviewer", &[]);
            }
            _ => release_preassign_if_bound(&cas_dir, "cas-qa3172", "dead-reviewer"),
        };
        recover();
        let task = open_task_store_cached(&cas_dir)
            .unwrap()
            .get("cas-qa3172")
            .unwrap();
        assert_eq!(
            task.assignee.as_deref(),
            Some("dead-reviewer"),
            "{recovery}"
        );
        assert_eq!(task.status, TaskStatus::InProgress, "{recovery}");
        assert_eq!(
            cas_store::latest_qa_pass(&cas_dir, &before.task_id, chrono::Utc::now())
                .unwrap()
                .unwrap(),
            before
        );
        conn.execute_batch("DROP TRIGGER reject_qa_release;")
            .unwrap();
        recover();
        assert_pending_qa(&cas_dir, &before);
        let task = open_task_store_cached(&cas_dir)
            .unwrap()
            .get("cas-qa3172")
            .unwrap();
        assert_eq!(task.status, TaskStatus::Open);
        assert_ne!(task.assignee.as_deref(), Some("dead-reviewer"));
    }
}

/// AC3: `spawn_workers task_id=<id>` must result in the task's assignee
/// being the newly spawned worker's display name — the same field
/// `task action=mine` filters on (cas-dbbb convention) — so the
/// worker's very first `task mine` shows it.
// app-test #[test]
pub fn assign_task_to_new_worker_sets_assignee() {
    let (_temp, cas_dir) = seeded_cas_dir();
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    store
        .add(&task_with("cas-abc1", None, TaskStatus::Open))
        .unwrap();

    assert!(
        assign_task_to_new_worker(&cas_dir, "cas-abc1", "swift-fox"),
        "pre-assign should report success"
    );

    let updated = store.get("cas-abc1").unwrap();
    assert_eq!(
        updated.assignee.as_deref(),
        Some("swift-fox"),
        "task should be assigned to the newly spawned worker's display name"
    );
}

/// Never overwrite an existing assignee — e.g. a concurrent supervisor
/// action (or a stale/replayed spawn) must not silently reassign work
/// away from whoever already has it.
// app-test #[test]
pub fn assign_task_to_new_worker_does_not_overwrite_existing_assignee() {
    let (_temp, cas_dir) = seeded_cas_dir();
    // cas-2327 permits a replacement to reclaim a missing/dead holder.
    // Register this existing display-name holder so this fixture continues
    // to exercise the intended live-worker steal-protection contract.
    let holder = "other-worker";
    let agents = crate::store::open_agent_store(&cas_dir).unwrap();
    let mut agent = cas_types::Agent::new("other-worker-id".into(), holder.into());
    agent.role = cas_types::AgentRole::Worker;
    agents.register(&agent).unwrap();

    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    store
        .add(&task_with("cas-abc1", Some(holder), TaskStatus::Open))
        .unwrap();

    assert!(
        !assign_task_to_new_worker(&cas_dir, "cas-abc1", "swift-fox"),
        "must not steal another worker's assignment"
    );

    let updated = store.get("cas-abc1").unwrap();
    assert_eq!(
        updated.assignee.as_deref(),
        Some(holder),
        "existing assignee must be preserved, not overwritten"
    );
}

/// A missing task_id must not panic — best-effort, log-and-return.
// app-test #[test]
pub fn assign_task_to_new_worker_missing_task_does_not_panic() {
    let (_temp, cas_dir) = seeded_cas_dir();
    // No task seeded — "cas-missing" does not exist.
    assert!(!assign_task_to_new_worker(
        &cas_dir,
        "cas-missing",
        "swift-fox"
    ));
}

/// cas-7a94: finish-path confirm after early-assign must treat
/// already-ours as success (no warn-and-skip that would look like failure).
// app-test #[test]
pub fn assign_task_to_new_worker_idempotent_for_same_worker() {
    let (_temp, cas_dir) = seeded_cas_dir();
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    store
        .add(&task_with("cas-abc1", None, TaskStatus::Open))
        .unwrap();

    assert!(assign_task_to_new_worker(
        &cas_dir,
        "cas-abc1",
        "recipes-fixer"
    ));
    assert!(
        assign_task_to_new_worker(&cas_dir, "cas-abc1", "recipes-fixer"),
        "confirm-path after early-assign must succeed for the same worker"
    );
    assert_eq!(
        store.get("cas-abc1").unwrap().assignee.as_deref(),
        Some("recipes-fixer")
    );
}

/// cas-8aee (GH #336): a spawn that races a terminal close must not make
/// the close look like a new assignment or queue start instructions.
// app-test #[test]
pub fn assign_task_to_new_worker_refuses_terminal_tasks() {
    let (_temp, cas_dir) = seeded_cas_dir();
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    for (id, status) in [
        ("cas-closed", TaskStatus::Closed),
        ("cas-cancelled", TaskStatus::Cancelled),
    ] {
        store.add(&task_with(id, None, status)).unwrap();
        assert!(
            !assign_task_to_new_worker(&cas_dir, id, "swift-fox"),
            "terminal task {id} must not be rebound during worker spawn"
        );
        let task = store.get(id).unwrap();
        assert_eq!(task.status, status);
        assert_eq!(task.assignee, None);
    }
}

// --- cas-a622: a recycle keeps bindings and re-delivers the brief ----

/// The binding set wise-raven-87 held when its refresh was refused.
fn seed_wise_raven_tasks(cas_dir: &std::path::Path) -> Vec<(&'static str, TaskStatus)> {
    let store = crate::store::open_task_store_cached(cas_dir).unwrap();
    let held = vec![
        ("cas-e0be", TaskStatus::InProgress),
        ("cas-7cb3", TaskStatus::AwaitingMerge),
        ("cas-ed87", TaskStatus::Open),
        ("cas-96c0", TaskStatus::Blocked),
    ];
    for (id, status) in &held {
        store.add(&task_with(id, Some("wise-raven"), *status)).unwrap();
    }
    store
        .add(&task_with("cas-done", Some("wise-raven"), TaskStatus::Closed))
        .unwrap();
    store
        .add(&task_with("cas-peer", Some("other-worker"), TaskStatus::InProgress))
        .unwrap();
    held
}

fn retired_worker(cas_dir: &std::path::Path) -> cas_types::Agent {
    let mut agent = cas_types::Agent::new("raven-old-session".into(), "wise-raven".into());
    agent.role = cas_types::AgentRole::Worker;
    // A pid that cannot be alive, so the worker reads as retired. Stamped
    // like every pid assignment (cas-389c); a dead pid has no starttime,
    // so the stamp records nothing and the row stays unfingerprinted.
    agent.pid = Some(u32::MAX - 1);
    cas_runtime::process_liveness::stamp_pid_fingerprint(&mut agent, u32::MAX - 1);
    crate::store::open_agent_store(cas_dir).unwrap().register(&agent).unwrap();
    agent
}

/// cas-a622 (and the proud-newt-45 loss it cites): retiring a worker for
/// an in-place recycle must not park or release a single binding — the
/// same name is respawned in the same worktree at once.
// app-test #[test]
pub fn recycle_retirement_keeps_every_task_binding_cas_a622() {
    let (_temp, cas_dir) = seeded_cas_dir();
    let held = seed_wise_raven_tasks(&cas_dir);
    let agent = retired_worker(&cas_dir);
    let agent_store = crate::store::open_agent_store(&cas_dir).unwrap();

    let released = settle_retired_worker_bindings(
        &cas_dir,
        agent_store.as_ref(),
        &agent,
        &["cas-e0be".to_string()],
        WorkerRetirement::Recycle,
    );

    assert_eq!(released, 0, "a recycle releases nothing");
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    for (id, status) in held {
        let task = store.get(id).unwrap();
        assert_eq!(task.assignee.as_deref(), Some("wise-raven"), "{id} keeps its assignee");
        assert_eq!(task.status, status, "{id} keeps its status");
    }
}

// app-test #[test]
pub fn recycle_retirement_preserves_reassigned_snapshot_cas_35af<W: EpicWorkerTestHooks>() {
    let (_temp, cas_dir) = seeded_cas_dir();
    seed_wise_raven_tasks(&cas_dir);
    let agent = retired_worker(&cas_dir);
    let agents = crate::store::open_agent_store(&cas_dir).unwrap();
    let tasks = crate::store::open_task_store_cached(&cas_dir).unwrap();
    // The task was held when recycling began, then reassigned before
    // retirement/death cleanup observed that old snapshot.
    let snapshot = vec!["cas-e0be".to_string()];
    let mut reassigned = tasks.get("cas-e0be").unwrap();
    reassigned.assignee = Some("replacement-worker".into());
    tasks.update(&reassigned).unwrap();
    assert_eq!(settle_retired_worker_bindings(
        &cas_dir, agents.as_ref(), &agent, &snapshot, WorkerRetirement::Recycle,
    ), 0);
    W::recover_worker_vanished(
        &cas_dir, agents.as_ref(), &agent, &snapshot, "late exit after recycle",
    );
    let after = tasks.get("cas-e0be").unwrap();
    assert_eq!(after.assignee, reassigned.assignee);
    assert_eq!(after.status, reassigned.status);
}

/// The contrast that keeps the shutdown contract honest: a real shutdown
/// still frees the worker's Open/InProgress/Blocked bindings.
// app-test #[test]
pub fn shutdown_retirement_still_releases_bindings_cas_a622() {
    let (_temp, cas_dir) = seeded_cas_dir();
    seed_wise_raven_tasks(&cas_dir);
    let agent = retired_worker(&cas_dir);
    let agent_store = crate::store::open_agent_store(&cas_dir).unwrap();

    settle_retired_worker_bindings(
        &cas_dir,
        agent_store.as_ref(),
        &agent,
        &[],
        WorkerRetirement::Shutdown,
    );

    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    assert_eq!(store.get("cas-ed87").unwrap().assignee, None, "Open pre-assign released");
    assert_eq!(
        store.get("cas-7cb3").unwrap().assignee.as_deref(),
        Some("wise-raven"),
        "AwaitingMerge parking is never clobbered"
    );
}

/// cas-a622: the recycled worker's fresh conversation is told what it
/// holds and how to resume, and only its own nonterminal tasks are named.
// app-test #[test]
pub fn recycle_resume_brief_is_queued_to_the_worker_cas_a622() {
    let (_temp, cas_dir) = seeded_cas_dir();
    seed_wise_raven_tasks(&cas_dir);

    // cas-a02a: receipt history survives draining/acknowledgement. The
    // checkpoint is deliberately older than task.updated_at (start/reclaim
    // mutates that field without saving conversation context).
    let tasks = open_task_store_cached(&cas_dir).unwrap();
    for task_id in ["cas-e0be", "cas-7cb3", "cas-ed87", "cas-96c0"] {
        tasks
            .append_note(task_id, "[2026-10-20 12:00] 📝 PROGRESS Saved checkpoint")
            .unwrap();
    }
    tasks
        .append_note(
            "cas-96c0",
            "[2026-10-20 12:20] 📝 PROGRESS Later checkpoint",
        )
        .unwrap();
    let agents = open_agent_store(&cas_dir).unwrap();
    let mut supervisor = cas_types::Agent::new_with_role(
        "supervisor-a02a".into(),
        "zen-condor".into(),
        cas_types::AgentRole::Supervisor,
    );
    supervisor.factory_session = Some("session-a622".into());
    agents.register(&supervisor).unwrap();
    let mut peer = cas_types::Agent::new_with_role(
        "peer-a02a".into(),
        "peer".into(),
        cas_types::AgentRole::Worker,
    );
    peer.factory_session = Some("session-a622".into());
    agents.register(&peer).unwrap();
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
    let mut received = Vec::new();
    let mut transport_only = 0;
    for (body, target, session, origin, surfaced, at) in [
        (
            "PRE_CHECKPOINT",
            "wise-raven",
            "session-a622",
            "supervisor-a02a",
            true,
            "2026-10-20T11:59:00Z",
        ),
        (
            "OTHER_WORKER",
            "peer",
            "session-a622",
            "supervisor-a02a",
            true,
            "2026-10-20T12:01:00Z",
        ),
        (
            "OTHER_SESSION",
            "wise-raven",
            "other-session",
            "supervisor-a02a",
            true,
            "2026-10-20T12:02:00Z",
        ),
        (
            "UNRECEIVED",
            "wise-raven",
            "session-a622",
            "supervisor-a02a",
            false,
            "2026-10-20T12:03:00Z",
        ),
        (
            "SPOOFED_SUPERVISOR",
            "wise-raven",
            "session-a622",
            "peer-a02a",
            true,
            "2026-10-20T12:04:00Z",
        ),
        (
            "<cas-assignment task_id=\"cas-peer\"/> UNBOUND_TASK",
            "wise-raven",
            "session-a622",
            "supervisor-a02a",
            true,
            "2026-10-20T12:05:00Z",
        ),
        (
            "cas-96c0 STALE_FOR_BOUND_TASK",
            "wise-raven",
            "session-a622",
            "supervisor-a02a",
            true,
            "2026-10-20T12:15:00Z",
        ),
        (
            "TRANSPORT_ONLY",
            "wise-raven",
            "session-a622",
            "supervisor-a02a",
            true,
            "2026-10-20T12:16:00Z",
        ),
        (
            "OLDEST_OVER_LIMIT",
            "wise-raven",
            "session-a622",
            "supervisor-a02a",
            true,
            "2026-10-20T12:06:00Z",
        ),
    ] {
        let id = queue
            .enqueue_urgent_with_outcome(
                "zen-condor",
                target,
                body,
                Some(session),
                None,
                None,
                false,
                Some(&cas_store::QueueOrigin::RegisteredAgent {
                    agent_id: origin.into(),
                }),
            )
            .unwrap()
            .id();
        if surfaced {
            if body == "TRANSPORT_ONLY" {
                transport_only = id;
                queue
                    .record_recipient_transport_delivered(id, target)
                    .unwrap();
            } else {
                queue
                    .record_recipient_surfaced(
                        id,
                        target,
                        cas_store::SurfacingSource::InboxPoll,
                    )
                    .unwrap();
                queue.ack(id).unwrap();
            }
            queue.mark_processed(id).unwrap();
            conn.execute(
                "UPDATE prompt_queue_recipient_seen SET seen_at = ? WHERE prompt_id = ?",
                rusqlite::params![at, id],
            )
            .unwrap();
        }
    }
    for index in 0..10 {
        let body = if index == 9 {
            "Yes — use the supplied candidate; that answers your question.".to_string()
        } else if index == 7 {
            format!("OVERSIZED_ANSWER{}", "λ".repeat(9000))
        } else {
            format!("Decision {index} for cas-e0be: continue with the agreed candidate.")
        };
        let id = queue
            .enqueue_urgent_with_outcome(
                "zen-condor",
                "wise-raven",
                &body,
                Some("session-a622"),
                None,
                None,
                false,
                Some(&cas_store::QueueOrigin::RegisteredAgent {
                    agent_id: supervisor.id.clone(),
                }),
            )
            .unwrap()
            .id();
        queue
            .record_recipient_surfaced(id, "wise-raven", cas_store::SurfacingSource::InboxPoll)
            .unwrap();
        queue.mark_processed(id).unwrap();
        queue.ack(id).unwrap();
        // Enqueued before the checkpoint, actually received afterwards.
        conn.execute(
            "UPDATE prompt_queue SET created_at = '2026-10-20 11:00:00' WHERE id = ?",
            [id],
        )
        .unwrap();
        conn.execute(
            "UPDATE prompt_queue_recipient_seen SET seen_at = ? WHERE prompt_id = ?",
            rusqlite::params![
                format!(
                    "2026-10-20T12:10:{:02}Z",
                    if index == 8 { 11 } else { index }
                ),
                id
            ],
        )
        .unwrap();
        received.push((id, body));
    }

    let id = enqueue_recycle_resume_brief(&cas_dir, "zen-condor", "session-a622", "wise-raven")
        .unwrap()
        .expect("a worker holding tasks gets a resume brief");

    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let queued = queue
        .peek_all(20)
        .unwrap()
        .into_iter()
        .find(|row| row.id == id)
        .expect("brief row");
    assert_eq!(queued.target, "wise-raven");
    assert_eq!(queued.source, "zen-condor");
    assert_eq!(queued.factory_session.as_deref(), Some("session-a622"));
    let brief = &queued.prompt;
    // pin: recycled workers must await the merge verdict.
    assert!(
        !brief.contains("re-close"),
        "merge verdict owns parked completion: {brief}"
    );

    assert!(
        brief.contains("task action=start id=cas-e0be"),
        "the in-progress task is resumed by re-taking its lease: {brief}"
    );
    for id in ["cas-e0be", "cas-7cb3", "cas-ed87", "cas-96c0"] {
        assert!(brief.contains(id), "{id} is named: {brief}");
    }
    for id in ["cas-done", "cas-peer"] {
        assert!(
            !brief.contains(id),
            "{id} is not this worker's open work: {brief}"
        );
    }
    let newest = &received[8];
    let previous = &received[9];
    assert!(
        brief.contains(&received[9].1),
        "received answer survives recycle: {brief}"
    );
    assert!(
        brief.contains(&format!("#{}", newest.0)),
        "retain the original notification id"
    );
    assert!(
        brief.find(&newest.1).unwrap() < brief.find(&previous.1).unwrap(),
        "newest received decision first"
    );
    assert!(!brief.contains(&received[0].1), "history is bounded");
    for excluded in [
        "PRE_CHECKPOINT",
        "OTHER_WORKER",
        "OTHER_SESSION",
        "UNRECEIVED",
        "SPOOFED_SUPERVISOR",
        "UNBOUND_TASK",
        "STALE_FOR_BOUND_TASK",
        "TRANSPORT_ONLY",
        "OLDEST_OVER_LIMIT",
    ] {
        assert!(!brief.contains(excluded), "exclude {excluded}: {brief}");
    }
    assert!(!brief.contains("OVERSIZED_ANSWER"));
    assert!(
        brief.contains(&format!("notification_id={}", received[7].0)),
        "oversized answers retain an exact retrieval reference"
    );
    // cas-cab2 (GH #2574): a body the transport only claimed is not shown,
    // but its id is named so a named read recovers it.
    assert!(
        brief.contains(&format!("#{transport_only} (handed off")),
        "a transport-claimed decision is named by id: {brief}"
    );
    assert!(
        brief.len() < 16_000,
        "the resume brief has a bounded history"
    );
    // pin: the original unread body must remain available to the ordinary inbox drain.
    assert!(
        queue
            .peek_unseen_for_recipient("wise-raven", Some("session-a622"), 100)
            .unwrap()
            .iter()
            .any(|row| row.prompt == "UNRECEIVED"),
        "building a brief never consumes pending mail"
    );
    // Charge the section intro as well as entries. This payload fits the
    // old entry-only cap, but not the whole history section.
    let receive = |body: &str, at: &str| {
        let id = queue
            .enqueue_urgent_with_outcome(
                "zen-condor",
                "wise-raven",
                body,
                Some("session-a622"),
                None,
                None,
                false,
                Some(&cas_store::QueueOrigin::RegisteredAgent {
                    agent_id: supervisor.id.clone(),
                }),
            )
            .unwrap()
            .id();
        queue
            .record_recipient_surfaced(id, "wise-raven", cas_store::SurfacingSource::InboxPoll)
            .unwrap();
        queue.mark_processed(id).unwrap();
        queue.ack(id).unwrap();
        conn.execute(
            "UPDATE prompt_queue_recipient_seen SET seen_at = ? WHERE prompt_id = ?",
            rusqlite::params![at, id],
        )
        .unwrap();
        id
    };
    receive(&"λ".repeat(5950), "2026-10-20T12:40:00Z");
    let capped = recycle_resume_brief(&cas_dir, "wise-raven", "session-a622").unwrap();
    let history_bytes =
        capped.len() - capped.find("Recent received supervisor messages").unwrap();
    // More than a raw query page of newer, ineligible replies must not
    // hide an older answer. Cover both task and per-task checkpoint filters.
    for index in 0..65 {
        let (body, at) = if index % 2 == 0 {
            (
                format!("<cas-assignment task_id=\"cas-peer\"/> FILTERED_{index}"),
                "2026-10-20T12:50:00Z",
            )
        } else {
            (
                format!("cas-96c0 FILTERED_STALE_{index}"),
                "2026-10-20T12:19:00Z",
            )
        };
        receive(&body, at);
    }
    let filtered = recycle_resume_brief(&cas_dir, "wise-raven", "session-a622").unwrap();
    assert_eq!(
        (history_bytes <= 12_000, filtered.contains(&received[9].1)),
        (true, true),
        "history bytes including intro={history_bytes}; eligible answer must survive >64 filtered rows"
    );
    assert!(!filtered.contains("FILTERED_"));
}

// app-test #[test]
pub fn a_worker_with_no_open_work_gets_no_resume_brief_cas_a622() {
    let (_temp, cas_dir) = seeded_cas_dir();
    let mut untouched = "existing brief".to_string();
    append_recycle_received_messages(
        &cas_dir,
        "idle-worker",
        "session-a622",
        &[],
        &[],
        &mut untouched,
    );
    assert_eq!(
        untouched, "existing brief",
        "empty held-task history is a no-op"
    );
    assert_eq!(
        enqueue_recycle_resume_brief(&cas_dir, "zen-condor", "session-a622", "idle-worker")
            .unwrap(),
        None
    );
    assert!(
        crate::store::open_prompt_queue_store(&cas_dir)
            .unwrap()
            .peek_all(10)
            .unwrap()
            .is_empty()
    );
}

// --- cas-7a94: shutdown / cancel must release pre-assigns -----------

/// Inverse bug: Open pre-assign to a dead worker must clear on release so
/// the next worker can transfer/start without a manual reset.
// app-test #[test]
pub fn release_worker_task_bindings_clears_open_preassign() {
    let (_temp, cas_dir) = seeded_cas_dir();
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    store
        .add(&task_with(
            "cas-7f61",
            Some("recipes-fixer"),
            TaskStatus::Open,
        ))
        .unwrap();

    let n = release_worker_task_bindings(&cas_dir, "recipes-fixer", &[]);
    assert_eq!(n, 1, "should clear the Open pre-assign");

    let updated = store.get("cas-7f61").unwrap();
    assert_eq!(updated.assignee, None, "assignee cleared");
    assert_eq!(updated.status, TaskStatus::Open, "Open stays Open");
}

/// Inverse bug (observed): InProgress ghost with no live agent / no lease
/// blocks transfer. Release must force Open + clear assignee.
// app-test #[test]
pub fn release_worker_task_bindings_resets_in_progress_ghost() {
    let (_temp, cas_dir) = seeded_cas_dir();
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    store
        .add(&task_with(
            "cas-3d23",
            Some("sow-auditor"),
            TaskStatus::InProgress,
        ))
        .unwrap();

    let n = release_worker_task_bindings(&cas_dir, "sow-auditor", &[]);
    assert_eq!(n, 1);

    let updated = store.get("cas-3d23").unwrap();
    assert_eq!(updated.assignee, None);
    assert_eq!(updated.status, TaskStatus::Open);
}

/// Surgical release used when isolate prep fails after early assign.
// app-test #[test]
pub fn release_preassign_if_bound_only_clears_matching_worker() {
    let (_temp, cas_dir) = seeded_cas_dir();
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    store
        .add(&task_with(
            "cas-abc1",
            Some("recipes-fixer"),
            TaskStatus::Open,
        ))
        .unwrap();

    // Wrong worker name → no-op
    release_preassign_if_bound(&cas_dir, "cas-abc1", "other-worker");
    assert_eq!(
        store.get("cas-abc1").unwrap().assignee.as_deref(),
        Some("recipes-fixer")
    );

    // Matching worker → cleared
    release_preassign_if_bound(&cas_dir, "cas-abc1", "recipes-fixer");
    assert_eq!(store.get("cas-abc1").unwrap().assignee, None);
}

/// A task persists a display-name assignee, not the registry's opaque ID.
/// A fresh row under that name must prevent the reset path from stealing
/// its task (GH #170).
// app-test #[test]
pub fn preassign_refuses_live_display_name_holder() {
    let (_temp, cas_dir) = seeded_cas_dir();
    let holder = "fresh-heartbeat-worker";
    let agents = crate::store::open_agent_store(&cas_dir).unwrap();
    let mut agent = cas_types::Agent::new("opaque-agent-id".into(), holder.into());
    agent.role = cas_types::AgentRole::Worker;
    agents.register(&agent).unwrap();

    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    store
        .add(&task_with(
            "cas-live-holder",
            Some(holder),
            TaskStatus::InProgress,
        ))
        .unwrap();

    assert!(
        !assign_task_to_new_worker(&cas_dir, "cas-live-holder", "replacement-worker"),
        "a fresh display-name holder must prevent destructive reset"
    );
    let unchanged = store.get("cas-live-holder").unwrap();
    assert_eq!(unchanged.assignee.as_deref(), Some(holder));
    assert_eq!(unchanged.status, TaskStatus::InProgress);

    // cas-7f48: a stored id is held by a live respawn in its own session, but
    // not by a live worker that shares the name in another session.
    for (task_id, dead_id, live_session, restaffed) in [
        ("cas-other-session", "x1", "session-b", true),
        ("cas-respawned", "x2", "session-a", false),
    ] {
        let name = format!("worker-{dead_id}");
        let mut dead = cas_types::Agent::new(dead_id.into(), name.clone());
        dead.role = cas_types::AgentRole::Worker;
        dead.factory_session = Some("session-a".into());
        agents.register(&dead).unwrap();
        dead.status = cas_types::AgentStatus::Shutdown;
        dead.last_heartbeat = chrono::Utc::now() - chrono::Duration::hours(1);
        agents.update(&dead).unwrap();
        let mut live = cas_types::Agent::new(format!("live-{dead_id}"), name);
        live.role = cas_types::AgentRole::Worker;
        live.factory_session = Some(live_session.into());
        agents.register(&live).unwrap();
        store.add(&task_with(task_id, Some(dead_id), TaskStatus::InProgress)).unwrap();
        assert_eq!(assign_task_to_new_worker(&cas_dir, task_id, "replacement-worker"), restaffed, "{task_id}");
    }
}

/// A worker's block belongs to that worker. Retiring it and pre-assigning a
/// replacement must leave an Open task with no hold, or the replacement
/// inherits a block (and its old timestamp) it never made.
// app-test #[test]
pub fn shutdown_then_preassign_drops_departed_workers_block() {
    let (_temp, cas_dir) = seeded_cas_dir();
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    store
        .add(&task_with("cas-blk1", Some("wise-raven"), TaskStatus::Blocked))
        .unwrap();
    store
        .patch_execution_state(
            "cas-blk1",
            &serde_json::json!({
                "blocked_hold": {"reason": "needs input", "who": "raven-old-session",
                    "when": "2026-11-12T18:11:16.986803Z"},
                "answered_blocker": {"worker": "raven-old-session", "supervisor": "lead",
                    "reason": "needs input", "ask": null, "message_id": 1},
            }),
        )
        .unwrap();
    let agent = retired_worker(&cas_dir);
    let agent_store = crate::store::open_agent_store(&cas_dir).unwrap();

    settle_retired_worker_bindings(
        &cas_dir,
        agent_store.as_ref(),
        &agent,
        &["cas-blk1".to_string()],
        WorkerRetirement::Shutdown,
    );
    assert!(assign_task_to_new_worker(&cas_dir, "cas-blk1", "calm-leopard"));

    let task = store.get("cas-blk1").unwrap();
    assert_eq!(task.status, TaskStatus::Open);
    assert_eq!(task.assignee.as_deref(), Some("calm-leopard"));
    let state = store.get_execution_state("cas-blk1").unwrap().unwrap_or_default();
    assert!(state.get("blocked_hold").is_none(), "{state}");
    assert!(state.get("answered_blocker").is_none(), "{state}");
}

/// Closed tasks must never be reopened by shutdown release.
// app-test #[test]
pub fn release_worker_task_bindings_skips_closed() {
    let (_temp, cas_dir) = seeded_cas_dir();
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    store
        .add(&task_with(
            "cas-done",
            Some("dead-worker"),
            TaskStatus::Closed,
        ))
        .unwrap();

    assert_eq!(release_worker_task_bindings(&cas_dir, "dead-worker", &[]), 0);
    let t = store.get("cas-done").unwrap();
    assert_eq!(t.assignee.as_deref(), Some("dead-worker"));
    assert_eq!(t.status, TaskStatus::Closed);
}

// --- cas-9bc6: resolve_live_worker_harness reads from disk, not cache ----

fn cas_dir_with_config(config_toml: &str) -> (TempDir, std::path::PathBuf) {
    let temp = TempDir::new().unwrap();
    let cas_dir = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    std::fs::write(cas_dir.join("config.toml"), config_toml).unwrap();
    (temp, cas_dir)
}

/// AC4 anchor — spawn handler reads live LlmConfig, not the cached field.
///
/// After writing `llm.worker.harness = "codex"` to disk, calling
/// `resolve_live_worker_harness` must return `Codex`, proving the function
/// reads the current on-disk config rather than a stale in-memory value.
// app-test #[test]
pub fn resolve_live_worker_harness_returns_codex_after_config_change() {
    let (_temp, cas_dir) = cas_dir_with_config("[llm.worker]\nharness = \"codex\"\n");
    let harness = resolve_live_worker_harness(&cas_dir);
    assert_eq!(
        harness,
        cas_mux::SupervisorCli::Codex,
        "live config with worker.harness=codex must yield SupervisorCli::Codex"
    );
}

// app-test #[test]
pub fn resolve_live_worker_harness_defaults_to_claude_when_config_absent() {
    let temp = TempDir::new().unwrap();
    let empty_cas_dir = temp.path().join(".cas");
    std::fs::create_dir_all(&empty_cas_dir).unwrap();
    // No config.toml written.
    let harness = resolve_live_worker_harness(&empty_cas_dir);
    assert_eq!(
        harness,
        cas_mux::SupervisorCli::Claude,
        "missing config must resolve to Claude"
    );
}

/// Simulates the round-trip in the bug report:
/// boot with claude → `cas config set codex` → next spawn sees codex
/// → `cas config set claude` → next spawn reverts to claude.
// app-test #[test]
pub fn resolve_live_worker_harness_reflects_config_rewrites() {
    let (_temp, cas_dir) = cas_dir_with_config("[llm.worker]\nharness = \"codex\"\n");
    assert_eq!(
        resolve_live_worker_harness(&cas_dir),
        cas_mux::SupervisorCli::Codex,
        "first read: codex"
    );

    // Rewrite config to claude (simulates `cas config set llm.worker.harness claude`)
    std::fs::write(
        cas_dir.join("config.toml"),
        "[llm.worker]\nharness = \"claude\"\n",
    )
    .unwrap();
    assert_eq!(
        resolve_live_worker_harness(&cas_dir),
        cas_mux::SupervisorCli::Claude,
        "after revert: claude"
    );
}

/// Unknown/garbage harness string falls back to Claude.
// app-test #[test]
pub fn resolve_live_worker_harness_falls_back_on_unknown_harness_string() {
    let (_temp, cas_dir) = cas_dir_with_config("[llm.worker]\nharness = \"chatgpt\"\n");
    let harness = resolve_live_worker_harness(&cas_dir);
    assert_eq!(
        harness,
        cas_mux::SupervisorCli::Claude,
        "unknown harness string must fall back to SupervisorCli::Claude"
    );
}

/// Exercise the daemon's real force-release/preassign seam, then the MCP
/// recovery route through park and merge. No PTY or host factory is needed.
// app-test #[tokio::test]
pub async fn preassigned_worker_takeover_starts_parks_and_recovers_cas_ace6<W: EpicWorkerTestHooks>() {
    for queued in [true, false] {
    use crate::cloud::CloudConfig;
    use cas_project::task_audit as audit;
    use crate::store::{
        init_cas_dir, open_rule_store_local, open_skill_store_local, open_store_local,
        open_task_store, open_task_store_local,
    };
    use crate::test_env_guard::TestEnvGuard;
    use cas_types::{Agent, AgentRole, AgentStatus, FactoryBranchStart, TaskDepth, WorkTarget};
    use rmcp::handler::server::wrapper::Parameters;
    use std::io::Read;
    use std::path::Path;
    use crate::bounded_process::Command;
    use std::sync::{Arc, Mutex};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let mut env = TestEnvGuard::temp_home();
    let project = env.home().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let git = |root: &Path, args: &[&str]| {
        let output = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    };
    git(&project, &["init", "-b", "epic/takeover"]);
    git(&project, &["config", "user.name", "Takeover fixture"]);
    git(&project, &["config", "user.email", "takeover@example.test"]);
    std::fs::write(project.join(".gitignore"), ".cas/\n").unwrap();
    git(&project, &["add", ".gitignore"]);
    git(&project, &["commit", "-qm", "base"]);
    git(&project, &["branch", "main"]);
    let base = git(&project, &["rev-parse", "HEAD"]);
    let root = init_cas_dir(&project).unwrap();
    std::fs::write(
        root.join("config.toml"),
        concat!(
            "[project]\ncanonical_id = 'takeover-fixture'\n",
            "[verification]\nenabled = false\n",
            "[qa]\nmode = 'batch'\nevidence_gate = false\n",
        ),
    )
    .unwrap();
    let origin = root.join("origin.git");
    git(&project, &["init", "--bare", origin.to_str().unwrap()]);
    git(
        &project,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&project, &["push", "-q", "origin", "epic/takeover"]);
    let old_branch = "factory/retired-worker-cas-d6b1";
    git(&project, &["switch", "-c", old_branch]);
    std::fs::write(project.join("delivery.txt"), "preserved original work\n").unwrap();
    git(&project, &["add", "delivery.txt"]);
    git(&project, &["commit", "-qm", "cas-d6b1: original delivery"]);
    let anchor = git(&project, &["rev-parse", "HEAD"]);
    git(&project, &["push", "-q", "origin", old_branch]);
    git(&project, &["switch", "epic/takeover"]);
    let branch = if queued {
        "factory/replacement-worker"
    } else {
        "factory/replacement-worker-cas-d6b1"
    };
    let checkout = root.join("worktrees/replacement-worker");
    git(
        &project,
        &[
            "worktree",
            "add",
            "-b",
            branch,
            checkout.to_str().unwrap(),
            old_branch,
        ],
    );
    let agents = open_agent_store(&root).unwrap();
    for (id, name, role, gone) in [
        ("supervisor-id", "supervisor", AgentRole::Supervisor, false),
        ("retired-id", "retired-worker", AgentRole::Worker, true),
        (
            "replacement-id",
            "replacement-worker",
            AgentRole::Worker,
            false,
        ),
    ] {
        let mut agent = Agent::new_with_role(id.into(), name.into(), role);
        agent.factory_session = Some("takeover-session".into());
        if gone {
            agent.status = AgentStatus::Shutdown;
            agent.last_heartbeat -= chrono::Duration::hours(1);
        }
        if name == "replacement-worker" {
            agent
                .metadata
                .insert("clone_path".into(), checkout.display().to_string());
        }
        agents.register(&agent).unwrap();
    }
    let (project_id, team) = ("takeover-fixture", "takeover-team");
    let mut task = Task::new("cas-d6b1".into(), "Recover retired worker delivery".into());
    task.depth = TaskDepth::Light;
    task.status = TaskStatus::AwaitingMerge;
    task.assignee = Some("retired-worker".into());
    let target = WorkTarget {
        repo_selector: "project:takeover-fixture".into(),
        target_branch: "epic/takeover".into(),
    };
    task.deliverables.work_target = Some(target.clone());
    task.deliverables.factory_branch_start = Some(FactoryBranchStart {
        work_target: target,
        assignee: "retired-worker".into(),
        branch: old_branch.into(),
        base_sha: base.clone(),
    });
    task.deliverables.parked_branch = Some(old_branch.into());
    task.deliverables.factory_branch_anchor = Some(anchor.clone());
    let sync_owner = if !queued {
        task.origin_project = Some(project_id.into());
        task.updated_at -= chrono::Duration::minutes(10);
        task.notes = audit::parked_note(task.updated_at, "Original delivery");
        let server = MockServer::start().await;
        let config = CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".into()),
            team_id: Some(team.into()),
            team_only: true,
            ..Default::default()
        };
        config.save_to_cas_dir(&root).unwrap();
        let owner_dir = tempfile::tempdir().unwrap();
        let owner_root = init_cas_dir(owner_dir.path()).unwrap();
        std::fs::copy(root.join("config.toml"), owner_root.join("config.toml")).unwrap();
        let syncer = |cas_dir: &Path| W::project_syncer(cas_dir, config.clone(), project_id);
        let peer = syncer(&root);
        let owner = syncer(&owner_root);
        let owner_entries = open_store_local(&owner_root).unwrap();
        let owner_tasks = open_task_store_local(&owner_root).unwrap();
        let owner_rules = open_rule_store_local(&owner_root).unwrap();
        let owner_skills = open_skill_store_local(&owner_root).unwrap();
        let stored = Arc::new(Mutex::new(None::<(serde_json::Value, i64, chrono::DateTime<chrono::Utc>)>));
        let uploaded = Arc::clone(&stored);
        Mock::given(method("POST"))
            .and(path(format!("/api/teams/{team}/sync/push")))
            .respond_with(move |request: &wiremock::Request| {
                let mut bytes = Vec::new();
                flate2::read::GzDecoder::new(request.body.as_slice())
                    .read_to_end(&mut bytes).unwrap();
                let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                let rows = body["tasks"].as_array().unwrap();
                assert_eq!(rows.len(), 1);
                let mut row = rows[0].clone();
                let id = row["id"].as_str().unwrap().to_owned();
                let mut stored = uploaded.lock().unwrap();
                let previous_revision = stored.as_ref().map(|(_, revision, _)| *revision);
                assert_eq!(crate::cloud::wire_revision(&row), previous_revision);
                let revision = previous_revision.unwrap_or(0) + 1;
                let inserted = previous_revision.is_none();
                row.as_object_mut().unwrap().remove("revision");
                *stored = Some((row, revision, chrono::Utc::now()));
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "synced": {"tasks": {
                        "inserted": u8::from(inserted), "updated": u8::from(!inserted), "skipped": 0,
                        "accepted": {id.clone(): {"revision": revision.to_string(), "canonical_id": project_id}},
                    }},
                    "rows": [{"entity_type": "tasks", "id": id,
                        "outcome": if inserted { "inserted" } else { "updated" }}],
                    "canonical_id": project_id,
                    "git_remote": null,
                }))
            }).mount(&server).await;
        Mock::given(method("GET"))
            .and(path(format!("/api/teams/{team}/sync/pull")))
            .respond_with(move |request: &wiremock::Request| {
                let pulled_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
                let since = request.url.query_pairs().find(|(key, _)| key == "since")
                    .map(|(_, value)| chrono::DateTime::parse_from_rfc3339(&value).unwrap());
                let stored = stored.lock().unwrap();
                let rows: Vec<_> = stored.iter()
                    .filter(|(_, _, updated)| since.is_none_or(|since| *updated > since))
                    .map(|(row, revision, _)| {
                        let mut row = row.clone();
                        row["revision"] = serde_json::json!(revision.to_string());
                        row["project_id"] = serde_json::json!(project_id);
                        row["team_id"] = serde_json::json!(team);
                        row
                    }).collect();
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "entries": [], "rules": [], "skills": [], "sessions": [], "verifications": [],
                    "events": [], "prompts": [], "file_changes": [], "commit_links": [],
                    "agents": [], "worktrees": [], "task_dependencies": [], "omitted_rows": [],
                    "tasks": rows, "team_id": team, "pulled_at": pulled_at,
                }))
            }).mount(&server).await;
        let task_id = task.id.clone();
        Some(move || {
            let _fixture = (&server, &owner_dir);
            let pushed = peer.push_team(team).unwrap();
            assert_eq!(pushed.pushed_tasks, 1, "{:?}", pushed.errors);
            let pulled = owner.pull_team(
                team, project_id, &*owner_entries, &*owner_tasks, &*owner_rules, &*owner_skills,
            ).unwrap();
            assert!(pulled.errors.is_empty(), "{:?}", pulled.errors);
            let received = owner_tasks.get(&task_id).unwrap();
            (
                received.status, received.assignee,
                received.deliverables.factory_branch_start.unwrap().branch,
                received.deliverables.parked_branch,
            )
        })
    } else {
        None
    };
    let tasks = open_task_store(&root).unwrap();
    tasks.add(&task).unwrap();
    if let Some(sync_owner) = &sync_owner {
        env.set_current_dir(&project);
        assert_eq!(
            sync_owner(),
            (TaskStatus::AwaitingMerge, Some("retired-worker".into()), old_branch.into(), Some(old_branch.into())),
        );
    }
    assert!(
        agents
            .try_claim(&task.id, "retired-id", 600, None)
            .unwrap()
            .is_success()
    );
    assert!(assign_task_to_new_worker(
        &root,
        &task.id,
        "replacement-worker",
    ));
    let reassigned = tasks.get(&task.id).unwrap();
    assert_eq!(reassigned.status, TaskStatus::Open);
    assert!(agents.get_lease(&task.id).unwrap().is_none());
    assert_eq!(
        reassigned.deliverables.factory_branch_start,
        task.deliverables.factory_branch_start
    );
    let service = |id: &str| W::new(&root, id);
    let worker = service("replacement-id");
    let supervisor = service("supervisor-id");
    let request = |value| Parameters(serde_json::from_value(value).unwrap());
    if queued {
        let queues = cas_store::worker_task_queue_store::SqliteWorkerTaskQueueStore::open(&root).unwrap();
        let mut queue = queues.get("takeover-session", "replacement-worker").unwrap();
        queue.current_task = Some(task.id.clone());
        queue.starting = true;
        queues.save("takeover-session", "replacement-worker", &mut queue).unwrap();
    } else {
        env.set("CAS_AGENT_ROLE", "supervisor");
        let rebind = supervisor.task(request(serde_json::json!({
            "action": "rebind_branch", "id": task.id, "branch": branch,
            "reason": "Approve the replacement worker checkout",
        }))).await.unwrap();
        assert_ne!(rebind.is_error, Some(true), "{rebind:?}");
        assert_eq!(tasks.get(&task.id).unwrap().deliverables.parked_branch, None);
    }
    env.set_current_dir(&checkout);
    env.set("CAS_AGENT_ROLE", "worker");
    worker
        .task(request(
            serde_json::json!({"action": "start", "id": task.id}),
        ))
        .await
        .unwrap();
    let rebound = tasks.get(&task.id).unwrap();
    let start = rebound.deliverables.factory_branch_start.as_ref().unwrap();
    assert_eq!(start.assignee, "replacement-worker");
    assert_eq!(start.branch, branch);
    assert_eq!(start.base_sha, base);
    assert!(
        rebound
            .deliverables
            .handoff_branches
            .contains(&old_branch.into())
    );
    assert!(
        rebound
            .deliverables
            .historical_factory_branch_anchors
            .contains(&anchor)
    );
    let audit = rebound
        .notes
        .lines()
        .find_map(|line| line.split_once("DELIVERY BRANCH REBOUND: "))
        .map(|(_, json)| serde_json::from_str::<serde_json::Value>(json).unwrap())
        .unwrap();
    assert_eq!(
        audit["previous_start"],
        serde_json::to_value(&task.deliverables.factory_branch_start).unwrap()
    );
    assert_eq!(audit["previous_tip"], anchor);
    if let Some(sync_owner) = &sync_owner {
        let _project_dir = env.enter_dir(&project);
        assert_eq!(
            sync_owner(),
            (TaskStatus::InProgress, Some("replacement-worker".into()), branch.into(), None),
        );
    }
    // The replacement can now continue, park and merge under its own name.
    std::fs::write(checkout.join("recovery.txt"), "replacement work\n").unwrap();
    git(&checkout, &["add", "recovery.txt"]);
    git(&checkout, &["commit", "-qm", "cas-d6b1: complete takeover"]);
    let tip = git(&checkout, &["rev-parse", "HEAD"]);
    git(&checkout, &["push", "-q", "origin", branch]);
    let park = worker
        .task(request(
            serde_json::json!({"action": "close", "id": task.id, "reason": "Takeover validated"}),
        ))
        .await
        .unwrap();
    assert_eq!(
        tasks.get(&task.id).unwrap().status,
        TaskStatus::AwaitingMerge,
        "{park:?}"
    );
    if let Some(sync_owner) = &sync_owner {
        let _project_dir = env.enter_dir(&project);
        assert_eq!(
            sync_owner(),
            (
                TaskStatus::AwaitingMerge,
                Some("replacement-worker".into()),
                branch.into(),
                Some(branch.into()),
            ),
        );
    }
    // Replay the already-parked mismatch from GH #2255. The supported
    // recovery returns it for changes before supervisor branch approval.
    let mut mismatched = tasks.get(&task.id).unwrap();
    mismatched.deliverables.factory_branch_start = task.deliverables.factory_branch_start.clone();
    tasks.update(&mismatched).unwrap();
    env.set("CAS_AGENT_ROLE", "supervisor");
    supervisor.task(request(serde_json::json!({
        "action": "request_changes", "id": task.id,
        "reason": "Recover the parked delivery's stale source binding",
    }))).await.unwrap();
    assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::Open);
    let mut correction = Agent::new_with_role("correction-id".into(), "correction-worker".into(), AgentRole::Worker);
    correction.factory_session = Some("takeover-session".into());
    correction.metadata.insert("clone_path".into(), checkout.display().to_string());
    agents.register(&correction).unwrap();
    let branch = "factory/correction-worker";
    git(&checkout, &["switch", "-c", branch]);
    git(&checkout, &["push", "-q", "origin", branch]);
    supervisor.task(request(serde_json::json!({
        "action":"update", "id":task.id, "assignee":correction.name,
    }))).await.unwrap();
    supervisor.task(request(serde_json::json!({
        "action": "rebind_branch", "id": task.id, "branch": branch,
        "reason": "Approve the fresh worker after returning the parked mismatch",
    }))).await.unwrap();
    let worker = service(&correction.id);
    env.set("CAS_AGENT_ROLE", "worker");
    worker.coordination(Parameters(serde_json::from_value(serde_json::json!({
        "action": "inbox_poll",
    })).unwrap())).await.unwrap();
    worker.task(request(serde_json::json!({"action": "start", "id": task.id}))).await.unwrap();
    worker.task(request(serde_json::json!({
        "action": "close", "id": task.id, "reason": "Recovered parked mismatch validated",
    }))).await.unwrap();
    assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::AwaitingMerge);
    env.set_current_dir(&project);
    env.set("CAS_AGENT_ROLE", "supervisor");
    let merged = supervisor
        .factory(Parameters(
            serde_json::from_value(serde_json::json!({
                "action": "worktree_merge", "id": branch, "task_id": task.id, "cleanup": false,
            }))
            .unwrap(),
        ))
        .await
        .expect("recorded replacement source resolves and merges");
    assert_ne!(merged.is_error, Some(true), "{merged:?}");
    assert_eq!(
        git(&project, &["show", "epic/takeover:recovery.txt"]),
        "replacement work"
    );
    git(
        &project,
        &["merge-base", "--is-ancestor", &tip, "epic/takeover"],
    );
    assert_eq!(
        tasks.get(&task.id).unwrap().status,
        TaskStatus::Closed,
        "{merged:?}"
    );
    }
}
