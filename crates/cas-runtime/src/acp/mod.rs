//! The process inside an ACP pane: owns one Agent Client Protocol server over
//! stdio, takes prompts from the pane's keys and shows the conversation in it.
//!
//! What each harness does differently is its `cas_mux::transport::AcpAdapter`.

mod client;
mod composer;
mod screen;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use cas_mux::transport::AcpAdapter;
use serde_json::{Value, json};

use crate::bounded_process::Command;
use client::{Client, Wire, run_in_pane};
use composer::{Composer, Key};
use screen::Screen;

const TICK: Duration = Duration::from_millis(100);
/// Opening a session loads the harness's settings and MCP servers.
const OPEN_TIMEOUT: Duration = Duration::from_secs(90);
/// The same bound the hooks give the guard.
const GUARD_TIMEOUT: Duration = Duration::from_secs(120);
const SHELL_TIMEOUT: Duration = Duration::from_secs(600);
/// A server that keeps dying is not restarted for ever.
const MAX_RESTARTS: u32 = 3;
/// Updates outside any prompt carry no end, so quiet ends them.
const QUIET: Duration = Duration::from_secs(2);

pub struct HostOptions {
    pub harness: cas_mux::SupervisorCli,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub prompt: Option<String>,
    pub command: Vec<String>,
}

enum Event {
    Input(Vec<u8>),
    InputClosed,
    /// A line from the server started as this generation.
    Wire(u32, Wire),
    /// The guard's ruling on a permission request.
    Ruled { generation: u32, session: Value, request: Value, options: Value, refusal: Option<String> },
    Shell { command: String, output: String },
}

/// At the capped delay this covers the full guard timeout.
const MAX_PROMPT_RETRIES: u32 = 32;

struct Prompt {
    text: String,
    order: u64,
    retries: u32,
}

fn transient_prompt_refusal(reason: &str) -> bool {
    let reason = reason.to_ascii_lowercase();
    ["active acp prompt", "waiting for a permission or question answer", "running prompt is being cancelled",
     "session is busy", "another prompt is in progress"].iter().any(|refusal| reason.contains(refusal))
}

enum Call {
    Prompt(Prompt),
    Steer(Prompt),
    Model(String),
    NewSession,
    /// The chosen model, set on a new session.
    Opened,
    Other,
}

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn stop(_signal: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

/// The pane's terminal in raw mode until this is dropped.
struct RawMode(Option<libc::termios>);

impl RawMode {
    fn enter() -> Self {
        // SAFETY: plain POSIX terminal calls on this process's own stdin.
        unsafe {
            let mut saved = std::mem::zeroed::<libc::termios>();
            if libc::tcgetattr(0, &mut saved) != 0 {
                return Self(None);
            }
            let mut raw = saved;
            libc::cfmakeraw(&mut raw);
            libc::tcsetattr(0, libc::TCSANOW, &raw);
            Self(Some(saved))
        }
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        if let Some(saved) = &self.0 {
            // SAFETY: restores the settings read in `enter`.
            unsafe { libc::tcsetattr(0, libc::TCSANOW, saved) };
        }
    }
}

pub fn run(options: HostOptions) -> anyhow::Result<()> {
    let adapter = cas_mux::transport::adapter(options.harness).context("this harness has no ACP adapter")?;
    let handler = stop as extern "C" fn(libc::c_int) as libc::sighandler_t;
    // SAFETY: the handler only stores to an atomic.
    unsafe {
        for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
            libc::signal(signal, handler);
        }
    }
    let _raw = RawMode::enter();
    let (events, inbox) = channel();
    let input = events.clone();
    std::thread::spawn(move || {
        let mut buffer = [0u8; 16 * 1024];
        while let Ok(read @ 1..) = std::io::stdin().read(&mut buffer) {
            if input.send(Event::Input(buffer[..read].to_vec())).is_err() {
                return;
            }
        }
        let _ = input.send(Event::InputClosed);
    });
    let prompt = options.prompt.clone();
    let mut host = Host::new(adapter, options, std::env::current_dir()?, Box::new(std::io::stdout()), events);
    let result = host.open_launch_session().and_then(|()| {
        if let Some(prompt) = prompt {
            host.prompt(quoted(prompt))?;
        }
        host.serve(&inbox)
    });
    host.shut_down();
    if let Err(error) = &result {
        host.screen.line(&format!("✗ {error:#}"));
    }
    host.screen.close();
    result
}

