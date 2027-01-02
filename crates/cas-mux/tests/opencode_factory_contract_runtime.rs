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
#[path = "../../cas-runtime/src/test_env_guard.rs"]
mod test_env_guard;

use cas_mux::transport::TransportKind;
use cas_mux::{Effort, Mux, MuxConfig, SupervisorCli, WorkerSpec};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const LEAD: &str = "opencode-live-lead";
const WORKERS: [&str; 2] = ["opencode-live-one", "opencode-live-two"];

fn git(folder: &Path, args: &[&str]) {
    let output = Command::new("git").args(args).current_dir(folder).output().unwrap();
    assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
}

struct Factory {
    root: Arc<tempfile::TempDir>,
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
        Self::launch_on(model, Some(Effort::Low), None)
    }

    /// Launch on `model`, with `settings` as the project's own `opencode.json`.
    fn launch_on(model: String, effort: Option<Effort>, settings: Option<Value>) -> Self {
        Self::launch_in(Self::project(settings), model, effort)
    }

    fn project(settings: Option<Value>) -> Arc<tempfile::TempDir> {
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
        if let Some(settings) = settings {
            std::fs::write(project.join("opencode.json"), settings.to_string()).unwrap();
        }
        git(&project, &["add", "-A"]);
        git(&project, &["commit", "-q", "--allow-empty", "-m", "chore: start"]);
        git(&project, &["remote", "add", "origin", remote.to_str().unwrap()]);
        git(&project, &["push", "-q", "-u", "origin", "main"]);
        for worker in WORKERS {
            let worktree = cas_root.join("worktrees").join(worker);
            git(&project, &["worktree", "add", "-q", "-b", &format!("factory/{worker}"), worktree.to_str().unwrap()]);
        }
        Arc::new(root)
    }

    fn launch_in(root: Arc<tempfile::TempDir>, model: String, effort: Option<Effort>) -> Self {
        let project = root.path().join("project");
        let cas_root = project.join(".cas");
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
                effort,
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
        let reply = BufReader::new(child.stdout.take().unwrap())
            .lines()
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

/// A model server on this machine: `loaded` is what it lists, `asked` every
/// completion it was sent, as (model, whole request).
struct ModelServer {
    port: u16,
    loaded: Arc<Mutex<Vec<&'static str>>>,
    asked: Arc<Mutex<Vec<(String, String)>>>,
}

impl ModelServer {
    fn start(models: &[&'static str]) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let server = Self {
            port: listener.local_addr().unwrap().port(),
            loaded: Arc::new(Mutex::new(models.to_vec())),
            asked: Arc::default(),
        };
        let (loaded, asked) = (server.loaded.clone(), server.asked.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (loaded, asked) = (loaded.clone(), asked.clone());
                std::thread::spawn(move || Self::answer(stream, &loaded, &asked));
            }
        });
        server
    }

    fn answer(mut stream: std::net::TcpStream, loaded: &Mutex<Vec<&str>>, asked: &Mutex<Vec<(String, String)>>) -> Option<()> {
        let mut reader = BufReader::new(stream.try_clone().ok()?);
        let (mut head, mut length) = (String::new(), 0);
        while reader.read_line(&mut head).ok()? > 2 {
            let line = head.lines().last()?.to_ascii_lowercase();
            length = line.strip_prefix("content-length:").map_or(length, |value| value.trim().parse().unwrap());
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).ok()?;
        let (kind, reply) = if head.starts_with("GET") {
            let data: Vec<Value> = loaded.lock().unwrap().iter().map(|id| json!({"id": id, "object": "model"})).collect();
            ("application/json", json!({"object": "list", "data": data}).to_string())
        } else {
            let request: Value = serde_json::from_slice(&body).ok()?;
            let model = request["model"].as_str()?.to_string();
            let part = |delta: Value, finish: Value| {
                let chunk = json!({"id": "c", "object": "chat.completion.chunk", "created": 1, "model": model,
                    "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
                    "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}});
                format!("data: {chunk}\n\n")
            };
            let reply = part(json!({"role": "assistant", "content": "READY"}), Value::Null) + &part(json!({}), "stop".into()) + "data: [DONE]\n\n";
            asked.lock().unwrap().push((model, request.to_string()));
            ("text/event-stream", reply)
        };
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).ok()
    }
}

