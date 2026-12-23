use super::*;
use crate::factory_isolation::WORKER_CLEANUP_STAGED;
use cas_types::{Task, TaskStatus};
use tempfile::TempDir;

#[tokio::test]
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

#[test]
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

#[tokio::test]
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

#[tokio::test]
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

#[tokio::test]
pub async fn restart_replays_deferred_cleanup_intent_cas_af63() {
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

pub fn seeded_cas_dir() -> (TempDir, std::path::PathBuf) {
    let temp = TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    (temp, cas_dir)
}

pub fn task_with(id: &str, assignee: Option<&str>, status: TaskStatus) -> Task {
    let mut t = Task::new(id.to_string(), format!("title {id}"));
    t.assignee = assignee.map(str::to_string);
    t.status = status;
    t
}

#[test]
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

#[test]
pub fn worker_has_open_tasks_true_when_assigned_and_not_closed() {
    let (_temp, cas_dir) = seeded_cas_dir();
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    store
        .add(&task_with("t-open", Some("agent-a"), TaskStatus::Open))
        .unwrap();

    assert!(worker_has_open_tasks(&cas_dir, "agent-a", &[]));
}

#[test]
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

#[test]
pub fn worker_has_open_tasks_false_when_only_closed_tasks() {
    let (_temp, cas_dir) = seeded_cas_dir();
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    store
        .add(&task_with("t-done", Some("agent-c"), TaskStatus::Closed))
        .unwrap();

    assert!(!worker_has_open_tasks(&cas_dir, "agent-c", &[]));
}

#[test]
pub fn worker_has_open_tasks_false_when_open_task_belongs_to_other_agent() {
    let (_temp, cas_dir) = seeded_cas_dir();
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    store
        .add(&task_with("t-other", Some("agent-other"), TaskStatus::Open))
        .unwrap();

    assert!(!worker_has_open_tasks(&cas_dir, "agent-d", &[]));
}

pub fn claimed_qa_fixture(cas_dir: &std::path::Path) -> cas_types::QaPass {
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

pub fn assert_pending_qa(cas_dir: &std::path::Path, before: &cas_types::QaPass) {
    let pass = cas_store::latest_qa_pass(cas_dir, &before.task_id, chrono::Utc::now()).unwrap().unwrap();
    assert_eq!(pass.id, before.id);
    assert_eq!(pass.round, before.round);
    assert_eq!(pass.deadline_at, before.deadline_at);
    assert_eq!(pass.state, cas_types::QaPassState::Pending);
    assert!(pass.reviewer_agent_id.is_none());
}

#[test]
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

#[test]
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
#[test]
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

/// The row a same-name predecessor received must not swallow the
/// replacement's assignment; one launch still gets exactly one row.
#[test]
pub fn same_name_relaunch_gets_its_own_assignment_row() {
    // Launch preflight reads ambient PATH: re-exec with a private harness.
    const CHILD: &str = "CAS_SAME_NAME_RELAUNCH_CHILD";
    if std::env::var_os(CHILD).is_none() {
        use std::os::unix::fs::PermissionsExt;
        let cas = crate::test_env_guard::fake_cas_on_path();
        let codex = cas.bin().join("codex");
        std::fs::write(&codex, "#!/bin/sh\nprintf 'codex-cli 0.0.0-test\\n'\n").unwrap();
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o700)).unwrap();
        let test = format!("{}::same_name_relaunch_gets_its_own_assignment_row", module_path!().split_once("::").unwrap().1);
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

#[test]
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
#[test]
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
#[test]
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
#[test]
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
#[test]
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
#[test]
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
pub fn seed_wise_raven_tasks(cas_dir: &std::path::Path) -> Vec<(&'static str, TaskStatus)> {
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

pub fn retired_worker(cas_dir: &std::path::Path) -> cas_types::Agent {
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
#[test]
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

/// The contrast that keeps the shutdown contract honest: a real shutdown
/// still frees the worker's Open/InProgress/Blocked bindings.
#[test]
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
#[test]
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

#[test]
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
#[test]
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
#[test]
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
#[test]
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
#[test]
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
#[test]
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
#[test]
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
#[test]
pub fn resolve_live_worker_harness_returns_codex_after_config_change() {
    let (_temp, cas_dir) = cas_dir_with_config("[llm.worker]\nharness = \"codex\"\n");
    let harness = resolve_live_worker_harness(&cas_dir);
    assert_eq!(
        harness,
        cas_mux::SupervisorCli::Codex,
        "live config with worker.harness=codex must yield SupervisorCli::Codex"
    );
}

#[test]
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
#[test]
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
#[test]
pub fn resolve_live_worker_harness_falls_back_on_unknown_harness_string() {
    let (_temp, cas_dir) = cas_dir_with_config("[llm.worker]\nharness = \"chatgpt\"\n");
    let harness = resolve_live_worker_harness(&cas_dir);
    assert_eq!(
        harness,
        cas_mux::SupervisorCli::Claude,
        "unknown harness string must fall back to SupervisorCli::Claude"
    );
}
