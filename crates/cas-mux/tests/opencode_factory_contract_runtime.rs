#![cfg_attr(test, allow(clippy::disallowed_methods))]
//! Live check of the OpenCode 2.x factory launch (cas-d9c5f237): a real
//! `opencode`, a real `cas serve` and the real `Mux` launch, injection and
//! cancel, in a throwaway repository.
//!
//! Name a model your OpenCode configuration offers:
//! `CAS_OPENCODE_LIVE_MODEL=provider/model cargo test -p cas-mux --test
//! opencode_factory_contract_runtime -- --ignored --nocapture`

#[path = "support/real_pty_serial.rs"]
mod real_pty_serial;

use cas_mux::{Effort, Mux, MuxConfig, SupervisorCli, WorkerSpec};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const LEAD: &str = "opencode-live-lead";
const WORKERS: [&str; 2] = ["opencode-live-one", "opencode-live-two"];

fn git(folder: &Path, args: &[&str]) {
    let output = Command::new("git").args(args).current_dir(folder).output().unwrap();
    assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
}

struct Factory {
    root: tempfile::TempDir,
    mux: Mux,
    runtime: tokio::runtime::Runtime,
}

impl Factory {
    fn cas_root(&self) -> PathBuf {
        self.root.path().join("project/.cas")
    }

    fn worktree(&self, worker: &str) -> PathBuf {
        self.cas_root().join("worktrees").join(worker)
    }

    fn launch() -> Self {
        let model = std::env::var("CAS_OPENCODE_LIVE_MODEL").expect("CAS_OPENCODE_LIVE_MODEL=provider/model");
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let remote = root.path().join("remote.git");
        std::fs::create_dir_all(&project).unwrap();
        git(root.path(), &["init", "-q", "--bare", "-b", "main", remote.to_str().unwrap()]);
        git(&project, &["init", "-q", "-b", "main"]);
        git(&project, &["config", "user.email", "opencode-live@example.invalid"]);
        git(&project, &["config", "user.name", "OpenCode Live"]);
        let cas_root = project.join(".cas");
        let init = Command::new("cas")
            .args(["init", "-y", "--no-integrations"])
            .current_dir(&project)
            .env("CAS_ROOT", &cas_root)
            .output()
            .unwrap();
        assert!(init.status.success(), "{}", String::from_utf8_lossy(&init.stderr));
        git(&project, &["add", "-A"]);
        git(&project, &["commit", "-q", "--allow-empty", "-m", "chore: start"]);
        git(&project, &["remote", "add", "origin", remote.to_str().unwrap()]);
        git(&project, &["push", "-q", "-u", "origin", "main"]);
        for worker in WORKERS {
            let worktree = cas_root.join("worktrees").join(worker);
            git(&project, &["worktree", "add", "-q", "-b", &format!("factory/{worker}"), worktree.to_str().unwrap()]);
        }

        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _inside = runtime.enter();
        let mut mux = Mux::factory(MuxConfig {
            cwd: project.clone(),
            cas_root: Some(cas_root.clone()),
            workers: 0,
            supervisor_name: LEAD.into(),
            supervisor_cli: SupervisorCli::OpenCode,
            worker_cli: SupervisorCli::OpenCode,
            supervisor_model: Some(model.clone()),
            include_director: false,
            rows: 40,
            cols: 120,
            ..MuxConfig::default()
        })
        .expect("launch the supervisor");
        for worker in WORKERS {
            let spec = WorkerSpec {
                cli: SupervisorCli::OpenCode,
                model: Some(model.clone()),
                effort: Some(Effort::Low),
                ..WorkerSpec::builtin_default()
            };
            mux.add_worker(worker, cas_root.join("worktrees").join(worker), Some(&cas_root), LEAD, None, Some(spec))
                .expect("launch a worker");
        }
        drop(_inside);
        let mut factory = Self { root, mux, runtime };
        for pane in [LEAD, WORKERS[0], WORKERS[1]] {
            factory.wait(pane, 90, |factory| factory.mux.pane_ready_for_injection(pane) && factory.state(pane).is_some());
        }
        factory
    }

