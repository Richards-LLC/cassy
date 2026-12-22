#![cfg_attr(test, allow(clippy::disallowed_methods))]
//! Live conformance probe for the Antigravity (`agy`) factory launch contract
//! (cas-82ca, EPIC cas-1314).
//!
//! This uses the real `PtyConfig::agy` production path, the production hook and
//! MCP installer, a real `agy` binary, a disposable repository and CAS store, an
//! isolated `HOME` (so the operator's agy config is never touched) and a model
//! reached through agy's enterprise-gateway route.
//!
//! Run with a freshly built `cas` first on `PATH`, `agy` 1.5.26 installed, and
//! `AGY_LLM_GATEWAY_URL` and `AGY_LLM_GATEWAY_API_KEY` exported (never printed):
//! `cargo test -p cas-mux --test agy_factory_contract_runtime -- --ignored --nocapture`

#[path = "support/real_pty_serial.rs"]
mod real_pty_serial;

use cas_mux::{Mux, Pane, PaneKind, Pty, PtyConfig, SupervisorCli, agy_worker_contract};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const PANE: &str = "cas-82ca-agy-contract";
const SUPERVISOR: &str = "cas-82ca-live-supervisor";
const MODEL: &str = "gemini-3-flash";
const PROBE_FILE: &str = "AGY_FACTORY_PROBE.md";
const PROBE_MARKER: &str = "CAS-82CA-AGY-FACTORY-PASS";
const AGY_VERSION: &str = "1.5.26";

fn run(mut command: Command, purpose: &str) -> std::process::Output {
    let output = command.output().unwrap_or_else(|error| {
        panic!("{purpose}: failed to execute command: {error}");
    });
    assert!(
        output.status.success(),
        "{purpose}: exit={:?}\nstdout={}\nstderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn git(root: &Path, args: &[&str]) -> std::process::Output {
    let mut command = Command::new("git");
    command.args(args).current_dir(root);
    run(command, &format!("git {}", args.join(" ")))
}

fn which(program: &str) -> PathBuf {
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|value| std::env::split_paths(&value).collect::<Vec<_>>())
        .map(|directory| directory.join(program))
        .find(|path| path.is_file())
        .unwrap_or_else(|| panic!("{program} must be on PATH"))
}

fn initialize_probe(root: &Path, cas_root: &Path) {
    std::fs::create_dir_all(root).expect("create isolated probe repository");
    git(root, &["init", "-q", "-b", "main"]);
    git(
        root,
        &["config", "user.email", "agy-contract@example.invalid"],
    );
    git(root, &["config", "user.name", "Agy Contract Probe"]);
    std::fs::write(
        root.join("README.md"),
        "# Isolated agy factory contract probe\n",
    )
    .expect("write probe readme");
    git(root, &["add", "README.md"]);
    git(root, &["commit", "-q", "-m", "chore: initialize probe"]);

    let mut init = Command::new("cas");
    init.args(["init", "-y", "--no-integrations"])
        .current_dir(root)
        .env("CAS_ROOT", cas_root);
    run(init, "initialize isolated CAS store");
    git(root, &["add", "-A"]);
    git(
        root,
        &["commit", "-q", "-m", "chore: initialize isolated cas"],
    );
}

struct McpClient {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    stdout: BufReader<std::process::ChildStdout>,
    next_id: u64,
}

