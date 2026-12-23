// Drives `cas_factory_runtime::factory::daemon::runtime::lifecycle::communication_summary_tests` through hosts only this application installs.

use crate::ui::factory::daemon::runtime::lifecycle::lifecycle_test_hooks;

#[tokio::test]
async fn factory_teardown_reports_and_releases_unfinished_worker_cas_affc() {
    use std::io::Read;
    use std::os::unix::net::UnixStream;
    for owned in [true, false] {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let project = tempfile::tempdir().unwrap();
    let repo = project.path();
    let outside = tempfile::tempdir().unwrap();
    let (writer, external, ready) = (outside.path().join("writer.sh"), outside.path().join("rows.log"), outside.path().join("ready"));
    std::fs::write(&writer, r#"i=$(( $(cat checkpoint.txt 2>/dev/null | wc -l) + 1 ))
while [ "$i" -le "$1" ]; do
  echo "row-$i" >> "$2" && echo "row-$i" >> checkpoint.txt && git add checkpoint.txt \
&& git -c core.hooksPath=/dev/null commit -qm "checkpoint row-$i" || exit 1
  i=$((i + 1))
done
"#).unwrap();
    assert!(crate::bounded_process::Command::new("mkfifo").arg(&ready).status().unwrap().success());
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git").args(args).current_dir(repo).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    let worker = "unfinished-worker";
    let source = format!("factory/{worker}");
    git(&["init", "-b", source.as_str()]);
    git(&["config", "user.name", "Fixture"]);
    git(&["config", "user.email", "fixture@example.invalid"]);
    std::fs::write(repo.join("work.txt"), "parked\n").unwrap();
    git(&["add", "work.txt"]);
    git(&["commit", "-m", "parked"]);
    git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    let origin = tempfile::tempdir().unwrap();
    git(&["init", "--bare", origin.path().to_str().unwrap()]);
    git(&["remote", "add", "origin", origin.path().to_str().unwrap()]);
    let root = crate::store::init_cas_dir(repo).unwrap();
    std::fs::write(repo.join("dirty.txt"), "keep this\n").unwrap();
    // Ignore the store so the only dirty input is the operator's file.
    std::fs::write(repo.join(".git/info/exclude"), ".cas/\n").unwrap();
    let mut daemon = crate::ui::factory::daemon::runtime::provisioning_tests::daemon(&root);
    let supervisor = daemon.app.supervisor_name().to_string();
    let session = daemon.session_name.clone();
    let metadata = crate::ui::factory::session::create_metadata(
        &session, std::process::id(), &supervisor, &[], None, None, None,
    );
    daemon.session_manager.save_daemon_metadata(metadata, &root).unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    let mut lead = cas_types::Agent::new("lead-affc".into(), supervisor.clone());
    lead.role = cas_types::AgentRole::Supervisor;
    lead.machine_id = Some(cas_types::Agent::get_or_generate_machine_id());
    lead.factory_session = Some(session.clone());
    agents.register(&lead).unwrap();
    crate::supervisor_continuity::record_end(&root, &lead.id, Some("prompt_input_exit")).unwrap();
    let batch = format!("sh '{}' 7 '{}'; echo $? > '{}'; exec sleep 300", writer.display(), external.display(), ready.display());
    let pty = cas_mux::Pty::spawn(worker, cas_mux::PtyConfig {
        command: "/bin/sh".into(), args: vec!["-c".into(), batch], cwd: Some(repo.to_path_buf()),
        env: vec![], env_remove: vec![], rows: 24, cols: 80,
    }).unwrap();
    assert_eq!(std::fs::read_to_string(&ready).unwrap().trim(), "0", "7 of 31 writes checkpointed");
    let checkpoint = git(&["rev-parse", "HEAD"]);
    let worker_pid = pty.process_group_id().unwrap();
    if owned {
        crate::ui::factory::process_groups::track(&root, worker, &session, worker_pid).unwrap();
    }
    daemon.app.adopt_worker_pane_for_test(cas_mux::Pane::with_pty(
        worker, cas_mux::PaneKind::Worker, pty, 24, 80, cas_mux::SupervisorCli::Codex,
    ).unwrap());
    let mut agent = cas_types::Agent::new("worker-affc".into(), worker.into());
    agent.role = cas_types::AgentRole::Worker;
    agent.factory_session = Some(session.clone());
    agent.pid = Some(worker_pid);
    cas_runtime::process_liveness::stamp_pid_fingerprint(&mut agent, worker_pid);
    agent.metadata.insert("clone_path".into(), repo.display().to_string());
    agents.register(&agent).unwrap();
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    let mut task = cas_types::Task::new("cas-unfinished".into(), "Unfinished work".into());
    task.assignee = Some(worker.into());
    task.status = cas_types::TaskStatus::InProgress;
    tasks.add(&task).unwrap();
    agents.try_claim(&task.id, &agent.id, 1800, None).unwrap();
    daemon.listener.set_nonblocking(true).unwrap();
    let mut client = UnixStream::connect(root.join("test.sock")).unwrap();
    daemon.accept_clients().unwrap();
    // cas-7d2d: any teardown abandons a queued Commander command, and a
    // failing receipt store must not skip the teardown that follows.
    use crate::store::supervisor_commands as commands;
    let pid = std::process::id();
    let queued = serde_json::json!({"receipt":{"device_id":"device-a","client_ref":"queued-at-end","command":"compact","phase":"queued","detail":"","output":"","interactive":false},
        "at":chrono::Utc::now(),"before":"","before_command":"","reload_before":null,
        "birth":{"daemon_pid":pid,"daemon_pid_starttime":cas_runtime::process_liveness::read_pid_starttime(pid)}});
    assert!(commands::write(&root, &session, &supervisor, &queued, commands::Write::Reserve).unwrap());
    if !owned {
        rusqlite::Connection::open(root.join("cas.db")).unwrap().execute_batch("CREATE TRIGGER fail_command_receipts BEFORE UPDATE ON metadata
            WHEN new.key LIKE 'commander.command.v1.%' BEGIN SELECT RAISE(ABORT, 'forced receipt failure'); END;").unwrap();
    }
    let supervisor_name = supervisor.clone();
    daemon.cleanup().await.unwrap();
    let receipt = daemon.session_manager.ended_sessions().unwrap().remove(0);
    drop(daemon);
    let phase = commands::load(&root, &session, &supervisor_name).unwrap()[0]["receipt"]["phase"].clone();
    assert_eq!(phase, if owned { "refused" } else { "queued" }, "queued command after teardown (store failing: {})", !owned);
    let mut output = String::new();
    client.read_to_string(&mut output).unwrap();
    let recovered = tasks.get(&task.id).unwrap();
    let outcome = if owned { "stopped; held_for_recovery=1; released=0" }
        else { "stop unverified; tasks retained for recovery" };
    let mut failures = Vec::new();
    if !(output.contains(worker) && output.contains(&task.id)
        && output.contains("dirty_files=1") && output.contains("unpushed_commits=7")
        && output.contains(outcome)) {
        failures.push(format!("missing terminal teardown evidence: {output:?}"));
    }
    if owned && (recovered.status != cas_types::TaskStatus::Blocked || !cas_types::task_assignee_matches(recovered.assignee.as_deref(), "", worker)) {
        failures.push(format!("interrupted task not held: {:?} {:?}", recovered.status, recovered.assignee));
    }
    if owned {
        assert!(agents.get_lease(&task.id).unwrap().is_none(), "stopped worker's lease is released");
        let hold = lifecycle_test_hooks().read_hold(tasks.as_ref(), &task.id).unwrap().unwrap();
        assert_eq!(hold.who, format!("factory-session-end:{session}"));
        assert!(recovered.notes.contains(&checkpoint) && recovered.notes.contains(&repo.display().to_string()));
        assert!(tasks.list_ready().unwrap().iter().all(|ready| ready.id != task.id));
        let second = crate::ui::factory::app::render_and_ops::epic_workers::assign_task_to_new_worker_with_review(&root, &task.id, "second-writer");
        assert!(second.is_err(), "a replacement cannot take interrupted work anonymously");
        assert_eq!(tasks.get(&task.id).unwrap().assignee.as_deref(), Some(worker));
        let mut successor = cas_types::Agent::new("successor-affc".into(), "successor-affc".into());
        successor.role = cas_types::AgentRole::Supervisor;
        agents.register(&successor).unwrap();
        env.set("CAS_AGENT_ROLE", "supervisor");
        let service = lifecycle_test_hooks().task_tools(&root, successor.id.clone());
        let payload = serde_json::json!({"branch": source, "head": checkpoint, "expected_remote": ""});
        let recover = serde_json::json!({
            "action": "recover_branch", "task_id": task.id, "payload": payload.to_string(),
        });
        service.factory(recover).await.unwrap();
        let published = crate::bounded_process::Command::new("git").arg("-C").arg(origin.path())
            .arg("rev-parse").arg(format!("refs/heads/factory/successor-affc-{}", task.id)).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&published.stdout).trim(), checkpoint);
        let receiver_path = root.join("worktrees/resumed-worker");
        git(&["worktree", "add", "-b", "factory/resumed-worker", receiver_path.to_str().unwrap(), "refs/remotes/origin/main"]);
        let mut receiver = cas_types::Agent::new("resumed-worker-id".into(), "resumed-worker".into());
        receiver.role = cas_types::AgentRole::Worker;
        receiver.parent_id = Some(successor.id.clone());
        receiver.metadata.insert("clone_path".into(), receiver_path.display().to_string());
        agents.register(&receiver).unwrap();
        let transfer = serde_json::json!({
            "action": "transfer", "id": task.id, "to_agent": receiver.name, "adopt_branch": true,
        });
        let transfer = service.task(transfer).await.unwrap();
        assert_ne!(transfer.is_error, Some(true), "{transfer:?}");
        let resumed = tasks.get(&task.id).unwrap();
        assert_eq!(resumed.assignee.as_deref(), Some("resumed-worker"));
        assert_eq!(resumed.status, cas_types::TaskStatus::Blocked, "resumption fabricates no completion");
        assert!(crate::bounded_process::Command::new("sh").arg(&writer).arg("31").arg(&external)
            .current_dir(&receiver_path).status().unwrap().success());
        let expected: Vec<_> = (1..=31).map(|row| format!("row-{row}")).collect();
        assert_eq!(std::fs::read_to_string(&external).unwrap().lines().collect::<Vec<_>>(), expected,
            "each external write lands once: 7 before the exit, 24 after adoption");
    } else {
        assert!(agents.get(&agent.id).is_ok(), "unverified stop retains its registered owner");
        assert_eq!(recovered.assignee.as_deref(), Some(worker));
    }
    if receipt.ended.reason != "prompt_input_exit" {
        failures.push(format!("wrong exit reason: {}", receipt.ended.reason));
    }
    let durable = serde_json::to_value(&receipt).unwrap();
    if !durable["ended"]["worker_states"].as_array().is_some_and(|rows| rows.iter().any(|row| {
        row.as_str().is_some_and(|line| line.contains(worker) && line.contains(&task.id)
            && line.contains("dirty_files=1") && line.contains("unpushed_commits=7")
            && line.contains(outcome))
    })) {
        failures.push(format!("missing durable worker state: {durable}"));
    }
    assert_eq!(std::fs::read_to_string(repo.join("dirty.txt")).unwrap(), "keep this\n");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    }
}
