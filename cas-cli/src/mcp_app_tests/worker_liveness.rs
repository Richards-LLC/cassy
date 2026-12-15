//! MCP tests from `crates/cas-mcp-server/src/tools/service/worker_liveness/tests.rs` that need the `cas` application.

// Drive real /proc evidence with acknowledged CPU work, not sleeps or a
// fabricated cpu_busy. Every process stays alive and quiescent between commands.
#[cfg(target_os = "linux")]
struct CpuTree {
    harness: std::process::Child,
    output: std::io::BufReader<std::process::ChildStdout>,
    agent: cas_types::Agent,
    log_dir: tempfile::TempDir,
}

#[cfg(target_os = "linux")]
impl CpuTree {
    fn new(depth: u32) -> Self {
        let script = r#"
import subprocess, sys, time
script, depth = sys.argv[1], int(sys.argv[2])
child = None
if depth:
    child = subprocess.Popen(['python3', '-u', '-c', script, script, str(depth - 1), sys.argv[3]],
                             stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
    assert child.stdout.readline().strip() == 'ready'
print('ready', flush=True)
for line in sys.stdin:
    command = line.strip()
    if command == 'harness' or (command == 'work' and child is None):
        end = time.process_time() + 0.15
        while time.process_time() < end:
            pass
    elif command == 'write' and child is None:
        with open(sys.argv[3], 'a') as log:
            log.write('passing test\n')
    elif command == 'burn':
        # Forwarded without an ack: the leaf waits, then burns CPU and writes
        # nothing, so only its CPU can show progress.
        if child:
            child.stdin.write('burn\n')
            child.stdin.flush()
        else:
            time.sleep(1.0)
            end = time.process_time() + 0.3
            while time.process_time() < end:
                pass
        continue
    elif command == 'start_repl':
        assert child is None
        child = subprocess.Popen(['node_repl', '-u', '-c', script, script, '0', sys.argv[3]],
                                 executable='python3', stdin=subprocess.PIPE,
                                 stdout=subprocess.PIPE, text=True)
        assert child.stdout.readline().strip() == 'ready'
    elif command == 'exit_leaf' and child is None:
        print('done', flush=True)
        break
    elif child:
        child.stdin.write(command + '\n')
        child.stdin.flush()
        assert child.stdout.readline().strip() == 'done'
        if command == 'exit_leaf':
            child.stdin.close()
            assert child.wait(timeout=10) == 0
            child = None
    print('done', flush=True)
if child:
    child.stdin.close()
    assert child.wait(timeout=5) == 0
"#;
        let log_dir = tempfile::tempdir().unwrap();
        let mut harness = crate::bounded_process::Command::new("python3")
            .arg0("claude")
            .args(["-u", "-c", script, script, &depth.to_string()])
            .arg(log_dir.path().join("tests.log"))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let output = std::io::BufReader::new(harness.stdout.take().unwrap());
        let mut agent =
            cas_types::Agent::new(format!("cpu-tree-{}", harness.id()), "worker".into());
        agent.pid = Some(harness.id());
        agent.pid_starttime = crate::mcp::daemon::read_pid_starttime(harness.id());
        let mut tree = Self {
            harness,
            output,
            agent,
            log_dir,
        };
        tree.read_ack("ready");
        tree
    }

    fn read_ack(&mut self, expected: &str) {
        use std::io::BufRead;
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        assert_eq!(line.trim(), expected);
    }

    fn work(&mut self, command: &str) {
        use std::io::Write;
        writeln!(self.harness.stdin.as_mut().unwrap(), "{command}").unwrap();
        self.read_ack("done");
    }

    fn send(&mut self, command: &str) {
        use std::io::Write;
        writeln!(self.harness.stdin.as_mut().unwrap(), "{command}").unwrap();
    }
}

#[cfg(target_os = "linux")]
impl Drop for CpuTree {
    fn drop(&mut self) {
        drop(self.harness.stdin.take());
        self.harness.wait().unwrap();
    }
}

// GH #1606: a live child writes passing tests without updating its owner's
// transcript. Exercise status, director health and the progress watchdog on
// the same owned tree; then leave it alive but silent until recovery is due.
#[cfg(target_os = "linux")]
#[test]
fn advancing_child_logs_prevent_false_recovery_cas_8a87() {
    use crate::mcp::tools::core::workflow_bindings::test_fixtures::FactoryTestHost;
    use crate::mcp::tools::service::worker_liveness::Liveness;
    use cas_types::{Agent, AgentRole, Task, TaskStatus};
    use chrono::Utc;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    const SESSION: &str = "child-progress-cas-8a87";
    env.set("CAS_FACTORY_SESSION", SESSION);
    let repo = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(repo.path()).unwrap();
    let mut tree = CpuTree::new(2);
    tree.agent.role = AgentRole::Worker;
    tree.agent.factory_session = Some(SESSION.into());
    tree.agent.metadata.insert("worker_cli".into(), "codex".into());
    tree.agent.metadata.insert("clone_path".into(), repo.path().display().to_string());
    tree.agent.metadata.insert("worker_account_dir".into(), env.home().display().to_string());
    let agents = crate::store::open_agent_store(&root).unwrap();
    agents.register(&tree.agent).unwrap();
    let mut supervisor = Agent::new_with_role("supervisor-8a87".into(), "supervisor".into(), AgentRole::Supervisor);
    supervisor.factory_session = Some(SESSION.into());
    agents.register(&supervisor).unwrap();
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    let mut task = Task::new("cas-8a87-fixture".into(), "Long non-Rust gate".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some(tree.agent.id.clone());
    tasks.add(&task).unwrap();
    let rollout = env.home().join("sessions/2026/11/10/rollout-child-progress.jsonl");
    std::fs::create_dir_all(rollout.parent().unwrap()).unwrap();
    let now = Utc::now();
    let cold = now - chrono::Duration::hours(3);
    let meta = serde_json::json!({"type":"session_meta","payload":{"session_id":tree.agent.id,"cwd":repo.path(),"originator":"codex_cli_rs","source":"cli"}});
    let start = serde_json::json!({"timestamp":cold.to_rfc3339(),"type":"event_msg","payload":{"type":"task_started"}});
    std::fs::write(&rollout, format!("{meta}\n{start}\n")).unwrap();
    std::fs::File::open(&rollout).unwrap().set_modified(cold.into()).unwrap();
    let owner = tree.agent.clone();
    let status = |at| crate::mcp::tools::service::factory_ops::liveness_rows::worker_liveness_for_agent(&root, &owner, at, 300);
    let sweep = |at| FactoryTestHost::sweep_progress_watchdog(&root, SESSION, at);
    let confirm_health = |at| FactoryTestHost::worker_health_confirmed(&root, &owner.name, &task.id, at);
    assert_eq!(status(now).state, Liveness::Stalled); // Cold sample never proves progress.
    sweep(now);
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    for minutes in [44, 88, 132] {
        tree.work("write");
        assert!(std::fs::metadata(tree.log_dir.path().join("tests.log")).unwrap().len() > 0);
        let at = now + chrono::Duration::minutes(minutes);
        let got = status(at);
        assert_eq!(got.state, Liveness::Executing, "{}", got.detail());
        // A second consumer must not steal the first consumer's progress delta.
        assert_eq!(status(at).state, Liveness::Executing);
        assert!(!confirm_health(at));
        sweep(at);
    }
    assert!(queue.peek_all(50).unwrap().is_empty());
    let silent = now + chrono::Duration::minutes(138);
    assert_eq!(status(silent).state, Liveness::Stalled);
    assert!(confirm_health(silent), "a sleeping descendant cannot suppress recovery forever");
    // Neither a new session nor a reused root PID may borrow cached progress.
    tree.work("write");
    assert_eq!(status(silent).state, Liveness::Executing);
    sweep(silent);
    let mut foreign = tree.agent.clone();
    foreign.factory_session = Some("another-session".into());
    assert_eq!(crate::mcp::tools::service::factory_ops::liveness_rows::worker_liveness_for_agent(&root, &foreign, silent, 300).state, Liveness::Stalled);
    foreign.pid_starttime = Some(0);
    assert_ne!(crate::mcp::tools::service::factory_ops::liveness_rows::worker_liveness_for_agent(&root, &foreign, silent, 300).state, Liveness::Executing);
    for minutes in [184, 229] {
        sweep(now + chrono::Duration::minutes(minutes));
    }
    let rows = queue.peek_all(50).unwrap();
    assert_eq!(rows.iter().filter(|row| row.target == "supervisor").count(), 2);
    assert_eq!(rows.iter().filter(|row| row.target == "operator").count(), 1);

    // cas-0125: once the turn has finished, the worker reads waiting_for_input
    // only while no child it owns is advancing; a background build or test it
    // started keeps it executing. Same real tree and sampling boundary.
    let finished_at = now + chrono::Duration::minutes(290);
    let done = serde_json::json!({"timestamp":finished_at.to_rfc3339(),"type":"event_msg","payload":{"type":"task_complete"}});
    std::fs::write(&rollout, format!("{meta}\n{start}\n{done}\n")).unwrap();
    std::fs::File::open(&rollout).unwrap().set_modified(finished_at.into()).unwrap();
    let after = now + chrono::Duration::minutes(300);
    status(after); // Warm the cache past the last sweep; no work since then.
    tree.work("write");
    let advancing = status(after);
    assert_eq!(advancing.state, Liveness::Executing, "{}", advancing.detail());
    assert_eq!(status(after).state, Liveness::Executing);
    // The advance ages out of the stall window and the idle worker reads idle again.
    let quiet = status(after + chrono::Duration::minutes(10));
    assert_eq!(quiet.state, Liveness::WaitingForInput, "{}", quiet.detail());
    // CPU burned by the harness itself is not an owned child advancing.
    tree.work("harness");
    let harness_only = status(after + chrono::Duration::minutes(11));
    assert_eq!(harness_only.state, Liveness::WaitingForInput, "{}", harness_only.detail());
    // A new session or a reused root PID gets a cold sample, so it cannot borrow the owned child's advance.
    tree.work("write");
    let later = after + chrono::Duration::minutes(12);
    let mut foreign = tree.agent.clone();
    foreign.factory_session = Some("finished-turn-session".into());
    assert_ne!(crate::mcp::tools::service::factory_ops::liveness_rows::worker_liveness_for_agent(&root, &foreign, later, 300).state, Liveness::Executing);
    foreign.factory_session = tree.agent.factory_session.clone();
    foreign.pid_starttime = Some(0);
    assert_ne!(crate::mcp::tools::service::factory_ops::liveness_rows::worker_liveness_for_agent(&root, &foreign, later, 300).state, Liveness::Executing);
    assert_eq!(status(later).state, Liveness::Executing);
    // A child that only burns CPU, writing nothing, is advancing too. Forwarding
    // the command wrote to the pipes, so read that sample first; the last
    // advance is then older than the stall window and only the CPU can say so.
    tree.send("burn");
    status(after + chrono::Duration::minutes(13));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let busy = loop {
        let got = status(after + chrono::Duration::minutes(20));
        if got.state == Liveness::Executing || std::time::Instant::now() > deadline { break got; }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    assert_eq!(busy.state, Liveness::Executing, "{}", busy.detail());
    // The child exits while the worker stays alive and inactive: once the
    // window passes with nothing advancing, it reads idle again.
    tree.work("exit_leaf");
    // The exit's own teardown CPU lands in the first sample after it; read that
    // sample, then let the window pass with nothing running.
    status(after + chrono::Duration::minutes(21));
    let gone = status(after + chrono::Duration::minutes(30));
    assert_eq!(gone.state, Liveness::WaitingForInput, "{}", gone.detail());
    tree.work("start_repl");
    let repl_at = after + chrono::Duration::minutes(31);
    assert_eq!(status(repl_at).state, Liveness::WaitingForInput);
    tree.work("write");
    assert_eq!(status(repl_at + chrono::Duration::seconds(1)).state, Liveness::WaitingForInput);
}