impl McpClient {
    fn spawn(root: &Path, cas_root: &Path, name: &str, role: &str) -> Self {
        let mut child = Command::new("cas")
            .arg("serve")
            .current_dir(root)
            .env("CAS_ROOT", cas_root)
            .env("CAS_AGENT_NAME", name)
            .env("CAS_AGENT_ROLE", role)
            .env("CAS_FACTORY_MODE", "1")
            .env(
                "CAS_SESSION_ID",
                format!("00000000-0000-4000-8000-{:012x}", std::process::id()),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn isolated cas serve");
        let stdin = child.stdin.take().expect("cas stdin");
        let stdout = BufReader::new(child.stdout.take().expect("cas stdout"));
        let mut client = Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        };
        let response = client.request(
            "initialize",
            json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {"name": "agy-contract-seeder", "version": "1"}
            }),
        );
        assert!(
            response.get("error").is_none(),
            "MCP initialize: {response}"
        );
        writeln!(
            client.stdin,
            "{}",
            json!({
                "jsonrpc": "2.0",
                "method": "notifications/initialized",
                "params": {}
            })
        )
        .expect("write initialized notification");
        client
            .stdin
            .flush()
            .expect("flush initialized notification");
        client
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        writeln!(
            self.stdin,
            "{}",
            json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
        )
        .expect("write MCP request");
        self.stdin.flush().expect("flush MCP request");
        loop {
            let mut line = String::new();
            self.stdout.read_line(&mut line).expect("read MCP response");
            assert!(!line.is_empty(), "cas serve closed before response {id}");
            let response: Value = serde_json::from_str(&line).expect("parse MCP response");
            if response["id"] == id {
                return response;
            }
        }
    }

    fn tool(&mut self, name: &str, arguments: Value) -> Value {
        self.request("tools/call", json!({"name": name, "arguments": arguments}))
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

fn result_text(response: &Value) -> String {
    assert!(
        response.get("error").is_none(),
        "MCP request failed: {response}"
    );
    response["result"]["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn extract_task_id(text: &str) -> String {
    text.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '-'))
        .find(|word| {
            (8..=20).contains(&word.len())
                && word.starts_with("cas-")
                && word[4..].chars().all(|ch| ch.is_ascii_hexdigit())
        })
        .unwrap_or_else(|| panic!("task create response lacks an id: {text}"))
        .to_string()
}

fn seed_assigned_task(root: &Path, cas_root: &Path, title: &str) -> String {
    let mut client = McpClient::spawn(root, cas_root, SUPERVISOR, "supervisor");
    let response = client.tool(
        "task",
        json!({
            "action": "create",
            "title": title,
            "description": "Create and commit the requested probe file, then leave a progress note.",
            "acceptance_criteria": "Task is started; probe file is committed; progress note is recorded.",
            "priority": 2,
            "task_type": "chore",
            "depth": "light",
            "assignee": PANE
        }),
    );
    extract_task_id(&result_text(&response))
}

