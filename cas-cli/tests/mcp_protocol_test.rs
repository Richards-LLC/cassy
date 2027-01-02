//! MCP Protocol Integration Tests
//!
//! Tests the actual MCP server protocol by spawning the server and
//! communicating via JSON-RPC over stdio.
//!
//! These tests verify that:
//! 1. The server responds correctly to MCP protocol messages
//! 2. Tool calls work end-to-end through the protocol
//! 3. Error handling follows MCP spec

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

#[path = "support/mod.rs"]
mod support;
use support::{CasSandbox, assert_command_is_sandboxed};


#[derive(Debug, Serialize)]
struct JsonRpcRequest {
    jsonrpc: &'static str,
    id: u64,
    method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    params: Option<Value>,
}

impl JsonRpcRequest {
    fn new(id: u64, method: &str, params: Option<Value>) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            method: method.to_string(),
            params,
        }
    }
}

#[derive(Debug, Deserialize)]
struct JsonRpcResponse {
    jsonrpc: String,
    id: Option<u64>,
    #[serde(default)]
    result: Option<Value>,
    #[serde(default)]
    error: Option<JsonRpcError>,
}

#[derive(Debug, Deserialize)]
struct JsonRpcError {
    code: i64,
    message: String,
    #[serde(default)]
    data: Option<Value>,
}


/// Upper bound on how long the harness will wait for a single JSON-RPC
/// response before failing the test.
///
/// WHY THIS EXISTS (cas-7bb94): this harness previously did an unbounded
/// blocking `read_line` on the server's stdout. If a response never arrived
/// the test thread wedged forever and was eventually killed by nextest's
/// 600s slow-timeout — which reddens CI, costs ~10 minutes of runner time,
/// and gets misattributed to whatever unrelated commit happened to be in
/// flight. A bounded read turns that into a fast, legible failure.
///
/// The value is chosen to sit *above* every server-side bound so a genuine
/// server fault still surfaces as the server's own diagnostic rather than
/// being masked by the harness:
///   * `server_handler::call_tool` self-times-out at 55s and replies with a
///     structured "timed out after 55s" error.
///   * `runtime::EAGER_INIT_BUDGET` checks the startup sequence at 45s.
/// 90s clears both with slack for loaded CI, and is ~6.6x under the 600s
/// nextest kill, so a wedge can never again consume the slow-timeout.
const RESPONSE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(90);

/// How much of the child's stderr and of the server log a timeout diagnostic
/// carries (cas-5eb9). Bounded so a chatty server can neither bloat memory
/// nor bury the CI log; enough for the last few dozen lines.
const DIAGNOSTIC_TAIL_BYTES: usize = 4096;

/// The tracing-log directory of the `cas serve` this command will start: the
/// default `logs/` under the `CAS_ROOT` it is pinned to (`CasSandbox` always
/// pins one).
fn server_log_dir(cmd: &Command) -> Option<std::path::PathBuf> {
    cmd.get_envs()
        .find_map(|(key, value)| (key == "CAS_ROOT").then_some(value).flatten())
        .map(|root| std::path::Path::new(root).join("logs"))
}

/// A byte buffer that keeps only its last `cap` bytes.
#[derive(Debug)]
struct BoundedTail {
    bytes: std::collections::VecDeque<u8>,
    cap: usize,
}

impl BoundedTail {
    fn new(cap: usize) -> Self {
        Self {
            bytes: std::collections::VecDeque::with_capacity(cap),
            cap,
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        let chunk = &chunk[chunk.len().saturating_sub(self.cap)..];
        let overflow = (self.bytes.len() + chunk.len()).saturating_sub(self.cap);
        self.bytes.drain(..overflow);
        self.bytes.extend(chunk);
    }

    fn render(&self) -> String {
        String::from_utf8_lossy(&self.bytes.iter().copied().collect::<Vec<u8>>()).into_owned()
    }
}

/// The last `cap` bytes of the newest `cas-*.log` in `log_dir`, the daily
/// tracing log `cas serve` writes under its store (`logging::init`).
fn newest_log_tail(log_dir: &std::path::Path, cap: usize) -> Option<(std::path::PathBuf, String)> {
    use std::io::{Read, Seek, SeekFrom};
    let newest = std::fs::read_dir(log_dir)
        .ok()?
        .filter_map(Result::ok)
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("cas-") && name.ends_with(".log") && !name.starts_with("cas-serve-")
        })
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .max_by_key(|(modified, _)| *modified)?
        .1;
    let mut file = std::fs::File::open(&newest).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(cap as u64))).ok()?;
    let mut bytes = Vec::with_capacity(cap);
    file.take(cap as u64).read_to_end(&mut bytes).ok()?;
    Some((newest, String::from_utf8_lossy(&bytes).into_owned()))
}

/// Why a request failed to produce a usable response. Returned by
/// [`McpTestClient::try_send_request`] so tests can assert on the failure
/// shape instead of relying on a panic message.
#[derive(Debug)]
enum TransportError {
    /// No response within the client's response timeout — the server is
    /// alive (or at least its stdout is still open) but silent.
    Timeout {
        method: String,
        id: u64,
        waited: std::time::Duration,
        child_status: Option<std::process::ExitStatus>,
        /// Last [`DIAGNOSTIC_TAIL_BYTES`] of the child's stderr (cas-5eb9).
        stderr_tail: String,
        /// Last [`DIAGNOSTIC_TAIL_BYTES`] of the server's own tracing log,
        /// where `MCP call_tool START ... id=<id>` is written: its presence
        /// shows the request was read (cas-5eb9).
        server_log_tail: Option<(std::path::PathBuf, String)>,
    },
    /// The server closed stdout (or exited) without answering.
    Closed { method: String, id: u64 },
}

impl std::fmt::Display for TransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TransportError::Timeout {
                method,
                id,
                waited,
                child_status,
                stderr_tail,
                server_log_tail,
            } => {
                write!(
                    f,
                    "no JSON-RPC response to method '{method}' (id {id}) within {}s; \
                     cas serve child status: {}. The request path produced no response; \
                     this alone cannot distinguish a request that was never read, a \
                     handler that never completed, or a response that was never flushed. \
                     A server-log line `MCP call_tool START ... id={id}` below means the \
                     request was read.",
                    waited.as_secs(),
                    match child_status {
                        Some(status) => format!("exited {status}"),
                        None => "still running".to_string(),
                    }
                )?;
                write!(
                    f,
                    "\n--- cas serve stderr (last {DIAGNOSTIC_TAIL_BYTES} bytes) ---\n{}",
                    if stderr_tail.is_empty() { "<empty>" } else { stderr_tail }
                )?;
                match server_log_tail {
                    Some((path, tail)) => write!(
                        f,
                        "\n--- cas serve log {} (last {DIAGNOSTIC_TAIL_BYTES} bytes) ---\n{}",
                        path.display(),
                        if tail.is_empty() { "<empty>" } else { tail }
                    ),
                    None => write!(f, "\n--- cas serve log: none found ---"),
                }
            }
            TransportError::Closed { method, id } => write!(
                f,
                "cas serve closed stdout without responding to method '{method}' (id {id})"
            ),
        }
    }
}

/// Helper to communicate with MCP server
struct McpTestClient {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    /// Lines drained from the child's stdout by a dedicated reader thread.
    /// Using a channel (rather than reading the pipe inline) is what makes
    /// the response wait bounded: `recv_timeout` can give up, a blocking
    /// `read_line` cannot.
    stdout_lines: std::sync::mpsc::Receiver<String>,
    /// Accumulated stderr, present only when stderr is piped. Drained by a
    /// dedicated thread so the child can never wedge on a full stderr pipe
    /// mid-test (the same unbounded-blocking class as the stdout read).
    stderr_buf: Option<std::sync::Arc<std::sync::Mutex<String>>>,
    /// The last [`DIAGNOSTIC_TAIL_BYTES`] of stderr, kept for every child so
    /// a timeout can say what the server last printed (cas-5eb9).
    stderr_tail: std::sync::Arc<std::sync::Mutex<BoundedTail>>,
    /// The server's tracing-log directory, when known.
    server_log_dir: Option<std::path::PathBuf>,
    next_id: u64,
    response_timeout: std::time::Duration,
}

impl McpTestClient {
    /// Spawn MCP server (7 meta-tools)
    fn spawn(sandbox: &CasSandbox) -> Self {
        Self::spawn_command(sandbox.command())
    }

    fn spawn_command(mut cmd: Command) -> Self {
        cmd.arg("serve");
        let server_log_dir = server_log_dir(&cmd);
        let child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("Failed to spawn cas serve");

        Self::from_child(child, false, server_log_dir)
    }

    fn spawn_capturing_stderr(sandbox: &CasSandbox) -> Self {
        let mut cmd = sandbox.command();
        cmd.arg("serve");
        let server_log_dir = server_log_dir(&cmd);
        let child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("Failed to spawn cas serve");

        Self::from_child(child, true, server_log_dir)
    }

    fn spawn_command_capturing_stderr(mut cmd: Command) -> Self {
        cmd.arg("serve");
        let server_log_dir = server_log_dir(&cmd);
        let child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("Failed to spawn cas serve");

        Self::from_child(child, true, server_log_dir)
    }