/// A retry belongs to the session that refused it. A failed Clear keeps this
/// whole queue, a successful one replaces it before releasing the held keys.
#[derive(Default)]
struct Conversation {
    id: String,
    queued: VecDeque<String>,
    // Refused prompts precede new input, in send order even when replies arrive out of order.
    refused: BTreeMap<u64, Prompt>,
    sent: u64,
    retry_at: Option<Instant>,
    offered: Option<HashSet<String>>,
}

impl Conversation {
    fn has_pending(&self) -> bool {
        !self.refused.is_empty() || !self.queued.is_empty()
    }
}

struct Host {
    adapter: &'static dyn AcpAdapter,
    cwd: PathBuf,
    model: Option<String>,
    command: Vec<String>,
    screen: Screen,
    composer: Composer,
    typed_at: Instant,
    events: Sender<Event>,
    client: Option<Client>,
    supports_steering: bool,
    generation: u32,
    restarts: u32,
    session: Conversation,
    effort: Option<String>,
    /// Conversations `/clear` ended. What they still send is not this one's.
    closed: HashSet<String>,
    /// `/clear` waits for the prompts sent before it.
    clearing: bool,
    /// Since when a new session is opening.
    opening: Option<Instant>,
    /// Input meant for the conversation `/clear` opens. Never sent to the old one.
    held: Vec<Key>,
    /// How often a cancel came. Each `!` line stops at the first one after its start.
    cancels: Arc<AtomicU32>,
    exiting: bool,
    calls: HashMap<u64, Call>,
    /// Calls refused over ACP. Such a refusal ends the turn without telling the model why.
    refusals: Vec<String>,
    /// The model wrote text since the last refusal.
    answered: bool,
    /// When the server last reported work, and whether that left the model at rest.
    last_update: Option<(Instant, bool)>,
}

impl Host {
    fn new(adapter: &'static dyn AcpAdapter, options: HostOptions, cwd: PathBuf, out: Box<dyn Write + Send>, events: Sender<Event>) -> Self {
        Self {
            adapter,
            cwd,
            model: options.model,
            command: options.command,
            screen: Screen::new(adapter, out),
            composer: Composer::default(),
            typed_at: Instant::now(),
            events,
            client: None,
            supports_steering: false,
            generation: 0,
            restarts: 0,
            session: Conversation::default(),
            effort: options.effort,
            closed: HashSet::new(),
            clearing: false,
            opening: None,
            held: Vec::new(),
            cancels: Arc::default(),
            exiting: false,
            calls: HashMap::new(),
            refusals: Vec::new(),
            answered: false,
            last_update: None,
        }
    }

    fn new_conversation(&mut self, id: &str) -> anyhow::Result<()> {
        self.adapter.session_opened(id)?;
        if self.session.has_pending() {
            self.screen.line("Clear cancelled pending retries from the previous conversation.");
        }
        self.session = Conversation { id: id.to_owned(), ..Conversation::default() };
        Ok(())
    }

    fn open_launch_session(&mut self) -> anyhow::Result<()> {
        let resume = (self.adapter.cli() == cas_mux::SupervisorCli::OpenCode)
            .then(|| std::env::var("CAS_OPENCODE_RESUME_SESSION_ID").ok())
            .flatten().filter(|id| !id.is_empty());
        self.open(resume)
    }

