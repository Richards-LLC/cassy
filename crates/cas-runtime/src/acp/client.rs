//! Newline-delimited JSON-RPC with one ACP server process.
use std::io::{BufRead, BufReader, Read, Seek, Write};
use std::process::{Child, ChildStdin, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use serde_json::{Value, json};

use crate::bounded_process::{Command, Deadline, run_command};

/// Both servers leave within 0.1 s of their input closing. The pane's own stop
/// waits 3 s before it kills, so this has to be well inside that.
const GRACE: Duration = Duration::from_millis(1500);

pub(super) enum Wire {
    Message(Value),
    Closed,
}

pub(super) struct Client {
    child: Child,
    stdin: Option<ChildStdin>,
    next: u64,
    /// Answers to [`Client::ask`], which runs before the pane takes input.
    answers: Receiver<Value>,
    name: String,
    /// Processes the server started at launch. OpenCode's own server leaves
    /// this process group, so nothing else would end it.
    helpers: Vec<u32>,
}

impl Client {
    pub fn start(command: &[String], forward: impl Fn(Wire) -> bool + Send + 'static) -> anyhow::Result<Self> {
        let (program, arguments) = command.split_first().context("no ACP server command")?;
        let mut server = Command::new(program);
        server.args(arguments).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = server.spawn().with_context(|| format!("could not start {program}"))?;
        let stdout = child.stdout.take().expect("piped");
        let stdin = child.stdin.take();
        let (answer, answers) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
                // Ids below the first prompt's belong to `ask`.
                let asked = message.get("method").is_none() && message["id"].as_u64().is_some_and(|id| id < ASKED);
                let open = if asked { answer.send(message).is_ok() } else { forward(Wire::Message(message)) };
                if !open && !asked {
                    return;
                }
            }
            drop(answer);
            forward(Wire::Closed);
        });
        Ok(Self { child, stdin, next: 0, answers, name: program.clone(), helpers: Vec::new() })
    }

    pub fn send(&mut self, message: &Value) -> anyhow::Result<()> {
        let stdin = self.stdin.as_mut().context("the ACP server's input is closed")?;
        // A dead server is reported once, by its closed output.
        let _ = writeln!(stdin, "{message}").and_then(|()| stdin.flush());
        Ok(())
    }

    pub fn notify(&mut self, method: &str, params: Value) -> anyhow::Result<()> {
        self.send(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
    }

    /// Send a request whose answer arrives as a message.
    pub fn request(&mut self, method: &str, params: Value) -> anyhow::Result<u64> {
        self.next = self.next.max(ASKED - 1) + 1;
        self.send(&json!({"jsonrpc": "2.0", "id": self.next, "method": method, "params": params}))?;
        Ok(self.next)
    }

    /// Send a request and wait for its answer. Only while the session opens.
    pub fn ask(&mut self, method: &str, params: Value, limit: Duration) -> anyhow::Result<Value> {
        self.next += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": self.next, "method": method, "params": params}))?;
        let mut answer = self.answers.recv_timeout(limit)
            .map_err(|_| anyhow::anyhow!("{} gave no answer to {method}", self.name))?;
        if let Some(error) = answer.get("error") {
            let detail = error["data"]["message"].as_str().or(error["message"].as_str()).unwrap_or("no reason given");
            bail!("{}: {detail}", self.name);
        }
        Ok(answer["result"].take())
    }

    /// Note the processes the server runs, while their parents still name them.
    pub fn track_helpers(&mut self) {
        self.helpers = descendants(self.child.id());
    }

    /// Close the session and end the server and what it started, in bounded time.
    pub fn shut_down(mut self, session: &str) {
        let _ = self.notify_close(session);
        self.stdin = None;
        let deadline = Instant::now() + GRACE;
        while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        if self.helpers.is_empty() {
            return;
        }
        // The number may name another process by now, so its command has to match too.
        let own = std::path::Path::new(&self.name).file_name().unwrap_or_default().to_string_lossy().into_owned();
        for (pid, _, command) in processes() {
            if self.helpers.contains(&pid) && command.split_whitespace().next().is_some_and(|program| program.ends_with(&own)) {
                // SAFETY: signals one process this client's server started.
                unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
            }
        }
    }

    fn notify_close(&mut self, session: &str) -> anyhow::Result<u64> {
        self.request("session/close", json!({"sessionId": session}))
    }
}

/// Requests made with [`Client::ask`] stay below this id.
const ASKED: u64 = 1000;

/// Run a command in this process's own group, which is the pane's, so that a
/// forced end of the pane takes it and everything it starts. At `limit`, or once
/// `cancelled`, only its own process tree is killed, and the status is `None`.
pub(super) fn run_in_pane(command: &mut Command, limit: Duration, cancelled: impl Fn() -> bool) -> std::io::Result<(Option<ExitStatus>, String)> {
    let mut output = tempfile::tempfile()?;
    let mut child = command.stdout(output.try_clone()?).stderr(Stdio::null()).spawn()?;
    let deadline = Instant::now() + limit;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if cancelled() || Instant::now() >= deadline {
            kill_tree(&mut child);
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut written = Vec::new();
    output.rewind()?;
    output.read_to_end(&mut written)?;
    Ok((status, String::from_utf8_lossy(&written).into_owned()))
}

/// A stopped parent neither starts nor reaps a child, so the tree holds still
/// and its numbers stay its own until all of it is killed.
fn kill_tree(child: &mut Child) {
    // SAFETY: an unreaped child, and children of stopped parents.
    let signal = |pid: u32, signal| unsafe { libc::kill(pid as libc::pid_t, signal) };
    let mut tree = vec![child.id()];
    signal(child.id(), libc::SIGSTOP);
    loop {
        let found = descendants(child.id());
        let fresh: Vec<u32> = found.into_iter().filter(|pid| !tree.contains(pid)).collect();
        if fresh.is_empty() {
            break;
        }
        fresh.iter().for_each(|pid| { signal(*pid, libc::SIGSTOP); });
        tree.extend(fresh);
    }
    tree.iter().for_each(|pid| { signal(*pid, libc::SIGKILL); });
    let _ = child.wait();
}

fn descendants(root: u32) -> Vec<u32> {
    let table = processes();
    let mut found = vec![root];
    let mut at = 0;
    while let Some(&parent) = found.get(at) {
        found.extend(table.iter().filter(|(_, ppid, _)| *ppid == parent).map(|(pid, _, _)| *pid));
        at += 1;
    }
    found.split_off(1)
}

/// Every process as (pid, parent, command line).
fn processes() -> Vec<(u32, u32, String)> {
    let limit = Duration::from_millis(500);
    let mut ps = Command::new("ps");
    ps.args(["-A", "-o", "pid=,ppid=,args="]);
    let Ok(output) = run_command(&mut ps, Deadline::after(limit), limit) else { return Vec::new() };
    String::from_utf8_lossy(&output.stdout).lines().filter_map(|line| {
        let (pid, rest) = line.trim_start().split_once(' ')?;
        let (parent, command) = rest.trim_start().split_once(' ')?;
        Some((pid.parse().ok()?, parent.parse().ok()?, command.trim().to_owned()))
    }).collect()
}