    /// What Cassy's plugin recorded for `pane`'s own session.
    fn state(&self, pane: &str) -> Option<Value> {
        let session = self.mux.get(pane)?.harness_session_id()?;
        let path = self.cas_root().join(format!("opencode/sessions/{session}.json"));
        serde_json::from_slice(&std::fs::read(path).ok()?).ok()
    }

    fn screen(&self, pane: &str) -> String {
        let pane = self.mux.get(pane).unwrap();
        (0..pane.rows()).filter_map(|row| pane.dump_live_row(row).ok()).collect::<Vec<_>>().join("\n")
    }

    fn wait(&mut self, pane: &str, seconds: u64, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(seconds);
        while !done(self) {
            assert!(Instant::now() < deadline, "{pane} after {seconds} s: {:?}\n{}", self.state(pane), self.screen(pane));
            self.mux.poll_batch();
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn inject(&mut self, pane: &str, prompt: &str) {
        self.runtime.block_on(self.mux.inject(pane, prompt)).unwrap();
    }

    /// One Cassy tool call, made as the supervisor.
    fn cas(&self, tool: &str, arguments: Value) -> String {
        let mut child = Command::new("cas")
            .arg("serve")
            .current_dir(self.root.path().join("project"))
            .envs([("CAS_AGENT_NAME", "live-observer"), ("CAS_AGENT_ROLE", "supervisor"), ("CAS_FACTORY_MODE", "1")])
            .env("CAS_SESSION_ID", format!("live-observer-{}", std::process::id()))
            .env("CAS_ROOT", self.cas_root())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        for message in [
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "live", "version": "1"}}}),
            json!({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": tool, "arguments": arguments}}),
        ] {
            writeln!(stdin, "{message}").unwrap();
        }
        let reply = std::io::BufRead::lines(std::io::BufReader::new(child.stdout.take().unwrap()))
            .map_while(Result::ok)
            .find_map(|line| serde_json::from_str::<Value>(&line).ok().filter(|reply| reply["id"] == 2))
            .expect("Cassy's answer");
        let _ = child.kill();
        let _ = child.wait();
        reply["result"]["content"][0]["text"].as_str().unwrap_or_else(|| panic!("{reply}")).to_string()
    }

    fn task_for(&self, worker: &str) -> String {
        let created = self.cas("task", json!({
            "action": "create", "title": "Add PROBE.md", "task_type": "chore", "depth": "light", "assignee": worker,
            "description": "Create PROBE.md holding the single line `opencode-live-probe`, commit it and park.",
            "acceptance_criteria": "PROBE.md is committed on the worker's branch.",
        }));
        created
            .split(|character: char| !(character.is_ascii_alphanumeric() || character == '-'))
            .find(|word| word.starts_with("cas-") && word.len() >= 8 && word[4..].chars().all(|c| c.is_ascii_hexdigit()))
            .unwrap_or_else(|| panic!("no task id in {created}"))
            .to_string()
    }
}

impl Drop for Factory {
    fn drop(&mut self) {
        self.mux.kill_all();
    }
}

fn run_shell(command: &str) -> String {
    let arguments = json!({"command": command, "description": "probe"});
    format!("Call the shell tool once with {arguments} and then stop.")
}