    /// Wire a spawned child up to the draining reader threads. A piped
    /// stderr is always drained into the bounded tail; `capture_stderr`
    /// additionally keeps all of it for [`Self::stop_and_read_stderr`].
    fn from_child(
        mut child: std::process::Child,
        capture_stderr: bool,
        server_log_dir: Option<std::path::PathBuf>,
    ) -> Self {
        let stdin = child.stdin.take().expect("Failed to get stdin");
        let stdout = child.stdout.take().expect("Failed to get stdout");

        let (tx, stdout_lines) = std::sync::mpsc::channel::<String>();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    // EOF: dropping `tx` disconnects the channel, which the
                    // request path reports as `TransportError::Closed`.
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if tx.send(line).is_err() {
                            break; // client dropped
                        }
                    }
                }
            }
        });

        let stderr_tail = std::sync::Arc::new(std::sync::Mutex::new(BoundedTail::new(
            DIAGNOSTIC_TAIL_BYTES,
        )));
        let stderr_buf = capture_stderr
            .then(|| std::sync::Arc::new(std::sync::Mutex::new(String::new())));
        if let Some(mut pipe) = child.stderr.take() {
            let tail = std::sync::Arc::clone(&stderr_tail);
            let full = stderr_buf.clone();
            std::thread::spawn(move || {
                use std::io::Read;
                // Fixed-size reads: a newline-free flood cannot grow a line
                // buffer without bound the way `read_line` would.
                let mut chunk = [0u8; 4096];
                loop {
                    match pipe.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            tail.lock().expect("stderr tail poisoned").push(&chunk[..n]);
                            if let Some(full) = &full {
                                full.lock()
                                    .expect("stderr buffer poisoned")
                                    .push_str(&String::from_utf8_lossy(&chunk[..n]));
                            }
                        }
                    }
                }
            });
        }

        Self {
            child,
            stdin,
            stdout_lines,
            stderr_buf,
            stderr_tail,
            server_log_dir,
            next_id: 1,
            response_timeout: RESPONSE_TIMEOUT,
        }
    }

    fn stop_and_read_stderr(&mut self) -> String {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let buf = self
            .stderr_buf
            .as_ref()
            .expect("client was not spawned with stderr captured");
        // The child is dead, so the drain thread is at (or racing toward)
        // EOF. Poll briefly for it to finish flushing rather than joining,
        // so a stuck reader can never wedge the test either.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut last = String::new();
        while std::time::Instant::now() < deadline {
            let snapshot = buf.lock().expect("stderr buffer poisoned").clone();
            if !snapshot.is_empty() && snapshot == last {
                break;
            }
            last = snapshot;
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        last
    }

    /// Send a request and wait, with a bound, for its response.
    ///
    /// Returns `Err` instead of blocking forever when the server never
    /// answers. `send_request` is the panicking convenience wrapper used by
    /// the protocol tests; this variant exists so the regression test can
    /// assert the bound actually fires.
    fn try_send_request(
        &mut self,
        method: &str,
        params: Option<Value>,
    ) -> Result<JsonRpcResponse, TransportError> {
        let id = self.next_id;
        self.next_id += 1;

        let request = JsonRpcRequest::new(id, method, params);
        let request_json = serde_json::to_string(&request).expect("Failed to serialize request");

        // Send request
        writeln!(self.stdin, "{request_json}").expect("Failed to write request");
        self.stdin.flush().expect("Failed to flush");

        // Read response (skip notifications with no id). The deadline covers
        // the whole exchange, so a server that streams endless notifications
        // without ever answering cannot extend the wait indefinitely either.
        let started = std::time::Instant::now();
        let deadline = started + self.response_timeout;
        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let response_line = match self.stdout_lines.recv_timeout(remaining) {
                Ok(line) => line,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    return Err(TransportError::Timeout {
                        method: method.to_string(),
                        id,
                        waited: started.elapsed(),
                        child_status: self.child.try_wait().ok().flatten(),
                        stderr_tail: self.stderr_tail.lock().expect("stderr tail poisoned").render(),
                        server_log_tail: self
                            .server_log_dir
                            .as_deref()
                            .and_then(|dir| newest_log_tail(dir, DIAGNOSTIC_TAIL_BYTES)),
                    });
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(TransportError::Closed {
                        method: method.to_string(),
                        id,
                    });
                }
            };

            let response: JsonRpcResponse =
                serde_json::from_str(&response_line).expect("Failed to parse response");
            assert_eq!(response.jsonrpc, "2.0", "Invalid JSON-RPC version");

            match response.id {
                Some(resp_id) => {
                    assert_eq!(resp_id, id, "Response ID should match request");
                    return Ok(response);
                }
                None => {
                    // Notification or event; continue reading.
                    continue;
                }
            }
        }
    }

    fn send_request(&mut self, method: &str, params: Option<Value>) -> JsonRpcResponse {
        match self.try_send_request(method, params) {
            Ok(response) => response,
            Err(err) => panic!("MCP transport failure: {err}\nServer stderr: {}",
                self.stderr_tail.lock().expect("stderr tail poisoned").render()),
        }
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> JsonRpcResponse {
        self.send_request(
            "tools/call",
            Some(json!({
                "name": name,
                "arguments": arguments
            })),
        )
    }

    fn initialize(&mut self) -> JsonRpcResponse {
        let response = self.send_request(
            "initialize",
            Some(json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {
                    "name": "cas-test-client",
                    "version": "1.0.0"
                }
            })),
        );

        // Send the required 'initialized' notification after successful initialize
        if response.error.is_none() {
            self.send_notification("notifications/initialized", None);
        }

        response
    }

    /// Send a notification (no response expected)
    fn send_notification(&mut self, method: &str, params: Option<Value>) {
        let notification = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params.unwrap_or(json!({}))
        });
        let notification_json = serde_json::to_string(&notification).expect("Failed to serialize");
        writeln!(self.stdin, "{notification_json}").expect("Failed to write notification");
        self.stdin.flush().expect("Failed to flush");
    }

    fn list_tools(&mut self) -> JsonRpcResponse {
        self.send_request("tools/list", None)
    }

    /// Attach to a stand-in "server" that consumes stdin and never writes a
    /// byte to stdout — the exact shape of the non-response that used to
    /// wedge this harness for 600s. Used only by the regression test below.
    #[cfg(unix)]
    fn spawn_silent_stub(response_timeout: std::time::Duration) -> Self {
        Self::spawn_hung_stub("cat >/dev/null", None, response_timeout)
    }

    /// A stand-in server that runs `script` under `sh` — which may write to
    /// stderr or a log under `server_log_dir` — and never answers on stdout.
    /// The script must keep stdout open (e.g. `exec 3>&1` before redirecting
    /// a final command), or the client sees `Closed` rather than a timeout.
    #[cfg(unix)]
    fn spawn_hung_stub(
        script: &str,
        server_log_dir: Option<std::path::PathBuf>,
        response_timeout: std::time::Duration,
    ) -> Self {
        let child = Command::new("sh")
            .arg("-c")
            .arg(script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn hung stub");
        let mut client = Self::from_child(child, false, server_log_dir);
        client.response_timeout = response_timeout;
        client
    }
}

impl Drop for McpTestClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}


#[test]
fn test_mcp_initialize() {
    let sandbox = CasSandbox::new();

    let mut client = McpTestClient::spawn(&sandbox);
    // A client offering a newer revision is answered with the one Cassy serves.
    let response = client.send_request(
        "initialize",
        Some(json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "cas-test-client", "version": "1.0.0"}
        })),
    );

    assert!(response.error.is_none(), "Initialize should succeed");
    assert!(response.result.is_some(), "Should have result");

    let result = response.result.unwrap();
    assert_eq!(result["protocolVersion"], "2025-03-26");
    assert!(result.get("serverInfo").is_some());
    assert!(result.get("capabilities").is_some());

    let server_info = result.get("serverInfo").unwrap();
    assert_eq!(server_info.get("name").unwrap().as_str().unwrap(), "cas");
}

#[test]
fn test_mcp_list_tools() {
    let sandbox = CasSandbox::new();

    let mut client = McpTestClient::spawn(&sandbox);
    client.initialize();

    let response = client.list_tools();

    assert!(response.error.is_none(), "List tools should succeed");
    assert!(response.result.is_some());

    let result = response.result.unwrap();
    let tools = result.get("tools").and_then(|t| t.as_array());
    assert!(tools.is_some(), "Should have tools array");

    let tools = tools.unwrap();
    assert!(!tools.is_empty(), "Should have at least one tool");

    let tool_names: Vec<&str> = tools
        .iter()
        .filter_map(|t| t.get("name").and_then(|n| n.as_str()))
        .collect();

    // We should have the 8 meta-tools
    assert!(
        tool_names.contains(&"memory") && tool_names.contains(&"task"),
        "Should have meta-tools (memory, task): {tool_names:?}"
    );
}

#[test]
fn test_mcp_tool_call_remember() {
    let sandbox = CasSandbox::new();

    let mut client = McpTestClient::spawn(&sandbox);
    client.initialize();

    // Call the memory tool with remember action (meta-tool API)
    let response = client.call_tool(
        "memory",
        json!({
            "action": "remember",
            "content": "Test memory from MCP protocol test",
            "entry_type": "learning",
            "tags": "test,mcp"
        }),
    );

    assert!(
        response.error.is_none(),
        "Tool call should succeed: {:?}",
        response.error
    );
    assert!(response.result.is_some());

    let result = response.result.unwrap();
    // MCP tool results have a "content" array
    let content = result.get("content").and_then(|c| c.as_array());
    assert!(content.is_some(), "Should have content array");

    let content = content.unwrap();
    assert!(!content.is_empty(), "Content should not be empty");

    // First content item should have text
    let text = content[0].get("text").and_then(|t| t.as_str());
    assert!(text.is_some(), "Should have text in content");
}

#[test]
fn test_mcp_tool_call_task_create() {
    let sandbox = CasSandbox::new();

    let mut client = McpTestClient::spawn(&sandbox);
    client.initialize();

    let response = client.call_tool(
        "task",
        json!({
            "action": "create",
            "risk": "none",
            "title": "MCP Protocol Test Task",
            "priority": 2,
            "task_type": "task"
        }),
    );

    assert!(
        response.error.is_none(),
        "Task create should succeed: {:?}",
        response.error
    );

    let list_response = client.call_tool(
        "task",
        json!({
            "action": "list"
        }),
    );

    assert!(list_response.error.is_none());
    let result = list_response.result.unwrap();

    // Content should mention the task we created
    let empty_vec = vec![];
    let content = result
        .get("content")
        .and_then(|c| c.as_array())
        .unwrap_or(&empty_vec);

    let content_text: String = content
        .iter()
        .filter_map(|c| c.get("text").and_then(|t| t.as_str()))
        .collect();

    assert!(
        content_text.contains("MCP Protocol Test Task") || content_text.contains("cas-"),
        "Task list should include our task"
    );
}