/// Needs no model of yours: the server is a stand-in, OpenCode is real.
#[test]
#[ignore = "runs a real opencode against a stand-in model server"]
fn a_model_loaded_after_the_settings_were_written_runs_both_roles() {
    let _serial = real_pty_serial::lock();
    let server = ModelServer::start(&["first-model"]);
    let settings = json!({"provider": {"lmstudio": {
        "npm": "@ai-sdk/openai-compatible",
        "options": {"baseURL": format!("http://127.0.0.1:{}/v1", server.port)},
    }}});
    let folder = tempfile::tempdir().unwrap();
    git(folder.path(), &["init", "-q"]);
    std::fs::write(folder.path().join("opencode.json"), settings.to_string()).unwrap();
    let at = cas_mux::OpenCodeAt { folder: folder.path().to_path_buf(), path: None, profile: None };
    let offered = || at.local_models().unwrap().into_iter().filter(|model| model.local && model.problem.is_none())
        .map(|model| model.selector).filter(|model| model.starts_with("lmstudio/")).collect::<Vec<_>>();
    assert_eq!(offered(), ["lmstudio/first-model"]);
    *server.loaded.lock().unwrap() = vec!["mlx-community/fresh:7b", "second-model"];
    assert_eq!(offered(), ["lmstudio/mlx-community/fresh:7b", "lmstudio/second-model"]);

    let mut factory = Factory::launch_on("lmstudio/mlx-community/fresh:7b".into(), None, Some(settings));
    for (pane, marker) in [(LEAD, "marker-from-the-lead"), (WORKERS[0], "marker-from-the-worker")] {
        factory.inject(pane, &format!("Answer READY to {marker}."));
        factory.wait(pane, 60, |_| server.asked.lock().unwrap().iter().any(|(_, request)| request.contains(marker)));
    }
    let models: std::collections::BTreeSet<String> = server.asked.lock().unwrap().iter().map(|(model, _)| model.clone()).collect();
    assert_eq!(models.into_iter().collect::<Vec<_>>(), ["mlx-community/fresh:7b"]);

    let cas_root = factory.cas_root();
    let unloaded = WorkerSpec {
        cli: SupervisorCli::OpenCode, model: Some("lmstudio/first-model".into()), effort: None, ..WorkerSpec::builtin_default()
    };
    let error = factory.mux.add_worker("late", factory.worktree(WORKERS[1]), Some(&cas_root), LEAD, None, Some(unloaded)).unwrap_err();
    assert!(error.to_string().contains("first-model"), "{error}");
}

/// Needs no model of yours: the servers are stand-ins, OpenCode is real. Both
/// profiles give `lab/shared` an address of their own, so each request shows
/// whose settings its agent runs on, over each transport.
#[test]
#[ignore = "runs a real opencode on two throwaway profiles"]
fn a_chosen_profile_runs_the_supervisor_and_its_workers() {
    let _serial = real_pty_serial::lock();
    let mut env = test_env_guard::TestEnvGuard::temp_home();
    let servers = [ModelServer::start(&["shared"]), ModelServer::start(&["shared"])];
    let count = |server: &ModelServer| server.asked.lock().unwrap().len();
    // One project and the same agent names: the second profile must not open
    // the first one's databases.
    for transport in [TransportKind::Pty, TransportKind::Acp] {
        let project = Factory::project(None);
        std::fs::write(project.path().join("project/.cas/config.toml"), format!("[harness.opencode]\ntransport = \"{}\"\n", transport.as_str())).unwrap();
        for (launch, (name, server, other)) in [("work", &servers[0], &servers[1]), ("play", &servers[1], &servers[0])].into_iter().enumerate() {
            let root = env.home().join(format!(".opencode-{name}"));
            std::fs::create_dir_all(root.join("config/opencode")).unwrap();
            std::fs::write(root.join("config/opencode/opencode.json"), json!({"provider": {"lab": {
                "npm": "@ai-sdk/openai-compatible",
                "options": {"baseURL": format!("http://127.0.0.1:{}/v1", server.port)},
            }}}).to_string()).unwrap();
            env.set(cas_pty::opencode::ACCOUNT_ROOT_ENV, &root);
            let elsewhere = count(other);
            let mut factory = Factory::launch_in(project.clone(), "lab/shared".into(), None);
            for pane in [LEAD, WORKERS[0], WORKERS[1]] {
                assert_eq!(factory.mux.get(pane).unwrap().transport_kind(), transport);
                let marker = format!("marker-{transport:?}-{name}-{pane}");
                factory.inject(pane, &format!("Answer READY to {marker}."));
                factory.wait(pane, 60, |_| server.asked.lock().unwrap().iter().any(|(_, request)| request.contains(&marker)));
                let own = std::fs::read_dir(factory.cas_root().join("opencode/agents").join(pane)).unwrap();
                let databases = own.filter(|entry| entry.as_ref().unwrap().path().join("opencode.db").is_file()).count();
                assert_eq!(databases, launch + 1, "{pane} has a database of its own on each profile");
            }
            assert_eq!(count(other), elsewhere, "{name} reached the other profile's server");
        }
    }
}