#[test]
#[ignore = "runs a real opencode against the model you name"]
fn a_supervisor_and_two_workers_stay_apart_and_an_urgent_message_ends_a_turn() {
    let _serial = real_pty_serial::lock();
    let mut factory = Factory::launch();
    let [one, two] = WORKERS;

    for key in ["opencode_session_id", "cas_session_id", "database", "directory"] {
        let values: std::collections::BTreeSet<String> =
            [LEAD, one, two].iter().map(|pane| factory.state(pane).unwrap()[key].as_str().unwrap().to_string()).collect();
        assert_eq!(values.len(), 3, "{key}: {values:?}");
    }

    let project = factory.root.path().join("project");
    factory.inject(LEAD, &run_shell("touch lead-answered"));
    factory.wait(LEAD, 180, |_| project.join("lead-answered").exists());

    factory.inject(one, &run_shell("sleep 100; touch first-turn-finished"));
    let shell_runs = |factory: &Factory, pane: &str| factory.state(pane).unwrap()["active_tool"]["name"] == "shell";
    factory.wait(one, 180, |factory| shell_runs(factory, one));
    // `two` writes in its own folder while `one` is busy in another.
    factory.inject(two, &run_shell("touch second-worker"));
    let (first, second) = (factory.worktree(one), factory.worktree(two));
    factory.wait(two, 90, |_| second.join("second-worker").exists());
    assert!(shell_runs(&factory, one), "the first worker is still in its turn");

    let started = Instant::now();
    factory
        .runtime
        .block_on(factory.mux.interrupt_and_inject(one, &run_shell("touch urgent-seen"), Duration::from_millis(400)))
        .unwrap();
    factory.wait(one, 60, |_| first.join("urgent-seen").exists());
    eprintln!("urgent message acted on after {:?}", started.elapsed());
    assert!(!first.join("first-turn-finished").exists());
    assert!(!first.join("second-worker").exists());
    assert!(!factory.mux.get(one).unwrap().has_exited(), "the worker outlives the cancel");
}

#[test]
#[ignore = "runs a real opencode against the model you name"]
fn a_worker_takes_its_task_and_parks_it_untouched() {
    let _serial = real_pty_serial::lock();
    let mut factory = Factory::launch();
    let task = factory.task_for(WORKERS[0]);
    factory.inject(WORKERS[0], cas_mux::OPENCODE_WORKER_STARTUP_PROMPT);
    let parked = |factory: &Factory| factory.cas("task", json!({"action": "show", "id": task, "full": true})).contains("AwaitingMerge");
    let deadline = Instant::now() + Duration::from_secs(1200);
    while !parked(&factory) {
        assert!(Instant::now() < deadline, "not parked\n{}", factory.screen(WORKERS[0]));
        let until = Instant::now() + Duration::from_secs(10);
        factory.wait(WORKERS[0], 20, |_| Instant::now() >= until);
    }
    let probe = Command::new("git").args(["show", &format!("factory/{}:PROBE.md", WORKERS[0])])
        .current_dir(factory.root.path().join("remote.git")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&probe.stdout).trim(), "opencode-live-probe");
    eprintln!("{}", factory.cas("task", json!({"action": "show", "id": task, "full": true})));
}

/// Prints what `worker_status` says of one worker that is idle, in a tool call
/// and dead, and checks the plugin's own record of each.
#[test]
#[ignore = "runs a real opencode against the model you name"]
fn status_follows_a_worker_from_idle_to_its_death() {
    let _serial = real_pty_serial::lock();
    let mut factory = Factory::launch();
    let one = WORKERS[0];
    let status = |factory: &Factory, when: &str| {
        eprintln!("== {when}\n{}", factory.cas("factory", json!({"action": "worker_status"})));
    };
    assert_eq!(factory.state(one).unwrap()["liveness"], "idle");
    status(&factory, "idle");
    factory.inject(one, &run_shell("sleep 60"));
    factory.wait(one, 180, |factory| factory.state(one).unwrap()["active_tool"]["name"] == "shell");
    status(&factory, "in a tool call");
    factory.mux.get_mut(one).unwrap().kill_tree_force();
    factory.wait(one, 30, |factory| factory.mux.get(one).unwrap().has_exited());
    status(&factory, "killed");
    let session = factory.mux.get(one).unwrap().harness_session_id().unwrap().to_string();
    let transcript = std::fs::read_to_string(factory.cas_root().join(format!("opencode/sessions/{session}.jsonl"))).unwrap();
    let last: Value = serde_json::from_str(transcript.lines().last().unwrap()).unwrap();
    assert_eq!(last["type"], "tool_started", "{transcript}");
}