#[test]
fn malformed_verification_issues_never_cross_protocol_logs_or_sqlite() {
    let sandbox = CasSandbox::new();
    let raw_capability = "vcap-11111111111111111111111111111111.22222222222222222222222222222222";
    let raw_path = "/home/verifier/private-proof.json";
    let raw_pat = "ghp_verifier-authored-secret";
    let malformed_issues =
        format!(r#"[{{"file":"{raw_path}","severity":"{raw_capability}","problem":"{raw_pat}""#);
    let mut client = McpTestClient::spawn_capturing_stderr(&sandbox);
    client.initialize();

    let response = client.call_tool(
        "verification",
        json!({
            "action": "add",
            "task_id": "cas-missing",
            "status": "approved",
            "summary": "safe summary",
            "issues": malformed_issues.clone(),
        }),
    );
    let response_text = format!("{response:?}");
    assert!(
        response_text.contains("Invalid verification issues")
            && response_text.contains("input omitted"),
        "public MCP rejection must be static and actionable: {response_text}"
    );
    let stderr = client.stop_and_read_stderr();

    for (surface, payload) in [
        ("response", response_text.as_str()),
        ("stderr", stderr.as_str()),
    ] {
        for unsafe_value in [raw_capability, raw_path, raw_pat, malformed_issues.as_str()] {
            assert!(
                !payload.contains(unsafe_value),
                "{surface} leaked malformed verifier input: {unsafe_value:?}"
            );
        }
    }

    for suffix in ["", "-wal", "-shm"] {
        let path = sandbox.cas_root().join(format!("cas.db{suffix}"));
        if let Ok(bytes) = std::fs::read(path) {
            for unsafe_value in [raw_capability, raw_path, raw_pat] {
                assert!(
                    !bytes
                        .windows(unsafe_value.len())
                        .any(|window| window == unsafe_value.as_bytes()),
                    "SQLite {suffix} leaked rejected verifier input: {unsafe_value:?}"
                );
            }
        }
    }
}

#[test]
fn test_mcp_task_create_cannot_escape_cas_sandbox() {
    let live_store_sentinel = CasSandbox::new();
    let sandbox = CasSandbox::new();
    let live_count_before = live_store_sentinel.task_count();

    // Model a test process launched by a factory worker: both store resolvers
    // initially point at a live project, along with an arbitrary future CAS_*
    // variable that a fixed scrub list would miss.
    let mut cmd = Command::new(support::cas_binary());
    cmd.env("CAS_ROOT", live_store_sentinel.cas_root())
        .env("CAS_DIR", live_store_sentinel.cas_root())
        .env("CLAUDE_PROJECT_DIR", live_store_sentinel.path())
        .env("CAS_FUTURE_TEST_LEAK_VECTOR", "must-be-removed");
    sandbox.configure_command(&mut cmd);
    assert_command_is_sandboxed(&cmd, &sandbox);
    assert!(
        cmd.get_envs()
            .all(|(key, value)| key != "CAS_FUTURE_TEST_LEAK_VECTOR" || value.is_none()),
        "sandbox must remove arbitrary inherited CAS_* variables"
    );

    let mut client = McpTestClient::spawn_command(cmd);
    client.initialize();
    let response = client.call_tool(
        "task",
        json!({
            "action": "create",
            "risk": "none",
            "title": "Hermetic sandbox escape sentinel"
        }),
    );
    assert!(
        response.error.is_none(),
        "sandbox task create should succeed: {:?}",
        response.error
    );
    drop(client);

    assert_eq!(
        live_store_sentinel.task_count(),
        live_count_before,
        "task creation escaped into the live-store sentinel"
    );
    assert_eq!(
        sandbox.task_count(),
        1,
        "task must be written into the sandbox store"
    );
}

#[test]
#[cfg(unix)]
fn worker_mcp_reconnect_keeps_the_same_active_lease_cas_3c8a1() {
    use cas::mcp::socket::{DaemonEvent, DaemonResponse, send_event};
    use cas_store::{AgentStore, SqliteAgentStore};

    let sandbox = CasSandbox::new();
    let root = sandbox.cas_root();
    let session = "claude-worker-reconnect-session";
    let worker = "reconnect-worker";
    let mut supervisor = McpTestClient::spawn(&sandbox);
    assert!(supervisor.initialize().error.is_none());
    let harness_pid = std::process::id();
    let hook = send_event(root, &DaemonEvent::SessionStart {
        session_id: session.into(),
        agent_name: Some(worker.into()),
        agent_role: Some("worker".into()),
        cc_pid: harness_pid,
        clone_path: None,
    });
    assert!(matches!(hook, Ok(DaemonResponse::Ok)), "{hook:?}");

    let connect = || {
        let mut command = sandbox.command();
        command
            .env("CAS_AGENT_NAME", worker)
            .env("CAS_AGENT_ROLE", "worker")
            .env("CAS_FACTORY_MODE", "1")
            .env("CAS_FACTORY_SESSION", "mcp-reconnect-factory")
            .env("CAS_SESSION_ID", session);
        let mut client = McpTestClient::spawn_command(command);
        assert!(client.initialize().error.is_none());
        assert!(client.list_tools().error.is_none());
        client
    };
    let mut first = connect();
    let whoami = |client: &mut McpTestClient| {
        let response = client.call_tool("coordination", json!({"action":"whoami"}));
        assert!(
            response.error.is_none()
                && response.result.as_ref().is_some_and(|result| result["isError"] != true),
            "{response:?}"
        );
    };
    whoami(&mut first);

    let agents = SqliteAgentStore::open(root).unwrap();
    assert_eq!(agents.get(session).unwrap().name, worker);
    let mut task = cas_types::Task::new("cas-reconnect".into(), "Park after reconnect".into());
    task.assignee = Some(session.into());
    task.status = cas_types::TaskStatus::InProgress;
    let tasks = cas::store::open_task_store_local(root).unwrap();
    tasks.add(&task).unwrap();
    let claim = agents.try_claim(&task.id, session, 1800, None).unwrap();
    let epoch = claim.lease().unwrap().epoch;

    let mapping = send_event(root, &DaemonEvent::GetSession { cc_pid: harness_pid });
    assert!(matches!(mapping, Ok(DaemonResponse::Session { session_id }) if session_id == session));
    first.stdin.write_all(b"{invalid}\n").unwrap();
    let deadline = std::time::Instant::now() + RESPONSE_TIMEOUT;
    loop {
        if let Some(status) = first.child.try_wait().unwrap() {
            assert!(!status.success());
            break;
        }
        assert!(std::time::Instant::now() < deadline, "MCP transport did not exit");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let lease = agents.get_lease(&task.id).unwrap().unwrap();
    assert_eq!(lease.status, cas_types::LeaseStatus::Active);
    assert_eq!(lease.agent_id, session);
    assert_eq!(lease.epoch, epoch);

    let mut reconnected = connect();
    whoami(&mut reconnected);
    let mine = reconnected.call_tool("task", json!({"action":"mine"}));
    assert!(
        mine.error.is_none()
            && mine.result.as_ref().is_some_and(|result| result["isError"] != true),
        "{mine:?}"
    );
    assert_eq!(agents.list(None).unwrap().iter().filter(|agent| agent.name == worker).count(), 1);
    assert_eq!(tasks.get(&task.id).unwrap().status, cas_types::TaskStatus::InProgress);
    let lease = agents.get_lease(&task.id).unwrap().unwrap();
    assert_eq!(lease.status, cas_types::LeaseStatus::Active);
    assert_eq!(lease.agent_id, session);
    assert_eq!(lease.epoch, epoch);
}

#[test]
#[cfg(unix)]
fn long_sandbox_serve_discovers_hook_session_for_reminders_and_handoff() {
    use cas::mcp::socket::{DaemonEvent, DaemonResponse, send_event};

    let sandbox = CasSandbox::new();
    let parent = sandbox.path().join(format!(
        "artifacts/cassy-{}/cas-d9bd/qa/native-session-scratch",
        "a".repeat(64)
    ));
    let project = parent.join("project");
    let root = project.join(".cas");
    let home = parent.join("home");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    assert!(root.as_os_str().len() > 108);
    let command = || {
        let mut cmd = sandbox.command();
        cmd.current_dir(&project)
            .env("HOME", &home)
            .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("CAS_ROOT", &root)
            .env("CAS_DIR", &root)
            .env("CLAUDE_PROJECT_DIR", &project);
        cmd
    };
    let initialized = command().args(["init", "--yes"]).output().unwrap();
    assert!(initialized.status.success(), "{:?}", initialized);

    let mut serve = command();
    let log_dir = server_log_dir(&serve);
    let child = serve.arg("serve").arg("--sandbox").arg(&parent)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .spawn().unwrap();
    let mut client = McpTestClient::from_child(child, false, log_dir);
    assert!(client.initialize().error.is_none());

    // Normal SessionStart delivery supplies the harness identity; the MCP
    // caller must discover it without a manual coordination registration.
    let hook = send_event(&root, &DaemonEvent::SessionStart {
        session_id: "long-sandbox-native-session".into(),
        agent_name: Some("long-sandbox-native".into()),
        agent_role: None,
        cc_pid: std::process::id(),
        clone_path: None,
    });
    assert!(matches!(hook, Ok(DaemonResponse::Ok)), "{hook:?}");
    for (tool, arguments) in [
        ("coordination", json!({"action":"whoami"})),
        ("coordination", json!({"action":"remind_list"})),
        ("memory", json!({"action":"remember", "entry_type":"handoff", "title":"Long sandbox handoff", "content":"Resume the isolated sandbox work."})),
    ] {
        let response = client.call_tool(tool, arguments);
        assert!(response.error.is_none(), "{response:?}");
        assert_ne!(response.result.as_ref().and_then(|r| r.get("isError")).and_then(Value::as_bool), Some(true), "{response:?}");
    }
    drop(client);
    let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    let handoffs: i64 = conn.query_row(
        "SELECT COUNT(*) FROM entries WHERE type = 'context' AND EXISTS (SELECT 1 FROM json_each(entries.tags) WHERE value = 'handoff')",
        [], |row| row.get(0),
    ).unwrap();
    assert_eq!(handoffs, 1);
}

#[test]
fn test_sandbox_init_and_serve_never_touch_inherited_host_known_repos() {
    let run_maintenance = |client: &mut McpTestClient| {
        let response = client.call_tool("system", json!({"action": "maintenance_run"}));
        assert!(
            response.error.is_none()
                && response.result.as_ref().is_some_and(|result| result["isError"] != true),
            "{response:?}"
        );
    };
    let protected_home = std::env::var_os("CAS_TEST_PROTECTED_HOME")
        .or_else(|| std::env::var_os("HOME")).unwrap();
    let inherited = tempfile::tempdir().expect("create inherited host sentinel");
    let host_home = inherited.path().join("home");
    let empty_home = inherited.path().join("empty-home");
    let host_xdg = inherited.path().join("xdg-config");
    let host_cas = host_home.join(".cas");
    std::fs::create_dir_all(&host_cas).unwrap();
    std::fs::create_dir(&empty_home).unwrap();
    std::fs::create_dir_all(&host_xdg).unwrap();
    let host_config_sentinel = host_xdg.join("sentinel.toml");
    std::fs::write(&host_config_sentinel, b"host-config-must-not-change").unwrap();
    let host_db = host_cas.join("cas.db");
    {
        let conn = rusqlite::Connection::open(&host_db).unwrap();
        conn.execute_batch(
            "CREATE TABLE known_repos (
                path TEXT PRIMARY KEY,
                first_seen_at TEXT NOT NULL,
                last_touched_at TEXT NOT NULL,
                touch_count INTEGER NOT NULL DEFAULT 1
             );
             INSERT INTO known_repos
                (path, first_seen_at, last_touched_at, touch_count)
             VALUES
                ('/sentinel/host/repo', 'HOST-BEFORE', 'HOST-BEFORE', 41);",
        )
        .unwrap();
    }
    let host_db_before = std::fs::read(&host_db).unwrap();
    let host_config_before = std::fs::read(&host_config_sentinel).unwrap();

    // The initializer starts with explicit inherited host paths. CasSandbox
    // must replace them before launching the normal, non-cfg(test) `cas init`.
    let sandbox = CasSandbox::new_with_host_environment(&host_home, &host_xdg);
    assert_eq!(
        std::fs::read(&host_db).unwrap(),
        host_db_before,
        "sandbox init mutated the inherited host known-repo database"
    );
    assert_eq!(
        std::fs::read(&host_config_sentinel).unwrap(),
        host_config_before,
        "sandbox init mutated inherited XDG config state"
    );

    let sandbox_host_db = sandbox.home_dir().join(".cas/cas.db");
    assert!(
        sandbox_host_db.is_file(),
        "sandbox init must create its host registry under sandbox HOME"
    );
    let (registered_path, touches_after_init): (String, i64) = {
        let conn = rusqlite::Connection::open(&sandbox_host_db).unwrap();
        conn.query_row("SELECT path, touch_count FROM known_repos", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .unwrap()
    };
    assert_eq!(
        std::path::PathBuf::from(registered_path)
            .canonicalize()
            .unwrap(),
        sandbox.path().canonicalize().unwrap(),
        "sandbox init must register only the sandbox project"
    );
    assert_eq!(touches_after_init, 1);

    // Prove the same overwrite is applied to the serve path, even when a
    // caller seeds hostile HOME/XDG values on the command itself.
    let mut serve = Command::new(support::cas_binary());
    serve
        .env("HOME", &host_home)
        .env("XDG_CONFIG_HOME", &host_xdg);
    sandbox.configure_command(&mut serve);
    assert_command_is_sandboxed(&serve, &sandbox);
    let mut client = McpTestClient::spawn_command(serve);
    let initialized = client.initialize();
    assert!(
        initialized.error.is_none(),
        "sandbox serve initialization failed: {:?}",
        initialized.error
    );
    run_maintenance(&mut client);
    let sandbox_host_cas = sandbox.home_dir().join(".cas");
    let report: Value = serde_json::from_slice(
        &std::fs::read(sandbox_host_cas.join("retention/last-sweep.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(report["applied"], true);
    let deadline = std::time::Instant::now() + RESPONSE_TIMEOUT;
    while !(sandbox_host_cas.join("last_global_sweep").is_file()
        && std::fs::metadata(sandbox_host_cas.join("logs/global-sweep.log"))
            .is_ok_and(|log| log.len() > 0))
    {
        assert!(
            std::time::Instant::now() < deadline,
            "startup worktree sweep did not finish"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    drop(client);

    let touches_after_serve: i64 = rusqlite::Connection::open(&sandbox_host_db)
        .unwrap()
        .query_row(
            "SELECT touch_count FROM known_repos WHERE path = ?1",
            [sandbox.path().canonicalize().unwrap().to_string_lossy()],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        touches_after_serve >= 2,
        "sandbox serve must register/touch the sandbox-local repo"
    );
    assert_eq!(
        std::fs::read(&host_db).unwrap(),
        host_db_before,
        "sandbox serve mutated the inherited host known-repo database"
    );
    assert_eq!(
        std::fs::read(&host_config_sentinel).unwrap(),
        host_config_before,
        "sandbox serve mutated inherited XDG config state"
    );
    let host_row: (String, String, i64) = rusqlite::Connection::open(&host_db)
        .unwrap()
        .query_row(
            "SELECT first_seen_at, last_touched_at, touch_count
             FROM known_repos WHERE path = '/sentinel/host/repo'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(host_row, ("HOST-BEFORE".into(), "HOST-BEFORE".into(), 41));

    for home in [&host_home, &empty_home] {
        let mut serve = sandbox.command();
        assert_command_is_sandboxed(&serve, &sandbox);
        serve
            .env("CAS_TEST_PROTECTED_HOME", &protected_home)
            .env("HOME", home)
            .env("XDG_CONFIG_HOME", &host_xdg)
            .env("CAS_QA_SANDBOX", sandbox.path());
        let mut client = McpTestClient::spawn_command(serve);
        let initialized = client.initialize();
        assert!(initialized.error.is_none(), "{initialized:?}");
        run_maintenance(&mut client);
        assert!(!home.join(".cas/retention").exists());
    }
    assert!(!empty_home.join(".cas/cas.db").exists());
    assert!(
        std::fs::read(&host_db).unwrap() == host_db_before,
        "QA serve or maintenance changed inherited registry bytes"
    );
    assert!(!host_cas.join("last_global_sweep").exists());
    assert!(!host_cas.join("logs/global-sweep.log").exists());
    assert_eq!(std::fs::read(&host_config_sentinel).unwrap(), host_config_before);

    for qa in [false, true] {
        let mut daemon = sandbox.command();
        daemon.env("CAS_TEST_PROTECTED_HOME", &protected_home);
        daemon.args(["factory", "daemon", "--session", "qa-host", "--workers", "1",
            "--worker-spec-json", "{", "--cwd"]).arg(sandbox.path());
        if qa {
            daemon.env("HOME", &host_home).env("CAS_QA_SANDBOX", sandbox.path());
        }
        let output = daemon.output().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
    }
    let touches_after_daemon: i64 = rusqlite::Connection::open(&sandbox_host_db).unwrap()
        .query_row("SELECT touch_count FROM known_repos", [], |row| row.get(0)).unwrap();
    assert!(touches_after_daemon > touches_after_serve);
    assert!(std::fs::read(&host_db).unwrap() == host_db_before);

    let project = sandbox.path().join("qa-init");
    std::fs::create_dir(&project).unwrap();
    let init = sandbox.command()
        .env("CAS_TEST_PROTECTED_HOME", &protected_home)
        .current_dir(&project)
        .env("HOME", &host_home)
        .env("XDG_CONFIG_HOME", &host_xdg)
        .env("CAS_ROOT", project.join(".cas"))
        .env("CAS_QA_SANDBOX", sandbox.path())
        .env("CODEX_HOME", sandbox.home_dir().join(".codex"))
        .args(["init", "--yes", "--no-integrations"]).output().unwrap();
    assert!(init.status.success(), "{}", String::from_utf8_lossy(&init.stderr));
    assert!(project.join(".cas/cas.db").is_file());
    assert!(std::fs::read(&host_db).unwrap() == host_db_before, "QA startup changed inherited registry bytes");
}

#[test]
fn test_mcp_tool_call_search() {
    let sandbox = CasSandbox::new();

    let mut client = McpTestClient::spawn(&sandbox);
    client.initialize();

    // Add some content first (meta-tool API)
    client.call_tool(
        "memory",
        json!({
            "action": "remember",
            "content": "Rust programming language with ownership and borrowing",
            "tags": "rust,programming"
        }),
    );

    // Search for it (meta-tool API)
    let response = client.call_tool(
        "search",
        json!({
            "action": "search",
            "query": "rust ownership"
        }),
    );

    assert!(response.error.is_none(), "Search should succeed");
    assert!(response.result.is_some());
}

#[test]
fn test_mcp_tool_call_invalid_arguments() {
    let sandbox = CasSandbox::new();

    let mut client = McpTestClient::spawn(&sandbox);
    client.initialize();

    for (tool, action) in [("task", "list"), ("coordination", "peers")] {
        let error = client.call_tool(tool, json!({})).error.unwrap();
        assert_eq!(error.code, -32602);
        let example = json!({"action": action});
        assert!(error.message.contains(&example.to_string()), "{error:?}");
        assert!(client.call_tool(tool, example).error.is_none());
    }

    // Call with missing required argument (meta-tool API)
    let response = client.call_tool(
        "task",
        json!({
            "action": "create",
            "risk": "none"
            // Missing required "title"
        }),
    );

    // Should get an error response
    assert!(
        response.error.is_some() || {
            // Some implementations return success with error in content
            response
                .result
                .as_ref()
                .and_then(|r| r.get("isError"))
                .and_then(|e| e.as_bool())
                .unwrap_or(false)
        },
        "Should indicate error for missing required field"
    );

    // A mistyped argument is a JSON-RPC invalid-params error, not a tool result.
    let response = client.call_tool("task", json!({"action": "list", "limit": "many"}));
    assert_eq!(response.error.as_ref().map(|error| error.code), Some(-32602));
}

#[test]
fn test_mcp_unknown_tool() {
    let sandbox = CasSandbox::new();

    let mut client = McpTestClient::spawn(&sandbox);
    client.initialize();

    let response = client.call_tool("nonexistent_tool", json!({}));

    // Should return an error
    assert!(
        response.error.is_some(),
        "Unknown tool should return error: {response:?}"
    );
}

/// Regression guard for cas-7bb94.
///
/// `test_mcp_unknown_tool` was observed wedging on CI until nextest's 600s
/// slow-timeout killed it, turning Fast Validation red on a commit that
/// touched only an insta snapshot fixture. The 600s was owned by this
/// harness: `send_request` did an unbounded blocking `read_line`, so a
/// server that never answered produced an infinite wait instead of a test
/// failure.
///
/// This test pins the invariant that made the 600s possible: a request that
/// produces no response must surface as a bounded, legible
/// `TransportError::Timeout` — never as an unbounded block. It drives a
/// deliberately silent stub so the non-response is deterministic rather than
/// inferring which unobserved server phase caused the original CI occurrence.
#[cfg(unix)]
#[test]
fn test_response_wait_is_bounded_when_server_never_answers() {
    let budget = std::time::Duration::from_secs(2);
    let mut client = McpTestClient::spawn_silent_stub(budget);

    let started = std::time::Instant::now();
    let result = client.try_send_request("tools/list", None);
    let elapsed = started.elapsed();

    let err = match result {
        Err(err) => err,
        Ok(response) => panic!("silent stub must not produce a response: {response:?}"),
    };

    match &err {
        TransportError::Timeout { child_status, .. } => {
            assert!(
                child_status.is_none(),
                "stub should still be running; got {child_status:?}"
            );
        }
        other => panic!("expected a bounded timeout, got: {other}"),
    }

    // Generous ceiling so this cannot flake on a loaded runner, while still
    // being orders of magnitude below the 600s nextest kill it replaces.
    assert!(
        elapsed < budget + std::time::Duration::from_secs(30),
        "response wait must be bounded by the client timeout; waited {elapsed:?}"
    );

    // The diagnostic must name the method without claiming which unobserved
    // phase failed. The original CI log did not establish that the server read
    // the request, so "accepted the request" would turn a symptom into a false
    // root-cause claim.
    let rendered = err.to_string();
    assert!(
        rendered.contains("tools/list")
            && rendered.contains("cannot distinguish")
            && !rendered.contains("accepted the request"),
        "timeout diagnostic must identify the silent request without overclaiming: {rendered}"
    );
}

/// cas-5eb9: a non-response must arrive with what the server last said.
///
/// 834 failed CI runs since the bounded wait landed carried no occurrence, and
/// the one wedge on record had its stderr nulled, so nothing showed whether the
/// request was ever read. The timeout diagnostic now carries a bounded tail of
/// the child's stderr and of the server's tracing log (where `MCP call_tool
/// START ... id=<id>` lands). This drives a deliberately hung child that floods
/// stderr past the bound and logs a START, then asserts both tails reach the
/// message and the stderr tail kept the end, not the start, within its bound.
#[cfg(unix)]
#[test]
fn test_timeout_diagnostic_carries_bounded_stderr_and_server_log_tails() {
    let log_dir = tempfile::tempdir().expect("server log dir");
    let log_file = log_dir.path().join("cas-2026-10-03.log");
    let script = format!(
        "printf 'stub-first-words-cas-5eb9\\n' >&2; \
         head -c {flood} /dev/zero | tr '\\000' x >&2; \
         printf 'INFO MCP call_tool START method=\"tools/call\" tool=nonexistent_tool id=1\\n' > '{log}'; \
         printf '\\nstub-last-words-cas-5eb9\\n' >&2; \
         exec 3>&1; cat >/dev/null",
        flood = DIAGNOSTIC_TAIL_BYTES * 5,
        log = log_file.display(),
    );
    let mut client = McpTestClient::spawn_hung_stub(
        &script,
        Some(log_dir.path().to_path_buf()),
        std::time::Duration::from_secs(3),
    );

    let err = match client.try_send_request("tools/call", Some(json!({"name": "nonexistent_tool"}))) {
        Err(err) => err,
        Ok(response) => panic!("hung stub must not produce a response: {response:?}"),
    };
    let rendered = err.to_string();
    let TransportError::Timeout {
        child_status,
        stderr_tail,
        server_log_tail,
        ..
    } = err
    else {
        panic!("expected a bounded timeout, got: {rendered}");
    };

    assert!(child_status.is_none(), "stub should still be running: {child_status:?}");
    assert!(
        stderr_tail.contains("stub-last-words-cas-5eb9"),
        "the stderr tail keeps what the child printed last: {stderr_tail}"
    );
    assert!(
        !stderr_tail.contains("stub-first-words-cas-5eb9") && stderr_tail.len() <= DIAGNOSTIC_TAIL_BYTES,
        "the stderr tail is bounded to the last {DIAGNOSTIC_TAIL_BYTES} bytes, got {} bytes",
        stderr_tail.len()
    );
    let (path, log_tail) = server_log_tail.expect("the server log tail is captured");
    assert_eq!(path, log_file);
    assert!(log_tail.contains("MCP call_tool START") && log_tail.contains("id=1"));
    assert!(
        rendered.contains("stub-last-words-cas-5eb9")
            && rendered.contains("MCP call_tool START")
            && rendered.contains("cannot distinguish"),
        "both tails reach the timeout message: {rendered}"
    );
}

#[test]
fn test_mcp_rule_lifecycle() {
    let sandbox = CasSandbox::new();

    let mut client = McpTestClient::spawn(&sandbox);
    client.initialize();

    // Create a rule (meta-tool API)
    let create_response = client.call_tool(
        "rule",
        json!({
            "action": "create",
            "content": "Always use descriptive variable names in tests",
            "tags": "testing,style"
        }),
    );

    assert!(
        create_response.error.is_none(),
        "Rule create should succeed: {:?}",
        create_response.error
    );

    // List all rules (meta-tool API)
    let list_all_response = client.call_tool(
        "rule",
        json!({
            "action": "list_all"
        }),
    );
    assert!(list_all_response.error.is_none());
}

#[test]
fn test_mcp_context() {
    let sandbox = CasSandbox::new();

    let mut client = McpTestClient::spawn(&sandbox);
    client.initialize();

    // Add some data (meta-tool API)
    client.call_tool(
        "memory",
        json!({
            "action": "remember",
            "content": "Context test memory entry"
        }),
    );

    client.call_tool(
        "task",
        json!({
            "action": "create",
            "risk": "none",
            "title": "Context test task"
        }),
    );

    // Get context (meta-tool API)
    let response = client.call_tool(
        "search",
        json!({
            "action": "context"
        }),
    );

    assert!(response.error.is_none(), "Context should succeed");
    assert!(response.result.is_some());

    let result = response.result.unwrap();
    let empty_vec = vec![];
    let content = result
        .get("content")
        .and_then(|c| c.as_array())
        .unwrap_or(&empty_vec);

    // Context should have content
    assert!(!content.is_empty(), "Context should have content");
}

#[test]
fn test_mcp_doctor() {
    let sandbox = CasSandbox::new();

    let command = sandbox.command();
    #[cfg(unix)]
    let command = {
        use std::os::unix::fs::PermissionsExt;
        let ps = sandbox.path().join("ps");
        std::fs::write(&ps, "#!/bin/sh\nexit 126\n").unwrap();
        std::fs::set_permissions(&ps, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = std::env::var_os("PATH").unwrap_or_default();
        let path = std::env::join_paths(
            std::iter::once(sandbox.path().to_path_buf()).chain(std::env::split_paths(&path)),
        ).unwrap();
        let mut command = command;
        command.env("PATH", path);
        command
    };
    let mut client = McpTestClient::spawn_command(command);
    client.initialize();

    // Doctor is accessed via system with action: doctor
    let response = client.call_tool(
        "system",
        json!({
            "action": "doctor"
        }),
    );

    assert!(response.error.is_none(), "Doctor should succeed");
    assert!(response.result.is_some());
}


#[test]
fn test_mcp_consolidated_memory_tool() {
    let sandbox = CasSandbox::new();

    let mut client = McpTestClient::spawn(&sandbox);
    client.initialize();

    // Test memory with "remember" action
    let response = client.call_tool(
        "memory",
        json!({
            "action": "remember",
            "content": "Consolidated memory test entry",
            "entry_type": "learning"
        }),
    );

    assert!(
        response.error.is_none(),
        "Memory remember should succeed: {:?}",
        response.error
    );
}

#[test]
fn test_mcp_consolidated_task_tool() {
    let sandbox = CasSandbox::new();

    let mut client = McpTestClient::spawn(&sandbox);
    client.initialize();

    // Test task with "create" action
    let response = client.call_tool(
        "task",
        json!({
            "action": "create",
            "risk": "none",
            "title": "Consolidated task test"
        }),
    );

    assert!(
        response.error.is_none(),
        "Task create should succeed: {:?}",
        response.error
    );
}


#[test]
fn test_mcp_invalid_json_rpc() {
    let sandbox = CasSandbox::new();

    let mut client = McpTestClient::spawn(&sandbox);
    // Must initialize first per MCP protocol
    client.initialize();

    // Send request with invalid method
    let response = client.send_request("invalid/method", None);

    // Should get method not found error
    assert!(response.error.is_some(), "Invalid method should error");
    if let Some(error) = response.error {
        assert_eq!(error.code, -32601, "Should be method not found error");
        assert!(
            !error.message.is_empty(),
            "Error message should be populated"
        );
        let _ = error.data.as_ref();
    }
}

#[test]
fn test_mcp_resources_list_changed_capability() {
    let sandbox = CasSandbox::new();

    let mut client = McpTestClient::spawn(&sandbox);
    let response = client.initialize();

    assert!(response.error.is_none(), "Initialize should succeed");
    let result = response.result.unwrap();

    let capabilities = result
        .get("capabilities")
        .expect("should have capabilities");
    let resources = capabilities.get("resources");

    assert!(
        resources.is_some(),
        "Should have resources capability: {capabilities:?}"
    );

    let resources = resources.unwrap();
    let list_changed = resources.get("listChanged").and_then(|v| v.as_bool());

    assert_eq!(
        list_changed,
        Some(true),
        "resources.listChanged should be true: {resources:?}"
    );
}

#[test]
fn test_mcp_mutation_with_notifications() {
    // This test verifies that mutations work correctly even with notification code path
    // (notifications are fire-and-forget, so we can't directly verify they were sent,
    // but we verify the mutation succeeds and doesn't crash)
    let sandbox = CasSandbox::new();

    let mut client = McpTestClient::spawn(&sandbox);
    client.initialize();

    // List resources first (this captures the peer for notifications)
    let list_response = client.send_request("resources/list", None);
    assert!(
        list_response.error.is_none(),
        "List resources should succeed"
    );

    // Create a memory (triggers notification)
    let response = client.call_tool(
        "memory",
        json!({
            "action": "remember",
            "content": "Test entry for notification test"
        }),
    );

    assert!(
        response.error.is_none(),
        "Memory create should succeed: {:?}",
        response.error
    );

    let response = client.call_tool(
        "task",
        json!({
            "action": "create",
            "risk": "none",
            "title": "Test task for notification test"
        }),
    );

    assert!(
        response.error.is_none(),
        "Task create should succeed: {:?}",
        response.error
    );

    let list_response = client.send_request("resources/list", None);
    assert!(list_response.error.is_none());

    let result = list_response.result.unwrap();
    let resources = result
        .get("resources")
        .and_then(|r| r.as_array())
        .expect("Should have resources array");

    // Should have at least one resource after mutations
    // (exact count may vary due to test parallelism)
    assert!(
        !resources.is_empty(),
        "Should have resources after mutations: {resources:?}"
    );
}


#[test]
#[cfg(unix)]
fn test_serve_fails_fast_on_unreadable_cas_db() {
    use std::os::unix::fs::PermissionsExt;

    let sandbox = CasSandbox::new();
    let db_path = sandbox.cas_root().join("cas.db");

    // Restore permissions on exit so TempDir cleanup can proceed even if the
    // assertions below panic. The guard is created BEFORE the chmod so any
    // panic between chmod-and-spawn still triggers the restore on unwind
    // (review A3).
    struct RestorePerms(std::path::PathBuf);
    impl Drop for RestorePerms {
        fn drop(&mut self) {
            if let Ok(meta) = std::fs::metadata(&self.0) {
                let mut p = meta.permissions();
                p.set_mode(0o644);
                let _ = std::fs::set_permissions(&self.0, p);
            }
        }
    }
    let _guard = RestorePerms(db_path.clone());

    // Strip every permission from cas.db. The next `Connection::open` from
    // `cas serve` will fail with EACCES. The previous code path swallowed this
    // error with `let _ = core.open_store()` and continued to "Starting MCP
    // server (13 tools)" — exactly the silent failure mode this test guards
    // against. (We use chmod-0000 rather than corrupt-bytes because SQLite's
    // WAL mode will happily rewrite a garbage header on first open.)
    let mut perms = std::fs::metadata(&db_path).unwrap().permissions();
    perms.set_mode(0o000);
    std::fs::set_permissions(&db_path, perms).expect("chmod 000 cas.db");

    // Spawn `cas serve` and wait for it to fail. Send NOTHING on stdin —
    // a healthy server would block on the JSON-RPC handshake; a fail-fast
    // server exits on its own.
    let mut cmd = sandbox.command();
    cmd.arg("serve")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("spawn cas serve");

    // EACCES is returned synchronously by the very first store open — well
    // inside the production EAGER_INIT_BUDGET (45s) and orders of magnitude
    // faster than the budget itself would fire. Give the process a generous
    // 25s ceiling to avoid flaking on slow CI while still staying under the
    // budget so a regression that changed the *budget* path (rather than the
    // EACCES path) would be visible as a different failure shape.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(25);
    let exit_status = loop {
        match child.try_wait().expect("try_wait") {
            Some(status) => break status,
            None => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    panic!(
                        "cas serve did not exit within 25s on unreadable cas.db — \
                         the silent-zero-tool regression is back. The server should \
                         abort during eager store init, not hang waiting for stdin."
                    );
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    };

    assert!(
        !exit_status.success(),
        "cas serve must exit non-zero when cas.db is unreadable; got success exit"
    );
}

fn candidate_worktree(sandbox: &CasSandbox) -> (tempfile::TempDir, std::path::PathBuf) {
    for args in [
        vec!["init", "--quiet"],
        vec![
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.test",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "fixture",
        ],
    ] {
        let mut git = Command::new("git");
        sandbox.configure_command(&mut git);
        let output = git.args(args).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let scratch = tempfile::tempdir().unwrap();
    let worktree = scratch.path().join("scratch-candidate");
    let mut git = Command::new("git");
    sandbox.configure_command(&mut git);
    let output = git
        .args(["worktree", "add", "--detach", "--quiet"])
        .arg(&worktree)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    (scratch, worktree)
}

#[cfg(unix)]
fn worktree_serve_command(
    sandbox: &CasSandbox,
    worktree: &std::path::Path,
    installed: bool,
) -> Command {
    // Give this fixture its own PATH install, independent of the host's cas.
    let bin = sandbox.path().join(if installed {
        "installed-bin"
    } else {
        "other-bin"
    });
    std::fs::create_dir_all(&bin).unwrap();
    if !bin.join("cas").exists() {
        std::os::unix::fs::symlink(
            if installed {
                support::cas_binary()
            } else {
                std::env::current_exe().unwrap()
            },
            bin.join("cas"),
        )
        .unwrap();
    }
    let paths = std::iter::once(bin).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect::<Vec<_>>(),
    );
    let mut command = sandbox.command();
    command
        .current_dir(worktree)
        .env("CLAUDE_PROJECT_DIR", worktree)
        .env("PATH", std::env::join_paths(paths).unwrap())
        .env_remove("CAS_ROOT")
        .env_remove("CAS_DIR");
    command
}

#[cfg(unix)]
#[test]
fn test_serve_migration_requires_explicit_root_or_installed_binary_cas_a65b() {
    let sandbox = CasSandbox::new();
    let (_scratch, worktree) = candidate_worktree(&sandbox);
    let db_path = sandbox.cas_root().join("cas.db");
    let make_pending = || {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "DROP INDEX IF EXISTS idx_verification_capabilities_dispatch;
             DROP INDEX IF EXISTS idx_verifications_dispatch;
             ALTER TABLE verification_capabilities DROP COLUMN dispatch_id;
             ALTER TABLE verifications DROP COLUMN dispatch_id;
             DELETE FROM cas_migrations WHERE id = 213;",
        )
        .unwrap();
    };
    make_pending();

    // The candidate must not upgrade a live store found through a worktree.
    // CLAUDE_PROJECT_DIR identifies the worktree, not consent to mutate its parent.
    let output = worktree_serve_command(&sandbox, &worktree, false)
        .arg("serve")
        .output()
        .unwrap();
    let pending: i64 = rusqlite::Connection::open(&db_path)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM cas_migrations WHERE id = 213",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        pending, 0,
        "a candidate must leave the inherited store's migration ledger unchanged"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "unapproved migration must refuse startup: {stderr}"
    );
    assert!(
        stderr.contains("CAS_ROOT") && stderr.contains("HOME"),
        "refusal must explain isolation: {stderr}"
    );

    for explicit_root in [true, false] {
        // Both explicit factory roots and the installed PATH binary may repair schemas.
        if !explicit_root {
            make_pending();
        }
        let mut explicit = worktree_serve_command(&sandbox, &worktree, !explicit_root);
        if explicit_root {
            explicit.env("CAS_ROOT", sandbox.cas_root());
        }
        let mut client = McpTestClient::spawn_command_capturing_stderr(explicit);
        let response = client.initialize();
        assert!(
            response.error.is_none(),
            "cas serve must start after repairing pending m213: {:?}",
            response.error
        );
        let stderr = client.stop_and_read_stderr();

        let conn = rusqlite::Connection::open(&db_path).unwrap();
        for table in ["verification_capabilities", "verifications"] {
            assert_eq!(
                conn.query_row(
                    &format!(
                        "SELECT COUNT(*) FROM pragma_table_info('{table}')
                         WHERE name = 'dispatch_id'"
                    ),
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap(),
                1,
                "cas serve must restore m213's dispatch_id column for {table}"
            );
        }
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM cas_migrations WHERE id = 213",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
            1,
            "automatic startup repair must record m213 as applied"
        );
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn current_worktree_store_stays_readable_without_candidate_cloud_sync_cas_a65b() {
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::any};
    let sandbox = CasSandbox::new();
    let (_scratch, worktree) = candidate_worktree(&sandbox);
    let server = MockServer::start().await;
    let cloud = cas::cloud::CloudConfig {
        endpoint: server.uri(),
        token: Some("synthetic-test-token".into()),
        ..Default::default()
    };
    cas::cloud::set_canonical_id_in_config_toml(sandbox.cas_root(), "candidate-fixture").unwrap();
    cloud.save_to_cas_dir(sandbox.cas_root()).unwrap();
    for (binding, installed, sync_allowed) in [
        ("implicit", false, false),
        ("invalid-root", false, false),
        ("explicit", false, true),
        ("installed", true, true),
    ] {
        server.reset().await;
        let mock =
            Mock::given(any()).respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "entries": [], "tasks": [], "rules": [], "skills": [],
                "task_dependencies": [], "pulled_at": "2026-10-22T10:00:00Z"
            })));
        let mock = if sync_allowed {
            mock.expect(1..)
        } else {
            mock.expect(0)
        };
        let mock = mock.mount_as_scoped(&server).await;
        let mut command = worktree_serve_command(&sandbox, &worktree, installed);
        match binding {
            "explicit" => {
                command.env("CAS_ROOT", sandbox.cas_root());
            }
            "invalid-root" => {
                command.env("CAS_ROOT", worktree.join("missing"));
            }
            _ => {}
        }
        let mut client = McpTestClient::spawn_command_capturing_stderr(command);
        assert!(
            client.initialize().error.is_none(),
            "{binding}: current schemas must still serve"
        );
        assert!(
            client.list_tools().error.is_none(),
            "{binding}: tool discovery must work"
        );
        let read = client.call_tool("task", json!({"action": "list"}));
        assert!(
            read.error.is_none(),
            "{binding}: ordinary reads must work: {:?}",
            read.error
        );
        assert_ne!(
            read.result
                .as_ref()
                .and_then(|result| result.get("isError"))
                .and_then(Value::as_bool),
            Some(true),
            "{binding}: task list returned an error: {:?}",
            read.result
        );
        if sync_allowed {
            tokio::time::timeout(
                std::time::Duration::from_secs(10),
                mock.wait_until_satisfied(),
            )
            .await
            .expect("authorized startup must reach the fixture cloud");
        }
        let stderr = client.stop_and_read_stderr();
        if !sync_allowed {
            assert!(
                server.received_requests().await.unwrap().is_empty(),
                "{binding}: candidate must not start cloud sync"
            );
            assert!(
                stderr.contains("CAS_ROOT") && stderr.contains("HOME"),
                "{binding}: isolation remedy missing: {stderr}"
            );
        }
    }
}



/// cas-8256: a factory worker's `cas serve` never runs the code indexer
/// against the shared store; the canonical checkout's serve still does.
/// Every worker used to index its whole worktree on boot (58 copies, 364k
/// symbols in the cassy store).
#[test]
fn factory_worker_serve_never_starts_the_code_indexer_cas_8256() {
    let sandbox = CasSandbox::new();
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(sandbox.path())
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "--quiet"]);
    std::fs::create_dir_all(sandbox.path().join("src")).unwrap();
    std::fs::write(
        sandbox.path().join("src/lib.rs"),
        "pub fn sandbox_symbol() {}\n",
    )
    .unwrap();

    let mut worker = sandbox.command();
    worker.env("CAS_AGENT_ROLE", "worker");
    let mut client = McpTestClient::spawn_command_capturing_stderr(worker);
    client.initialize();
    let stderr = client.stop_and_read_stderr();

    let files: i64 = rusqlite::Connection::open(sandbox.path().join(".cas/cas.db"))
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name = 'code_files'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    if files > 0 {
        let indexed: i64 = rusqlite::Connection::open(sandbox.path().join(".cas/cas.db"))
            .unwrap()
            .query_row("SELECT COUNT(*) FROM code_files", [], |row| row.get(0))
            .unwrap();
        assert_eq!(indexed, 0, "worker serve indexed source files");
    }

    // Canonical writer role is covered by daemon::canonical_code_index_tests.
}

/// GH #1170: a `.cas` holding only `proxy.toml` (an isolated MCP proxy
/// store). `cas serve` must refuse without leaving an empty `cas.db` that
/// fools init, `cas update --schema-only` must fail rather than exit 0 having
/// done nothing, and `cas init --force` must leave a store serve accepts.
#[test]
fn partial_cas_with_only_proxy_toml_initializes_and_serves_gh_1170() {
    let sandbox = CasSandbox::new();
    let cas_dir = sandbox.path().join(".cas");
    std::fs::remove_dir_all(&cas_dir).expect("drop the sandbox store");
    std::fs::create_dir_all(&cas_dir).expect("partial .cas");
    std::fs::write(cas_dir.join("proxy.toml"), "").expect("proxy.toml");

    // serve refuses, and does not leave a v0 cas.db behind.
    let refused = sandbox
        .command()
        .arg("serve")
        .stdin(Stdio::null())
        .output()
        .expect("run cas serve");
    assert!(!refused.status.success(), "serve must refuse a partial .cas");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("cas init"), "the refusal names the fix: {stderr}");
    let leftover = cas_dir.join("cas.db");
    assert!(
        !leftover.exists() || std::fs::metadata(&leftover).unwrap().len() == 0,
        "serve must not create a store"
    );

    // A v0 cas.db as 3.49.0's serve left it must not read as initialized.
    std::fs::write(&leftover, b"").expect("empty cas.db");

    let schema_only = sandbox
        .command()
        .args(["update", "--schema-only"])
        .output()
        .expect("run cas update --schema-only");
    assert!(
        !schema_only.status.success(),
        "--schema-only that migrated nothing must fail: {}",
        String::from_utf8_lossy(&schema_only.stdout)
    );

    let init = sandbox
        .command()
        .args(["init", "--force", "--yes", "--no-integrations"])
        .output()
        .expect("run cas init --force");
    assert!(
        init.status.success(),
        "init --force: {}",
        String::from_utf8_lossy(&init.stderr)
    );

    // serve now starts at the current schema.
    let mut client = McpTestClient::spawn(&sandbox);
    let response = client.initialize();
    assert!(
        response.error.is_none(),
        "serve must start after init --force: {response:?}"
    );
}

#[test]
fn guide_entry_saved_in_the_cli_is_read_and_edited_over_mcp() {
    let sandbox = CasSandbox::new();
    let home = tempfile::TempDir::new_in(cas::test_paths::runtime_fixture_parent()).unwrap();
    let project = home.path().join("acme");
    let guide = home.path().join("guide");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(&guide).unwrap();
    for args in [&["init", "-q"][..], &["remote", "add", "origin", "git@github.com:org/acme.git"]] {
        assert!(Command::new("git").args(args).current_dir(&project).status().unwrap().success());
    }
    let registry = guide.join("projects.yaml");
    std::fs::write(
        &registry,
        concat!(
            "schema_version: 1\n",
            "vault_convention:\n",
            "  dev_template: \"ps-{slug}-dev\"\n",
            "  prod_template: \"ps-{slug}-prod\"\n",
            "  shared_dev: \"ps-shared-dev\"\n",
            "  service_account_template: \"sa-ps-{slug}-dev\"\n",
            "projects: []\n",
        ),
    )
    .unwrap();
    let command = || {
        let mut command = sandbox.command();
        command
            .current_dir(&project)
            .env("HOME", home.path())
            .env_remove("HITCHHIKER_HUB")
            .env_remove("HITCHHIKER_BIN")
            .env_remove("OP_SERVICE_ACCOUNT_TOKEN")
            .env("CAS_ROOT", project.join(".cas"))
            .env("CAS_DIR", project.join(".cas"))
            .env("CLAUDE_PROJECT_DIR", &project);
        command
    };
    let run = |args: &[&str]| {
        let output = command().args(args).output().unwrap();
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        output.stdout
    };
    let entry = |args: &[&str]| serde_json::from_slice::<Value>(&run(args)).unwrap();

    run(&["init", "--yes", "--no-integrations"]);
    let mut server = command();
    server.env("CAS_SESSION_ID", "guide-caller");
    let mut client = McpTestClient::spawn_command(server);
    client.initialize();
    let token = format!("ghp_{}", "a1B2c3D4e5F6".repeat(3));
    for key in ["apply", "local_only", token.as_str()] {
        let error = client.call_tool("guide", json!({"action":"onboard", (key):token})).error.unwrap();
        assert_eq!(error.code, -32602);
        assert!(!format!("{error:?}").contains(&token));
    }
    let mut guide_tool = |arguments: Value| {
        let response = client.call_tool("guide", arguments);
        response.result.expect("guide answers")
    };
    assert_eq!(guide_tool(json!({"action": "list"}))["structuredContent"]["kind"], "not_configured");

    run(&["guide", "setup", guide.to_str().unwrap()]);
    let mut draft = entry(&["guide", "preview"]);
    draft["project"]["scope"] = json!("client");
    let file = home.path().join("entry.json");
    std::fs::write(&file, draft.to_string()).unwrap();
    entry(&["guide", "save", file.to_str().unwrap()]);

    let key = entry(&["--json", "guide", "list", "--scope", "client"])["entries"][0]["project"]["cassy_project_id"].clone();
    let shown = entry(&["guide", "show", key.as_str().unwrap()]);
    assert_eq!(guide_tool(json!({"action": "show", "project": key}))["structuredContent"], shown);

    let mut edited = shown.clone();
    edited["project"]["primary_owner"] = json!("Dana");
    guide_tool(json!({"action": "save", "entry": edited}));
    let current = entry(&["guide", "show", key.as_str().unwrap()]);
    assert_eq!(current["project"]["primary_owner"], "Dana");

    let on_disk = std::fs::read(&registry).unwrap();
    let stale = guide_tool(json!({"action": "save", "entry": shown}));
    assert_eq!((&stale["isError"], &stale["structuredContent"]["kind"]), (&json!(true), &json!("stale")));
    assert!(Command::new("git").args(["init", "-q"]).current_dir(&guide).status().unwrap().success());
    let preview = command()
        .args(["guide", "preview", key.as_str().unwrap()])
        .current_dir(&guide)
        .env_remove("CAS_ROOT")
        .env_remove("CAS_DIR")
        .env_remove("CLAUDE_PROJECT_DIR")
        .output()
        .unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&preview.stdout).ok(), Some(current.clone()), "{preview:?}");

    let mut repeated = current.clone();
    let row = json!({"key": "same", "label": "Probe", "value": "echo_probe_7", "kind": "note"});
    repeated["project"]["strings"] = json!([row, row]);
    std::fs::write(&file, repeated.to_string()).unwrap();
    let refused = command().args(["--json", "guide", "save", file.to_str().unwrap()]).output().unwrap();
    assert!(!refused.status.success());
    let body: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(body, guide_tool(json!({"action": "save", "entry": repeated}))["structuredContent"]);
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains(body["issues"][0]["field"].as_str().unwrap()), "{stderr}");
    assert!(!stderr.contains("echo_probe_7"), "{stderr}");

    let mut leaky = current;
    leaky["project"]["strings"] = json!([{"key": "token", "label": "Token", "value": token, "kind": "note"}]);
    let refused = guide_tool(json!({"action": "save", "entry": leaky}));
    assert_eq!(refused["structuredContent"]["kind"], "secret");
    assert!(!refused.to_string().contains(&token));
    assert_eq!(std::fs::read(&registry).unwrap(), on_disk);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let hhg = home.path().join(".local/bin/hitchhiker");
        std::fs::create_dir_all(hhg.parent().unwrap()).unwrap();
        std::fs::write(&hhg, include_bytes!("../../crates/cas-project/src/guide/fixtures/hitchhiker")).unwrap();
        std::fs::set_permissions(&hhg, std::fs::Permissions::from_mode(0o700)).unwrap();
        // The shared Hitchhiker fixture reads the JSON subset of YAML.
        let before = serde_json::to_vec(&serde_yaml::from_slice::<Value>(&on_disk).unwrap()).unwrap();
        std::fs::write(&registry, &before).unwrap();
        assert!(Command::new(&hhg).arg("init-fixture").current_dir(&guide).env_clear()
            .env("PATH", "/usr/bin:/bin").status().unwrap().success());
        let workflow = project.join(".github/workflows/deploy.yml");
        std::fs::create_dir_all(workflow.parent().unwrap()).unwrap();
        std::fs::write(&workflow, "name: Deploy").unwrap();
        assert!(Command::new("git").arg("add").arg(&workflow).current_dir(&project).status().unwrap().success());
        let mut refused_as = |caller: &str| {
            for request in [json!({"action":"onboard"}), json!({"action":"onboard", "plan":{}, "apply":true})] {
                let refused = guide_tool(request);
                assert_eq!(refused["isError"], true, "{caller}");
                assert_eq!(refused["structuredContent"]["kind"], "unsafe", "{caller}: {refused}");
            }
        };
        refused_as("unregistered");
        let agents = cas::store::open_agent_store(&project.join(".cas")).unwrap();
        let mut agent = cas::types::Agent::new("guide-caller".into(), "guide-caller".into());
        agents.register(&agent).unwrap();
        use cas::types::AgentRole::{Director, Standard, Supervisor, Worker};
        for role in [Standard, Director, Worker] {
            agent.role = role;
            agents.update(&agent).unwrap();
            refused_as(&format!("{role:?}"));
        }
        agent.role = Supervisor;
        agents.update(&agent).unwrap();
        let shell = |role: Option<&str>| {
            let mut cli = command();
            cli.args(["--json", "guide", "onboard"]).env("CAS_AGENT_ID", "guide-caller");
            if let Some(role) = role {
                cli.env("CAS_AGENT_ROLE", role);
            }
            let output = cli.output().unwrap();
            (output.status.success(), serde_json::from_slice::<Value>(&output.stdout).unwrap())
        };
        let (allowed, refusal) = shell(None);
        assert!(!allowed);
        assert_eq!(refusal["kind"], "unsafe");
        let mut plan = entry(&["guide", "onboard"]);
        assert_eq!(shell(Some("supervisor")), (true, plan.clone()));
        assert_eq!(plan, guide_tool(json!({"action":"onboard"}))["structuredContent"]);
        assert_eq!(plan["status"], "preview");
        assert!(plan["capabilities"].as_array().unwrap().contains(&json!("sync")));
        assert_eq!(plan["infra"]["services"][0]["vendor_name"], "Neon");
        assert_eq!(plan["entry"]["project"]["primary_owner"], "Dana");
        for detail in ["docs", "procedures", "infra"] {
            assert!(plan["missing"].as_array().unwrap().contains(&json!(detail)));
        }
        let path = file.to_str().unwrap();
        plan["entry"]["project"]["backup_owner"] = json!("Robin");
        plan["entry"]["project"]["docs"] = json!([{"title":"Deploy","url":"docs/deploy.md","link_status":"unverified"}]);
        std::fs::write(&file, plan.to_string()).unwrap();
        let edited = entry(&["guide", "onboard", path]);
        assert_eq!(edited, guide_tool(json!({"action":"onboard", "plan":plan}))["structuredContent"]);
        assert!(edited["changed"].as_array().unwrap().contains(&json!("backup_owner")));
        assert_ne!(edited["evidence"], plan["evidence"]);
        assert!(edited["entry"]["drift"].as_array().unwrap().iter().any(|item| item["kind"] == "link_broken"));
        let plan = edited;
        std::fs::write(&file, plan.to_string()).unwrap();
        for required in ["revision", "evidence"] {
            let mut incomplete = plan.clone();
            incomplete.as_object_mut().unwrap().remove(required);
            let refusal = guide_tool(json!({"action":"onboard", "plan":incomplete, "apply":true}));
            assert_eq!(refusal["structuredContent"]["issues"][0]["field"], required);
        }
        for request in [
            json!({"action":"onboard", "apply":true}),
            json!({"action":"onboard", "plan":plan, "apply":true, "project":"/other"}),
        ] {
            assert_eq!(guide_tool(request)["structuredContent"]["kind"], "invalid");
        }
        let mut leaky = plan.clone();
        leaky["entry"]["project"]["primary_owner"] = json!(token);
        let secret = guide_tool(json!({"action":"onboard", "plan":leaky, "apply":true}));
        assert_eq!(secret["structuredContent"]["kind"], "secret");
        assert!(!secret.to_string().contains(&token));
        std::fs::write(&workflow, "name: Changed").unwrap();
        let changed = command().args(["--json", "guide", "onboard", path, "--apply"]).output().unwrap();
        assert!(!changed.status.success());
        let body: Value = serde_json::from_slice(&changed.stdout).unwrap();
        assert_eq!(body["kind"], "stale");
        std::fs::write(&workflow, "name: Deploy").unwrap();
        assert_eq!(std::fs::read(&registry).unwrap(), before);
        assert!(!guide.join("guide/infra/acme.json").exists());
        let remote = guide.join("remote.json");
        assert!(!remote.exists());

        let saved = entry(&["guide", "onboard", path, "--apply", "--local-only"]);
        assert_eq!(saved["status"], "local_only");
        assert_ne!(saved["revision"], plan["revision"]);
        assert!(!remote.exists());
        let after = std::fs::read(&registry).unwrap();
        for apply in [false, true] {
            let stale = guide_tool(json!({"action":"onboard", "plan":plan, "apply":apply}));
            assert_eq!(stale["isError"], true);
            assert_eq!(stale["structuredContent"]["kind"], "stale");
            assert!(stale["structuredContent"].get("status").is_none());
            let mut cli = command();
            cli.args(["--json", "guide", "onboard", path]);
            if apply {
                cli.arg("--apply");
            }
            let refusal = cli.output().unwrap();
            assert!(!refusal.status.success());
            assert_eq!(serde_json::from_slice::<Value>(&refusal.stdout).unwrap(), stale["structuredContent"]);
        }
        assert_eq!(std::fs::read(&registry).unwrap(), after);
        assert_eq!(entry(&["guide", "onboard"])["entry"]["project"], plan["entry"]["project"]);
        let failed = guide.join("sync-fails");
        std::fs::write(&failed, "").unwrap();
        std::fs::write(&file, saved.to_string()).unwrap();
        let cli = command().args(["--json", "guide", "onboard", path, "--apply"]).output().unwrap();
        assert!(!cli.status.success());
        let retry = serde_json::from_slice::<Value>(&cli.stdout).unwrap();
        assert_eq!(retry["status"], "sync_failed");
        assert_eq!(retry["revision"], saved["revision"]);
        let partial = guide_tool(json!({"action":"onboard", "plan":retry, "apply":true}));
        assert_eq!(partial["isError"], true);
        assert_eq!(partial["structuredContent"]["status"], "sync_failed");
        assert!(partial["structuredContent"]["recovery"].is_string());
        std::fs::remove_file(failed).unwrap();
        std::fs::write(&workflow, "name: Changed").unwrap();
        let stale = guide_tool(json!({"action":"onboard", "plan":partial["structuredContent"], "apply":true}));
        assert_eq!(stale["structuredContent"]["kind"], "stale");
        assert_eq!(std::fs::read(&registry).unwrap(), after);
        assert!(!remote.exists());
        std::fs::write(&workflow, "name: Deploy").unwrap();
        let shared = guide_tool(json!({"action":"onboard", "plan":partial["structuredContent"], "apply":true}));
        assert_eq!(shared["structuredContent"]["status"], "synced");
        assert_eq!(std::fs::read(remote).unwrap(), after);
        assert_eq!(entry(&["--json", "guide", "list"])["entries"].as_array().unwrap().len(), 1);
    }
}