/// Needs no model of yours: the servers are stand-ins, OpenCode is real.
#[test]
#[ignore = "runs a real opencode against two stand-in model servers"]
fn a_running_supervisor_moves_to_another_loaded_model_and_keeps_its_conversation() {
    let _serial = real_pty_serial::lock();
    let (first, second) = (ModelServer::start(&["model-a"]), ModelServer::start(&["org/model-b"]));
    let provider = |server: &ModelServer| json!({
        "npm": "@ai-sdk/openai-compatible",
        "options": {"baseURL": format!("http://127.0.0.1:{}/v1", server.port)},
    });
    let mut bench = provider(&second);
    bench["models"] = json!({"org/model-b": {"variants": {"medium": {"reasoningEffort": "medium"}}}});
    let settings = json!({"provider": {"studio": provider(&first), "bench": bench}});
    let saved_settings = settings.to_string();
    let mut factory = Factory::launch_on("studio/model-a".into(), None, Some(settings));
    let cas_root = factory.cas_root();
    let session = factory.mux.get(LEAD).unwrap().harness_session_id().unwrap();
    // The models asked with `marker` in the request, and whether one of them also held `earlier`.
    let asked = |server: &ModelServer, marker: &str, earlier: &str| server.asked.lock().unwrap().iter()
        .any(|(_, request)| request.contains(marker) && request.contains(earlier));
    let idle = |factory: &Factory| factory.state(LEAD).unwrap()["liveness"] == "idle";
    let pick = |factory: &mut Factory, id: &str, model: &str, variant: Option<&str>| {
        let expires_at = std::time::UNIX_EPOCH.elapsed().unwrap().as_millis() as u64 + 10_000;
        cas_mux::request_opencode_model(&cas_root, &session, &cas_mux::OpenCodeModelRequest { id: id.into(), model: model.into(), variant: variant.map(str::to_owned), expires_at }).unwrap();
        let answered = || cas_mux::opencode_model_answer(&cas_root, &session).filter(|answer| answer.id == id);
        factory.wait(LEAD, 20, |_| answered().is_some());
        answered().unwrap()
    };

    factory.inject(LEAD, "Answer READY to marker-one.");
    factory.wait(LEAD, 60, |factory| asked(&first, "marker-one", "") && idle(factory));

    let switched = pick(&mut factory, "to-b", "bench/org/model-b", None);
    assert!(switched.switched, "{switched:?}");
    factory.inject(LEAD, "Answer READY to marker-two.");
    factory.wait(LEAD, 60, |factory| asked(&second, "marker-two", "marker-one") && idle(factory));
    assert!(!asked(&first, "marker-two", ""), "the earlier model was asked after the switch");
    assert!(factory.screen(LEAD).contains("model-b"), "{}", factory.screen(LEAD));

    assert!(!pick(&mut factory, "again", "bench/org/model-b", None).switched, "the current model is no change");

    let level = pick(&mut factory, "level", "bench/org/model-b", Some("medium"));
    assert!(level.switched && level.active_variant.as_deref() == Some("medium"), "{level:?}");

    // The picker still showed `model-a`; its server has unloaded it since.
    first.loaded.lock().unwrap().clear();
    let stale = pick(&mut factory, "stale", "studio/model-a", None);
    assert!(!stale.switched, "{stale:?}");
    factory.inject(LEAD, "Answer READY to marker-three.");
    factory.wait(LEAD, 60, |factory| asked(&second, "marker-three", "marker-one") && idle(factory));
    assert!(asked(&second, "marker-three", r#""reasoning_effort":"medium""#));
    assert_eq!(std::fs::read_to_string(factory.root.path().join("project/opencode.json")).unwrap(), saved_settings);
    assert!(!asked(&first, "marker-three", ""));
    assert_eq!(factory.mux.get(LEAD).unwrap().harness_session_id().as_deref(), Some(session.as_str()));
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