    /// Start the server and open a session, or `resume` an earlier one.
    fn open(&mut self, resume: Option<String>) -> anyhow::Result<()> {
        self.generation += 1;
        let (generation, events) = (self.generation, self.events.clone());
        let mut client = Client::start(&self.command, move |wire| events.send(Event::Wire(generation, wire)).is_ok())?;
        let initialized = client.ask("initialize", json!({
            "protocolVersion": 1,
            "clientCapabilities": {"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false},
            "clientInfo": {"name": "cassy", "version": cas_types::CAS_VERSION},
        }), OPEN_TIMEOUT).context("the ACP server did not start")?;
        self.supports_steering = initialized["_meta"]["steering"]["supported"] == true;
        let mut params = json!({"cwd": self.cwd, "mcpServers": []});
        match resume {
            Some(session) => {
                params["sessionId"] = session.as_str().into();
                client.ask("session/resume", params, OPEN_TIMEOUT).context("the session did not resume")?;
                self.adapter.session_opened(&session)?;
                self.session.id = session;
                self.session.offered = None;
            }
            None => {
                let opened = client.ask("session/new", params, OPEN_TIMEOUT).context("no session opened")?;
                if let Some(effort) = self.effort.take() {
                    self.model = Some(self.adapter.default_model_with_effort(&opened, &effort).map_err(anyhow::Error::msg)?);
                }
                self.new_conversation(opened["sessionId"].as_str().context("the server named no session")?)?;
            }
        }
        if let Some(model) = &self.model {
            client.ask("session/set_model", json!({"sessionId": self.session.id, "modelId": model}), OPEN_TIMEOUT)
                .with_context(|| format!("model {model} was refused"))?;
        }
        client.track_helpers();
        self.client = Some(client);
        self.draw();
        Ok(())
    }

    fn serve(&mut self, inbox: &Receiver<Event>) -> anyhow::Result<()> {
        loop {
            if self.exiting || STOP.load(Ordering::Relaxed) {
                return Ok(());
            }
            if self.opening.is_some_and(|since| since.elapsed() >= OPEN_TIMEOUT) {
                self.reopen()?;
            }
            // By the keys' own clock: a model that is writing leaves no quiet tick.
            if self.typed_at.elapsed() >= TICK {
                let keys = self.composer.rest();
                self.keys(keys)?;
            }
            self.retry_due(Instant::now())?;
            let event = match inbox.recv_timeout(TICK) {
                Ok(event) => event,
                Err(RecvTimeoutError::Timeout) => {
                    self.draw();
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            };
            match event {
                Event::Input(bytes) => {
                    self.typed_at = Instant::now();
                    let keys = self.composer.feed(&bytes);
                    self.keys(keys)?;
                }
                Event::InputClosed => return Ok(()),
                Event::Wire(generation, _) if generation != self.generation => {}
                Event::Wire(_, Wire::Message(message)) => self.message(message)?,
                Event::Wire(_, Wire::Closed) => self.reopen()?,
                Event::Ruled { generation, session, request, options, refusal } if generation == self.generation => {
                    self.rule(&session, request, &options, refusal)?;
                }
                Event::Ruled { .. } => {}
                Event::Shell { command, output } => {
                    let at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
                    self.adapter.shell_finished(&at, &command, &output)?;
                    self.screen.line(&format!("● ! {command}"));
                    for line in output.lines() {
                        self.screen.line(&format!("  ⎿  {line}"));
                    }
                    self.screen.line("");
                }
            }
            self.draw();
        }
    }

    fn client(&mut self) -> anyhow::Result<&mut Client> {
        self.client.as_mut().context("the ACP server is not running")
    }

    fn call(&mut self, method: &str, params: Value, call: Call) -> anyhow::Result<()> {
        let id = self.client()?.request(method, params)?;
        self.calls.insert(id, call);
        Ok(())
    }

    fn prompting(&self) -> bool {
        self.calls.values().any(|call| matches!(call, Call::Prompt(_)))
    }

    fn steering(&self) -> bool {
        self.calls.values().any(|call| matches!(call, Call::Steer(_)))
    }

    /// Whether the model is working, as opposed to waiting for a background task.
    fn busy(&self) -> bool {
        self.opening.is_some() || match self.last_update {
            Some((at, at_rest)) if at.elapsed() >= QUIET => self.prompting() && !at_rest,
            Some(_) => true,
            None => self.prompting(),
        }
    }

    fn draw(&mut self) {
        let busy = self.busy();
        self.screen.composer(self.composer.draft(), busy);
    }

    fn keys(&mut self, keys: Vec<Key>) -> anyhow::Result<()> {
        for key in keys {
            match key {
                Key::Text(text) => self.prompt(quoted(text))?,
                Key::Command(line) => self.command(line)?,
                Key::Cancel => self.cancel()?,
            }
        }
        Ok(())
    }

    fn prompt(&mut self, text: String) -> anyhow::Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        if self.clearing || self.opening.is_some() {
            self.held.push(Key::Text(text));
            return Ok(());
        }
        self.session.queued.push_back(text);
        self.next_prompt()
    }

    fn supports_command(&self, name: &str) -> bool {
        match &self.session.offered {
            Some(offered) => offered.contains(name),
            None => self.adapter.startup_commands().contains(&name),
        }
    }

    /// Run a typed line. One that nothing here can do is refused, never sent to the model.
    fn command(&mut self, line: String) -> anyhow::Result<()> {
        if let Some(command) = line.strip_prefix('!') {
            return self.shell(command.trim().to_owned());
        }
        let (name, argument) = line.split_once(char::is_whitespace).unwrap_or((&line, ""));
        if matches!(name, "/exit" | "/quit") {
            self.exiting = true;
            return Ok(());
        }
        if self.clearing || self.opening.is_some() {
            self.held.push(Key::Command(line));
            return Ok(());
        }
        match name {
            "/clear" | "/new" => {
                if !self.session.has_pending() && !self.steering() {
                    return self.clear();
                }
                self.clearing = true;
                self.screen.line("The new conversation opens after the messages already waiting.");
                Ok(())
            }
            "/model" if !argument.trim().is_empty() => {
                let params = json!({"sessionId": self.session.id, "modelId": argument.trim()});
                self.call("session/set_model", params, Call::Model(argument.trim().to_owned()))
            }
            _ if name[1..].contains('/') || self.supports_command(&name[1..]) => self.prompt(line),
            _ => {
                self.screen.line(&format!("✗ {name} is not available over ACP. Nothing was sent."));
                Ok(())
            }
        }
    }

    fn retry_due(&mut self, now: Instant) -> anyhow::Result<()> {
        if self.session.retry_at.is_some_and(|at| at <= now) {
            self.session.retry_at = None;
            self.next_prompt()?;
        }
        Ok(())
    }

    fn next_prompt(&mut self) -> anyhow::Result<()> {
        // Wait for a steering acknowledgement before later input can overtake a refusal.
        if self.steering() {
            return Ok(());
        }
        while self.session.has_pending() && self.opening.is_none() && self.session.retry_at.is_none() {
            let steer = !self.adapter.prompts_during_turn() && self.prompting();
            // Refused messages and executable slash commands need an ordinary prompt.
            if steer && (!self.supports_steering || !self.session.refused.is_empty()
                || self.session.queued.front().is_some_and(|text| text.starts_with('/'))) {
                break;
            }
            let prompt = if let Some((_, refused)) = self.session.refused.pop_first() {
                refused
            } else {
                // Batch fresh input for single-turn servers. Slash commands start their own prompt.
                let together = if self.adapter.prompts_during_turn() { 1 } else {
                    self.session.queued.iter().position(|text| text.starts_with('/')).unwrap_or(self.session.queued.len()).max(1)
                };
                let text = self.session.queued.drain(..together).collect::<Vec<_>>().join("\n\n");
                self.screen.line("");
                for line in text.lines() {
                    self.screen.line(&format!("│ {line}"));
                }
                self.screen.line("");
                self.session.sent += 1;
                Prompt { text, order: self.session.sent, retries: 0 }
            };
            let params = json!({"sessionId": self.session.id, "prompt": [{"type": "text", "text": prompt.text}]});
            if steer {
                return self.call("_session/steering", params, Call::Steer(prompt));
            }
            self.last_update = None;
            self.call("session/prompt", params, Call::Prompt(prompt))?;
            if !self.adapter.prompts_during_turn() {
                break;
            }
        }
        if self.clearing && !self.session.has_pending() && !self.prompting() {
            self.clear()?;
        }
        Ok(())
    }

    fn clear(&mut self) -> anyhow::Result<()> {
        self.clearing = false;
        self.opening = Some(Instant::now());
        let params = json!({"cwd": self.cwd, "mcpServers": []});
        self.call("session/new", params, Call::NewSession)
    }

    fn cancel(&mut self) -> anyhow::Result<()> {
        let session = self.session.id.clone();
        self.refusals.clear();
        self.cancels.fetch_add(1, Ordering::Relaxed);
        self.client()?.notify("session/cancel", json!({"sessionId": session}))
    }

    fn shell(&mut self, command: String) -> anyhow::Result<()> {
        if command.is_empty() {
            return Ok(());
        }
        let mut shell = Command::new("sh");
        shell.args(["-c", "exec 2>&1; eval \"$1\"", "sh", &command]).current_dir(&self.cwd).stdin(Stdio::null());
        let (events, cancels, before) = (self.events.clone(), self.cancels.clone(), self.cancels.load(Ordering::Relaxed));
        std::thread::spawn(move || {
            let output = match run_in_pane(&mut shell, SHELL_TIMEOUT, || cancels.load(Ordering::Relaxed) != before) {
                Ok((Some(_), output)) => output,
                Ok((None, output)) => output + "\nThe command was stopped before it finished.",
                Err(error) => format!("The command did not run: {error}"),
            };
            let _ = events.send(Event::Shell { command, output });
        });
        Ok(())
    }

    fn message(&mut self, mut message: Value) -> anyhow::Result<()> {
        let id = message.get("id").cloned();
        let ended = message["params"]["sessionId"].as_str().is_some_and(|session| self.closed.contains(session));
        match (message["method"].as_str(), id) {
            (Some("session/update"), _) if ended => {}
            (Some("session/update"), _) => {
                let update = message["params"]["update"].take();
                self.update(&update);
            }
            (Some("session/request_permission"), Some(request)) => self.judge(request, message["params"].take()),
            (Some(_), Some(request)) => {
                let error = json!({"code": -32601, "message": "Cassy does not offer this method"});
                self.client()?.send(&json!({"jsonrpc": "2.0", "id": request, "error": error}))?;
            }
            (None, Some(id)) => {
                if let Some(call) = id.as_u64().and_then(|id| self.calls.remove(&id)) {
                    self.finished(call, &message)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn update(&mut self, update: &Value) {
        let at_rest = match update["sessionUpdate"].as_str() {
            Some("agent_message_chunk") => {
                let text = update["content"]["text"].as_str().unwrap_or_default();
                self.answered |= !text.trim().is_empty();
                self.screen.stream(text, &update["messageId"]);
                true
            }
            Some("tool_call") => {
                let title = update["title"].as_str().or(update["name"].as_str()).unwrap_or("tool");
                self.screen.line(&format!("● {title}"));
                false
            }
            Some("available_commands_update") => {
                self.session.offered = Some(update["availableCommands"].as_array().into_iter().flatten()
                    .filter_map(|command| Some(command["name"].as_str()?.trim_start_matches('/').to_owned())).collect());
                return;
            }
            Some("agent_thought_chunk" | "tool_call_update") => false,
            // Spend is reported after each step and says nothing about the next one.
            Some("usage_update") if self.last_update.is_some() => return,
            _ => return,
        };
        self.last_update = Some((Instant::now(), at_rest));
    }

    fn finished(&mut self, call: Call, message: &Value) -> anyhow::Result<()> {
        let error = message["error"]["message"].as_str();
        match call {
            Call::Steer(prompt) => {
                if message.get("error").is_some() || message["result"]["outcome"] != "injected" {
                    let reason = message["error"]["data"]["message"].as_str().or(error)
                        .or(message["result"]["reason"].as_str()).unwrap_or("no injection confirmed");
                    self.screen.line(&format!("ACP steering deferred ({reason}). Queued for the next turn."));
                    self.session.refused.insert(prompt.order, prompt);
                }
                self.next_prompt()
            }
            Call::Prompt(mut prompt) => {
                if let Some(failure) = message.get("error") {
                    let detail = failure["data"]["message"].as_str().or(failure["data"].as_str());
                    if [detail, error].into_iter().flatten().any(transient_prompt_refusal) && prompt.retries < MAX_PROMPT_RETRIES {
                        prompt.retries += 1;
                        self.session.retry_at = Some(Instant::now() + Duration::from_secs(u64::from(prompt.retries.min(5))));
                        self.session.refused.insert(prompt.order, prompt);
                        return Ok(());
                    }
                    let reason = detail.or(error).unwrap_or("unknown ACP error");
                    self.screen.line(&format!("✗ ACP prompt failed (attempt {}): {reason}", prompt.retries + 1));
                    for line in prompt.text.lines() {
                        self.screen.line(&format!("│ {line}"));
                    }
                } else {
                    self.screen.end_stream();
                }
                if self.prompting() {
                    return Ok(());
                }
                self.last_update = None;
                let refusals = std::mem::take(&mut self.refusals);
                if !refusals.is_empty() && !self.answered {
                    self.session.queued.push_front(format!(
                        "[system-reminder] Cassy refused a tool call and nothing ran: {}\nContinue the task without it.",
                        refusals.join("\n")
                    ));
                }
                self.next_prompt()
            }
            Call::Model(name) => {
                if error.is_some() {
                    self.screen.line(&format!("Invalid model \"{name}\""));
                } else {
                    self.screen.line(&format!("Model set to {name}"));
                    self.model = Some(name);
                }
                Ok(())
            }
            Call::NewSession => {
                let Some(session) = message["result"]["sessionId"].as_str() else {
                    self.screen.line(&format!("✗ No new conversation: {}", error.unwrap_or("the server named no session")));
                    for waiting in &self.held {
                        if let Key::Text(text) | Key::Command(text) = waiting {
                            self.screen.line(&format!("✗ Not sent: {text}"));
                        }
                    }
                    if !self.held.is_empty() {
                        self.screen.line("This is still the earlier conversation. /clear tries again and then sends them.");
                    }
                    self.opening = None;
                    return self.next_prompt();
                };
                let old = self.session.id.clone();
                if self.prompting() {
                    self.client()?.notify("session/cancel", json!({"sessionId": old}))?;
                }
                self.call("session/close", json!({"sessionId": old}), Call::Other)?;
                self.closed.insert(old);
                self.calls.retain(|_, call| !matches!(call, Call::Prompt(_)));
                self.refusals.clear();
                self.last_update = None;
                self.screen.clear();
                self.new_conversation(session)?;
                match self.model.clone() {
                    Some(model) => self.call("session/set_model", json!({"sessionId": self.session.id, "modelId": model}), Call::Opened),
                    None => self.opened(),
                }
            }
            Call::Opened => {
                if let Some(error) = error {
                    self.screen.line(&format!("✗ The model was not set: {error}"));
                }
                self.opened()
            }
            Call::Other => Ok(()),
        }
    }

    /// Ask the guard the harness's own hook asks, off this thread.
    fn judge(&self, request: Value, params: Value) {
        let (adapter, cwd, events, generation) = (self.adapter, self.cwd.clone(), self.events.clone(), self.generation);
        std::thread::spawn(move || {
            let session = params["sessionId"].as_str().unwrap_or_default();
            let refusal = ask_guard(adapter, session, &cwd, &params["toolCall"]).unwrap_or_else(|error| {
                Some(format!("CASSY GUARD UNAVAILABLE: `cas hook PreToolUse` {error:#}. Retry it; if it keeps failing, tell the supervisor or the operator. [H-01]"))
            });
            let _ = events.send(Event::Ruled { generation, session: params["sessionId"].clone(), request, options: params["options"].clone(), refusal });
        });
    }

    fn rule(&mut self, session: &Value, request: Value, options: &Value, refusal: Option<String>) -> anyhow::Result<()> {
        if session.as_str().is_some_and(|session| self.closed.contains(session)) {
            return self.client()?.send(&json!({"jsonrpc": "2.0", "id": request, "result": {"outcome": {"outcome": "cancelled"}}}));
        }
        let wanted = if refusal.is_some() { "reject_once" } else { "allow_once" };
        let option = options.as_array().into_iter().flatten()
            .find(|option| option["kind"] == wanted).map(|option| option["optionId"].clone());
        let outcome = match option {
            Some(option) => json!({"outcome": "selected", "optionId": option}),
            None => json!({"outcome": "cancelled"}),
        };
        if let Some(refusal) = refusal {
            self.screen.line(&format!("✗ {refusal}"));
            self.refusals.push(refusal);
            self.answered = false;
        }
        self.client()?.send(&json!({"jsonrpc": "2.0", "id": request, "result": {"outcome": outcome}}))
    }

    /// The server died under a live pane: continue the same conversation in a new one.
    fn reopen(&mut self) -> anyhow::Result<()> {
        if let Some(client) = self.client.take() {
            client.shut_down(&self.session.id);
        }
        // A pane being stopped signals its whole process group, the server included.
        if STOP.load(Ordering::Relaxed) {
            return Ok(());
        }
        if self.restarts >= MAX_RESTARTS {
            bail!("the ACP server stopped {} times", self.restarts + 1);
        }
        self.restarts += 1;
        // A `/clear` that was under way still gets its new conversation.
        let fresh = self.opening.is_some();
        let interrupted = self.prompting() && !fresh;
        for (_, call) in self.calls.drain() {
            if let Call::Steer(prompt) = call {
                self.session.refused.insert(prompt.order, prompt);
            }
        }
        self.refusals.clear();
        self.last_update = None;
        self.screen.line(if fresh { "The ACP server stopped. Opening a new conversation." } else { "The ACP server stopped. Resuming the conversation." });
        self.open((!fresh).then(|| self.session.id.clone()))?;
        if interrupted {
            self.session.queued.push_front("[system-reminder] The agent process restarted in the middle of this turn. Check what already ran, then continue.".into());
        }
        if fresh { self.opened() } else { self.next_prompt() }
    }

    /// The new conversation can take prompts: send what waited for it.
    fn opened(&mut self) -> anyhow::Result<()> {
        self.opening = None;
        self.screen.line("● New conversation");
        self.next_prompt()?;
        let held = std::mem::take(&mut self.held);
        self.keys(held)
    }

    /// End the server. What else runs here belongs to the pane, and ends with it.
    fn shut_down(&mut self) {
        if let Some(client) = self.client.take() {
            client.shut_down(&self.session.id);
        }
    }
}

/// A server runs any prompt that opens with one of its commands, and which those
/// are can change, so text that opens with a slash always gets a line in front.
fn quoted(text: String) -> String {
    if text.trim_start().starts_with('/') { format!("Message:\n{text}") } else { text }
}

fn ask_guard(adapter: &dyn AcpAdapter, session: &str, cwd: &Path, call: &Value) -> anyhow::Result<Option<String>> {
    let mut input = tempfile::tempfile()?;
    input.write_all(adapter.guard_input(session, cwd, call).to_string().as_bytes())?;
    input.rewind()?;
    let mut guard = Command::new("cas");
    guard.args(["hook", "PreToolUse"]).current_dir(cwd).env("CAS_HOOK_HARNESS", adapter.cli().backend().name()).stdin(input);
    let (status, answer) = run_in_pane(&mut guard, GUARD_TIMEOUT, || false)?;
    let status = status.context("did not answer in time")?;
    if !status.success() {
        bail!("failed with {status}");
    }
    let answer = serde_json::from_str(&answer).context("gave an unreadable answer")?;
    adapter.guard_refusal(&answer).map_err(anyhow::Error::msg)
}

#[cfg(test)]
mod tests;