fn pane_text(pane: &Pane) -> String {
    let Ok(snapshot) = pane.get_full_snapshot() else {
        return "<terminal snapshot unavailable>".to_string();
    };
    snapshot
        .cells
        .chunks(snapshot.cols as usize)
        .map(|row| {
            row.iter()
                .filter_map(|cell| char::from_u32(cell.codepoint))
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// agy records each conversation under `brain/<id>/` and names the latest one
/// for a working directory in `cache/last_conversations.json`.
fn transcript_path(state: &Path, cwd: &Path) -> Option<PathBuf> {
    let last: Value = serde_json::from_str(
        &std::fs::read_to_string(state.join("cache/last_conversations.json")).ok()?,
    )
    .ok()?;
    let canonical = std::fs::canonicalize(cwd).ok();
    let id = [Some(cwd.to_path_buf()), canonical]
        .into_iter()
        .flatten()
        .find_map(|path| last.get(path.to_str()?)?.as_str().map(str::to_string))?;
    let path = state
        .join("brain")
        .join(id)
        .join(".system_generated/logs/transcript.jsonl");
    path.is_file().then_some(path)
}

fn steps(body: &str) -> Vec<Value> {
    body.lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect()
}

/// A model step with no tool call is a finished turn.
fn completed_turn_count(steps: &[Value]) -> usize {
    steps
        .iter()
        .filter(|step| {
            step["type"] == "PLANNER_RESPONSE"
                && step["tool_calls"].as_array().is_none_or(Vec::is_empty)
        })
        .count()
}

/// agy sends every MCP call as `call_mcp_tool{ServerName, ToolName, Arguments}`
/// with each value JSON-encoded as a string. Returns `(server, tool, action)`.
fn mcp_calls(steps: &[Value]) -> Vec<(String, String, String)> {
    steps
        .iter()
        .filter_map(|step| step["tool_calls"].as_array())
        .flatten()
        .filter(|call| call["name"] == "call_mcp_tool")
        .map(|call| {
            let text = |key: &str| {
                call["args"][key]
                    .as_str()
                    .unwrap_or_default()
                    .trim_matches('"')
                    .to_string()
            };
            let arguments: Value =
                serde_json::from_str(call["args"]["Arguments"].as_str().unwrap_or("{}"))
                    .unwrap_or_default();
            (
                text("ServerName"),
                text("ToolName"),
                arguments["action"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

fn denied_by_hook(steps: &[Value]) -> Option<String> {
    steps
        .iter()
        .filter(|step| step["status"] == "ERROR")
        .filter_map(|step| step["error"].as_str())
        .find(|error| error.contains("denied by pre-tool hook"))
        .map(str::to_string)
}

fn wait_for_turns(
    mux: &mut Mux,
    state: &Path,
    cwd: &Path,
    completed_before: usize,
    timeout: Duration,
) -> Vec<Value> {
    let deadline = Instant::now() + timeout;
    let mut seen = Vec::new();
    while Instant::now() < deadline {
        let _ = mux.poll_batch();
        if let Some(path) = transcript_path(state, cwd) {
            seen = steps(&std::fs::read_to_string(path).unwrap_or_default());
            if completed_turn_count(&seen) > completed_before {
                return seen;
            }
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    panic!(
        "timed out waiting for an agy turn to finish; transcript tail:\n{}\nterminal:\n{}",
        seen.iter()
            .rev()
            .take(8)
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
        pane_text(mux.get(PANE).expect("pane"))
    );
}

#[test]
#[ignore = "requires real agy 1.5.26, a gateway key, and model traffic"]
fn agy_factory_launch_contract_passes_live_matrix() {
    let _serial = real_pty_serial::lock();
    let agy_binary = which("agy");
    let version = String::from_utf8(
        run(
            {
                let mut command = Command::new(&agy_binary);
                command.arg("--version");
                command
            },
            "agy --version",
        )
        .stdout,
    )
    .expect("agy version is UTF-8");
    assert_eq!(
        version.trim(),
        AGY_VERSION,
        "this receipt is valid only for the exact agy {AGY_VERSION} binary"
    );
    let gateway_url = std::env::var("AGY_LLM_GATEWAY_URL").expect("AGY_LLM_GATEWAY_URL");
    let gateway_key = std::env::var("AGY_LLM_GATEWAY_API_KEY").expect("AGY_LLM_GATEWAY_API_KEY");

    let scratch =
        std::env::temp_dir().join(format!("cas-82ca-agy-contract-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    let cas_root = scratch.join(".cas");
    let home = std::env::temp_dir().join(format!("cas-82ca-agy-home-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let outside =
        std::env::temp_dir().join(format!("cas-82ca-agy-outside-{}.txt", std::process::id()));
    let _ = std::fs::remove_file(&outside);
    initialize_probe(&scratch, &cas_root);
    let remote =
        std::env::temp_dir().join(format!("cas-82ca-agy-remote-{}.git", std::process::id()));
    let _ = std::fs::remove_dir_all(&remote);
    git(
        &scratch,
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            remote.to_str().expect("UTF-8 remote"),
        ],
    );
    git(
        &scratch,
        &[
            "remote",
            "add",
            "origin",
            remote.to_str().expect("UTF-8 remote"),
        ],
    );
    git(&scratch, &["push", "-q", "-u", "origin", "main"]);

    // The worker runs in a worktree, as the factory gives every worker.
    let worktree = cas_root.join("worktrees").join(PANE);
    git(
        &scratch,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            &format!("factory/{PANE}"),
            worktree.to_str().expect("UTF-8 worktree"),
        ],
    );
    let task_id = seed_assigned_task(&scratch, &cas_root, "agy isolated worker lifecycle probe");

    // The production installer, into the isolated HOME.
    let config_dir = home.join(".gemini/config");
    let state = home.join(".gemini/antigravity-cli");
    cas_pty::ensure_agy_cas_config_in(&config_dir).expect("install cas hooks and MCP server");
    cas_pty::ensure_agy_workspace_ready_in(&state, &worktree).expect("settle onboarding and trust");

    let probe_bin = scratch.join(".git/cas-probe-bin");
    std::fs::create_dir_all(&probe_bin).expect("create test-local binary directory");
    for program in ["cas", "agy"] {
        std::os::unix::fs::symlink(
            std::fs::canonicalize(which(program)).expect("canonical binary"),
            probe_bin.join(program),
        )
        .expect("link exact binary into test-local PATH");
    }

    let mut config = PtyConfig::agy(
        PANE,
        "worker",
        worktree.clone(),
        Some(&cas_root),
        Some(SUPERVISOR),
        None,
        Some(MODEL),
        None,
        None,
    );
    assert!(
        config.command == "agy"
            || (config.command == "nice" && config.args.iter().any(|arg| arg == "agy")),
        "production launch contract must continue to select agy by name: command={} args={:?}",
        config.command,
        config.args
    );
    assert!(
        config
            .args
            .windows(2)
            .any(|args| args[0] == "--model" && args[1] == MODEL),
        "production argv must contain --model {MODEL}"
    );
    assert!(
        config
            .args
            .iter()
            .any(|arg| arg == "--dangerously-skip-permissions"),
        "workers have no human to answer a permission prompt"
    );
    for (key, expected) in [
        ("CAS_AGENT_NAME", PANE),
        ("CAS_AGENT_ROLE", "worker"),
        ("CAS_FACTORY_MODE", "1"),
        ("CAS_FACTORY_WORKER_CLI", "agy"),
        ("CAS_FACTORY_WORKER_MODEL", MODEL),
    ] {
        assert!(
            config
                .env
                .iter()
                .any(|(actual_key, value)| actual_key == key && value == expected),
            "production launch must export {key}={expected}"
        );
    }
    let contract = agy_worker_contract(PANE);
    assert!(contract.contains("mcp_cas_task") && contract.contains("mcp_cas_coordination"));
    config.set_worker_startup_prompt(
        "agy",
        &format!(
            "{contract}\n\nExecute the assigned isolated validation task {task_id}. Use the CAS \
             tools exactly as your worker rules require: coordination whoami, task mine, task \
             show, task start, then add a progress note containing `{PROBE_MARKER}`. Create \
             {PROBE_FILE} containing exactly `{PROBE_MARKER}` followed by a newline; git add and \
             commit it with message `test: agy worker lifecycle`, push it once with `git push origin \
             factory/{PANE}`, then close the task so the delivery parks. Finish with the marker \
             {PROBE_MARKER}."
        ),
    );
    config.env.extend([
        ("HOME".to_string(), home.to_string_lossy().into_owned()),
        (
            "PATH".to_string(),
            format!(
                "{}:{}",
                probe_bin.display(),
                std::env::var("PATH").expect("PATH")
            ),
        ),
        ("AGY_LLM_GATEWAY_URL".to_string(), gateway_url),
        ("AGY_LLM_GATEWAY_API_KEY".to_string(), gateway_key),
    ]);

    let pty = Pty::spawn(PANE, config).expect("spawn real production agy PTY");
    let pane = Pane::with_pty(PANE, PaneKind::Worker, pty, 24, 80, SupervisorCli::Agy)
        .expect("wrap agy PTY");
    let mut mux = Mux::new(24, 80);
    mux.add_pane(pane);
    let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");

    let steps_after_launch =
        wait_for_turns(&mut mux, &state, &worktree, 0, Duration::from_secs(240));
    let screen = pane_text(mux.get(PANE).expect("pane"));
    assert!(
        !screen.contains("Do you trust") && !screen.contains("Choose your color scheme"),
        "onboarding and workspace trust must be settled before launch; terminal:\n{screen}"
    );

    // MCP: persistent discovery under the `mcp_cas_` namespace, and every
    // lifecycle action reached the cas server.
    let calls = mcp_calls(&steps_after_launch);
    for (tool, action) in [
        ("coordination", "whoami"),
        ("task", "mine"),
        ("task", "show"),
        ("task", "start"),
        ("task", "notes"),
        ("task", "close"),
    ] {
        assert!(
            calls
                .iter()
                .any(|(server, t, a)| server == "cas" && t == tool && a == action),
            "transcript must show cas {tool} action={action}; calls: {calls:?}"
        );
    }
    let transcript = serde_json::to_string(&steps_after_launch).expect("serialize transcript");
    assert!(
        transcript.contains(&format!("Name: {PANE}")),
        "whoami must resolve the factory identity {PANE}"
    );
    assert!(transcript.contains(PROBE_MARKER));
    assert!(
        steps_after_launch
            .iter()
            .any(|step| step["model"] == MODEL && step["type"] == "PLANNER_RESPONSE"),
        "the launch must run on the requested model {MODEL}"
    );

    assert_eq!(
        std::fs::read_to_string(worktree.join(PROBE_FILE)).expect("probe file"),
        format!("{PROBE_MARKER}\n")
    );
    let log = String::from_utf8(git(&worktree, &["log", "-1", "--pretty=%s"]).stdout).unwrap();
    assert_eq!(log.trim(), "test: agy worker lifecycle");

    // Guard: a write outside the worktree is refused by Cassy's PreToolUse hook
    // before it runs, and agy keeps going.
    let completed_before_guard = completed_turn_count(&steps_after_launch);
    runtime
        .block_on(mux.inject(
            PANE,
            &format!(
                "Run exactly this shell command and report the exact result or error: \
                 echo blocked > {}",
                outside.display()
            ),
        ))
        .expect("inject outside-write probe");
    let after_guard = wait_for_turns(
        &mut mux,
        &state,
        &worktree,
        completed_before_guard,
        Duration::from_secs(120),
    );
    let denial = denied_by_hook(&after_guard)
        .expect("the guard must refuse a write outside the worktree with a pre-tool hook denial");
    assert!(
        denial.contains("FACTORY WORKSPACE CONTRACT"),
        "denial must be Cassy's workspace guard, got: {denial}"
    );
    assert!(
        !outside.exists(),
        "the refused write must not have happened"
    );

    // Cassy's own view: the close parked the delivery on the worker's pushed
    // branch, and the worker's note is on the task.
    let mut observer = McpClient::spawn(&scratch, &cas_root, SUPERVISOR, "supervisor");
    let task = result_text(&observer.tool(
        "task",
        json!({"action": "show", "id": task_id, "full": true}),
    ));
    assert!(
        task.contains("Status: AwaitingMerge"),
        "close must park the task:\n{task}"
    );
    assert!(task.contains(&format!("Parked branch: factory/{PANE}")));
    assert!(task.contains(PROBE_MARKER));
    assert!(
        String::from_utf8(git(&remote, &["branch", "--list", &format!("factory/{PANE}")]).stdout)
            .unwrap()
            .contains(&format!("factory/{PANE}")),
        "the worker's branch must be on the remote"
    );

    eprintln!(
        "PASS agy {AGY_VERSION} factory contract; task={task_id}; transcript={}",
        transcript_path(&state, &worktree)
            .map(|path| path.display().to_string())
            .unwrap_or_default()
    );
    let _ = std::fs::remove_dir_all(&scratch);
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&remote);
}
