//! Stable client transport; only the private backend is replaced on an update.
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::time::{Instant, timeout};

const FRAME_LIMIT: usize = 8 * 1024 * 1024;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(45);
const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

type Reader = Box<dyn AsyncRead + Unpin + Send>;
type Writer = Box<dyn AsyncWrite + Unpin + Send>;

struct Backend {
    input: Writer,
    output: Reader,
    control_input: Writer,
    control_output: Reader,
    child: Option<tokio::process::Child>,
    image: Option<crate::socket::ExeIdentity>,
    retry_after_drain: Option<tokio::sync::oneshot::Sender<()>>,
}

#[derive(Debug)]
enum Event {
    Serving { version: String, pid: Option<u32>, image: Option<crate::socket::ExeIdentity> },
    Prepared,
    Deferred(String),
}

async fn relay<R, W>(
    input: R,
    mut output: W,
    backend: Backend,
    mut updates: mpsc::Receiver<Backend>,
    events: mpsc::Sender<Event>,
) -> Result<()>
where
    R: AsyncRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send,
{
    let mut input = Frames::new(input);
    let initialize = loop {
        let Some(frame) = input.read().await? else { return Ok(()) };
        match super::pre_initialize_guard::classify_pre_initialize(&frame) {
            super::pre_initialize_guard::PreInitialize::Drop => continue,
            super::pre_initialize_guard::PreInitialize::Reply(reply) => {
                write(&mut output, &reply).await?;
            }
            super::pre_initialize_guard::PreInitialize::Passthrough => break frame,
        }
    };
    let initialize: Value = serde_json::from_slice(&initialize)?;
    let mut serving = timeout(STARTUP_TIMEOUT, Connection::prepare(backend, &initialize)).await??;
    timeout(STARTUP_TIMEOUT, serving.activate()).await??;
    write_json(&mut output, &json!({"jsonrpc":"2.0", "id":initialize["id"], "result":serving.info})).await?;
    let _ = events.send(serving.event()).await;
    let mut initialized = false;
    let mut pending = Pending::default();
    let mut preparing: Option<tokio::task::JoinHandle<Result<Connection>>> = None;
    let mut prepared: Option<(Connection, Instant)> = None;
    let mut updates_open = true;

    loop {
        // Private probes can encounter real notifications/requests. They stay
        // in order and are forwarded before another attempt at the boundary.
        while let Some(frame) = serving.buffered.pop_front() {
            pending.server(&frame)?;
            write(&mut output, &frame).await?;
        }
        if prepared.as_ref().is_some_and(|(_, deadline)| Instant::now() >= *deadline) {
            if let Some((mut candidate, _)) = prepared.take()
                && let Some(retry) = candidate.retry_after_drain.take()
            {
                let _ = retry.send(());
            }
            let _ = events.send(Event::Deferred("drain timed out; old backend is still serving".into())).await;
        }
        if initialized && prepared.is_some() && pending.is_empty() && input.bytes.is_empty() {
            match input.try_read().await {
                std::task::Poll::Ready(Ok(Some(frame))) => {
                    pending.client(&frame)?;
                    write(&mut serving.input, &frame).await?;
                    continue;
                }
                std::task::Poll::Ready(Err(error)) => return Err(error),
                std::task::Poll::Ready(Ok(None)) => return Ok(()),
                std::task::Poll::Pending => {}
            }
        }
        if initialized && prepared.is_some() && pending.is_empty()
            && input.bytes.is_empty() && serving.output.bytes.is_empty()
        {
            let mut candidate = prepared.take().unwrap().0;
            let switch = async {
                // The ping orders earlier notifications ahead of the backend's
                // idle acknowledgement, which also waits for their handlers.
                serving.rpc("ping", None).await?;
                serving.control("idle").await?;
                serving.collect_ready().await?;
                if !serving.buffered.is_empty() || !serving.output.bytes.is_empty() {
                    bail!("backend produced more protocol work at the drain boundary");
                }
                candidate.activate().await?;
                serving.collect_ready().await?;
                if !serving.buffered.is_empty() || !serving.output.bytes.is_empty() {
                    bail!("old backend became busy before switch confirmation");
                }
                Ok::<_, anyhow::Error>(())
            };
            match timeout(STARTUP_TIMEOUT, switch).await {
                Ok(Ok(())) => {
                    // No client request is sent to the candidate until its
                    // activation and private ping have both succeeded. Nothing
                    // mutating is ever retried on either child.
                    let mut old = std::mem::replace(&mut serving, candidate);
                    let notify_tools = old.tools != serving.tools
                        && serving.supports_tools_list_changed();
                    let notified = if notify_tools {
                        write_json(
                            &mut output,
                            &json!({"jsonrpc":"2.0", "method":"notifications/tools/list_changed"}),
                        )
                        .await
                    } else {
                        Ok(())
                    };
                    let _ = events.send(serving.event()).await;
                    let _ = timeout(DRAIN_TIMEOUT, old.control("retire")).await;
                    old.stop().await;
                    notified?;
                }
                result => {
                    candidate.stop().await;
                    let _ = timeout(DRAIN_TIMEOUT, serving.control("resume")).await;
                    let reason = match result {
                        Ok(Err(error)) => error.to_string(),
                        Err(_) => "activation/drain timed out".into(),
                        Ok(Ok(())) => unreachable!(),
                    };
                    let _ = events.send(Event::Deferred(reason)).await;
                }
            }
            continue;
        }

        let drain_deadline = prepared.as_ref().map(|(_, deadline)| *deadline)
            .unwrap_or_else(|| Instant::now() + DRAIN_TIMEOUT);
        tokio::select! {
            frame = input.read() => {
                let Some(frame) = frame? else {
                    serving.input.shutdown().await?;
                    if let Some(child) = serving.child.as_mut() {
                        if timeout(Duration::from_secs(10), child.wait()).await.is_err() {
                            let _ = child.kill().await;
                        }
                    }
                    return Ok(());
                };
                let message: Value = serde_json::from_slice(&frame)?;
                if !initialized && message["method"] == "notifications/initialized" {
                    // Each backend already got its own private initialized
                    // notification. Never initialize the external client twice.
                    initialized = true;
                    continue;
                }
                pending.client(&frame)?;
                write(&mut serving.input, &frame).await?;
            }
            frame = serving.read_public() => {
                let Some(frame) = frame? else { bail!("serving MCP backend closed") };
                pending.server(&frame)?;
                write(&mut output, &frame).await?;
            }
            backend = updates.recv(), if updates_open && preparing.is_none() && prepared.is_none() => {
                if let Some(backend) = backend {
                    let initialize = initialize.clone();
                    preparing = Some(tokio::spawn(async move {
                        timeout(STARTUP_TIMEOUT, Connection::prepare(backend, &initialize))
                            .await.context("candidate initialization timed out")?
                    }));
                } else { updates_open = false; }
            }
            result = async { preparing.as_mut().unwrap().await }, if preparing.is_some() => {
                preparing.take();
                match result {
                    Ok(Ok(mut candidate)) => match serving.incompatibility(&candidate) {
                        None => {
                            prepared = Some((candidate, Instant::now() + DRAIN_TIMEOUT));
                            let _ = events.send(Event::Prepared).await;
                        }
                        Some(reason) => {
                            candidate.stop().await;
                            let _ = events.send(Event::Deferred(reason)).await;
                        }
                    },
                    result => {
                        let reason = match result {
                            Ok(Err(error)) => error.to_string(),
                            Err(error) => error.to_string(),
                            _ => unreachable!(),
                        };
                        let _ = events.send(Event::Deferred(reason)).await;
                    }
                }
            }
            () = tokio::time::sleep_until(drain_deadline), if prepared.is_some() => {}
        }
    }
}

struct Frames<R> { reader: R, bytes: Vec<u8> }

impl<R: AsyncRead + Unpin> Frames<R> {
    fn new(reader: R) -> Self { Self { reader, bytes: Vec::new() } }

    // Cancellation retains partial bytes in this object, including read-ahead.
    async fn read(&mut self) -> Result<Option<Vec<u8>>> {
        loop {
            if let Some(end) = self.bytes.iter().position(|byte| *byte == b'\n') {
                return Ok(Some(self.bytes.drain(..=end).collect()));
            }
            if self.bytes.len() >= FRAME_LIMIT { bail!("MCP frame exceeds bounded front buffer") }
            let mut chunk = [0; 8192];
            let limit = chunk.len().min(FRAME_LIMIT - self.bytes.len());
            let count = self.reader.read(&mut chunk[..limit]).await?;
            if count == 0 {
                if !self.bytes.is_empty() { bail!("MCP stream ended with a partial frame") }
                return Ok(None);
            }
            self.bytes.extend_from_slice(&chunk[..count]);
        }
    }

    async fn try_read(&mut self) -> std::task::Poll<Result<Option<Vec<u8>>>> {
        use std::future::{Future, poll_fn};
        use std::task::Poll;
        let future = self.read();
        tokio::pin!(future);
        poll_fn(|cx| Poll::Ready(future.as_mut().poll(cx))).await
    }
}

async fn write(output: &mut (impl AsyncWrite + Unpin), bytes: &[u8]) -> Result<()> {
    output.write_all(bytes).await?;
    output.flush().await?;
    Ok(())
}

async fn write_json(output: &mut (impl AsyncWrite + Unpin), message: &Value) -> Result<()> {
    let mut bytes = serde_json::to_vec(message)?;
    bytes.push(b'\n');
    write(output, &bytes).await
}

#[derive(Default)]
struct Pending { to_server: BTreeSet<String>, to_client: BTreeSet<String> }

impl Pending {
    fn observe(frame: &[u8], requests: &mut BTreeSet<String>, responses: &mut BTreeSet<String>) -> Result<()> {
        let message: Value = serde_json::from_slice(frame)?;
        if let Some(id) = message.get("id").filter(|id| !id.is_null()) {
            let id = serde_json::to_string(id)?;
            if message.get("method").is_some() {
                if requests.len() >= 4096 || requests.iter().map(String::len).sum::<usize>() + id.len() > FRAME_LIMIT {
                    bail!("MCP pending request identities exceed bounded front capacity");
                }
                if !requests.insert(id) { bail!("duplicate pending MCP request identity") }
            } else { responses.remove(&id); }
        }
        Ok(())
    }
    fn client(&mut self, frame: &[u8]) -> Result<()> { Self::observe(frame, &mut self.to_server, &mut self.to_client) }
    fn server(&mut self, frame: &[u8]) -> Result<()> { Self::observe(frame, &mut self.to_client, &mut self.to_server) }
    fn is_empty(&self) -> bool { self.to_server.is_empty() && self.to_client.is_empty() }
}

struct Connection {
    input: Writer,
    output: Frames<Reader>,
    control_input: Writer,
    control_output: Frames<Reader>,
    child: Option<tokio::process::Child>,
    image: Option<crate::socket::ExeIdentity>,
    retry_after_drain: Option<tokio::sync::oneshot::Sender<()>>,
    info: Value,
    tools: Vec<Value>,
    private: BTreeSet<String>,
    buffered: VecDeque<Vec<u8>>,
}

impl Connection {
    async fn prepare(backend: Backend, initialize: &Value) -> Result<Self> {
        let mut connection = Self { input: backend.input, output: Frames::new(backend.output),
            control_input: backend.control_input, control_output: Frames::new(backend.control_output),
            child: backend.child, image: backend.image, retry_after_drain: backend.retry_after_drain, info: Value::Null, tools: Vec::new(), private: BTreeSet::new(),
            buffered: VecDeque::new() };
        connection.info = connection.rpc("initialize", initialize.get("params").cloned()).await?;
        write_json(&mut connection.input, &json!({"jsonrpc":"2.0", "method":"notifications/initialized"})).await?;
        connection.tools = connection.catalog().await?;
        if !connection.buffered.is_empty() { bail!("candidate sent unsolicited protocol work during readiness") }
        Ok(connection)
    }

    async fn rpc(&mut self, method: &str, params: Option<Value>) -> Result<Value> {
        let id = format!("{}{}", crate::factory_tools_ready::FRONT_PROBE_PREFIX, uuid::Uuid::new_v4());
        self.private.insert(serde_json::to_string(&id)?);
        let mut request = json!({"jsonrpc":"2.0", "id":id, "method":method});
        if let Some(params) = params { request["params"] = params; }
        write_json(&mut self.input, &request).await?;
        loop {
            let frame = self.output.read().await?.context("backend closed during readiness")?;
            let message: Value = serde_json::from_slice(&frame)?;
            if message.get("method").is_none() && message["id"] == id {
                self.private.remove(&serde_json::to_string(&id)?);
                if let Some(error) = message.get("error") { bail!("backend {method}: {error}") }
                return message.get("result").cloned().context("backend response has no result");
            }
            let buffered_bytes: usize = self.buffered.iter().map(Vec::len).sum();
            if buffered_bytes + frame.len() > FRAME_LIMIT { bail!("backend readiness buffer limit reached") }
            self.buffered.push_back(frame);
        }
    }

    async fn catalog(&mut self) -> Result<Vec<Value>> {
        let mut tools = Vec::new();
        let mut cursor = None;
        let mut seen = BTreeSet::new();
        loop {
            let page = self.rpc("tools/list", cursor.as_ref().map(|cursor| json!({"cursor":cursor}))).await?;
            tools.extend(page["tools"].as_array().context("backend tools/list lacks tools")?.iter().cloned());
            if serde_json::to_vec(&tools)?.len() > FRAME_LIMIT { bail!("backend tool catalog exceeds front buffer") }
            cursor = page["nextCursor"].as_str().map(str::to_owned);
            let Some(next) = cursor.as_ref() else { break };
            if seen.len() >= 1024 || seen.iter().map(String::len).sum::<usize>() + next.len() > FRAME_LIMIT {
                bail!("backend tools/list pagination exceeds front capacity");
            }
            if !seen.insert(next.clone()) { bail!("backend repeats tools/list pagination cursor") }
        }
        tools.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        Ok(tools)
    }

    fn supports_tools_list_changed(&self) -> bool {
        self.info["capabilities"]["tools"]["listChanged"].as_bool() == Some(true)
    }

    fn incompatibility(&self, candidate: &Self) -> Option<String> {
        if self.info["protocolVersion"] != candidate.info["protocolVersion"] {
            return Some(format!("candidate protocolVersion {} differs from negotiated {}",
                candidate.info["protocolVersion"], self.info["protocolVersion"]));
        }
        if self.info["capabilities"] != candidate.info["capabilities"] {
            return Some("candidate capabilities differ from the initialized session".into());
        }
        if self.info["serverInfo"]["name"] != candidate.info["serverInfo"]["name"] {
            return Some("candidate server identity differs from the initialized session".into());
        }
        tools_incompatibility(&self.tools, &candidate.tools)
    }

    async fn control(&mut self, action: &str) -> Result<()> {
        let id = uuid::Uuid::new_v4().to_string();
        write_json(&mut self.control_input, &json!({"id":id, "action":action})).await?;
        loop {
            let reply = self.control_output.read().await?.context("backend control closed")?;
            let reply: Value = serde_json::from_slice(&reply)?;
            if reply["id"] != id { continue; }
            if reply["ok"] != true { bail!("backend {action}: {}", reply["error"]) }
            return Ok(());
        }
    }

    async fn activate(&mut self) -> Result<()> {
        if self.image.as_ref().is_some_and(crate::socket::ExeIdentity::is_stale) {
            bail!("installed backend changed during readiness; retaining serving backend");
        }
        self.control("activate").await?;
        if self.catalog().await? != self.tools { bail!("activated backend tool schema changed") }
        self.rpc("ping", None).await?;
        if !self.buffered.is_empty() { bail!("candidate emitted protocol work before confirmation") }
        Ok(())
    }

    async fn read_public(&mut self) -> Result<Option<Vec<u8>>> {
        loop {
            let Some(frame) = self.output.read().await? else { return Ok(None) };
            let message: Value = serde_json::from_slice(&frame)?;
            if message.get("method").is_none()
                && self.private.remove(&serde_json::to_string(&message["id"])?) { continue; }
            return Ok(Some(frame));
        }
    }

    async fn collect_ready(&mut self) -> Result<()> {
        use std::future::{Future, poll_fn};
        use std::task::Poll;
        loop {
            let ready = {
                let future = self.read_public();
                tokio::pin!(future);
                poll_fn(|cx| Poll::Ready(future.as_mut().poll(cx))).await
            };
            match ready {
                Poll::Ready(Ok(Some(frame))) => {
                    if self.buffered.iter().map(Vec::len).sum::<usize>() + frame.len() > FRAME_LIMIT {
                        bail!("backend drain buffer limit reached");
                    }
                    self.buffered.push_back(frame);
                }
                Poll::Ready(Ok(None)) => bail!("serving backend closed at switch boundary"),
                Poll::Ready(Err(error)) => return Err(error),
                Poll::Pending => return Ok(()),
            }
        }
    }

    fn event(&self) -> Event {
        Event::Serving { version: self.info["serverInfo"]["version"].as_str().unwrap_or("unknown").into(),
            pid: self.child.as_ref().and_then(tokio::process::Child::id), image: self.image.clone() }
    }

    async fn stop(&mut self) {
        let _ = self.input.shutdown().await;
        if let Some(child) = self.child.as_mut() {
            if timeout(Duration::from_secs(2), child.wait()).await.is_err() { let _ = child.kill().await; }
        }
    }
}

const MAX_SCHEMA_DEPTH: usize = 32;

const TYPE_NULL: u8 = 1 << 0;
const TYPE_BOOL: u8 = 1 << 1;
const TYPE_OBJECT: u8 = 1 << 2;
const TYPE_ARRAY: u8 = 1 << 3;
const TYPE_INTEGER: u8 = 1 << 4;
const TYPE_NUMBER: u8 = 1 << 5;
const TYPE_STRING: u8 = 1 << 6;
const TYPE_ALL: u8 = (1 << 7) - 1;

const EXACT_CONSTRAINT_KEYWORDS: &[&str] = &[
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "minLength",
    "maxLength",
    "minItems",
    "maxItems",
    "uniqueItems",
    "multipleOf",
    "pattern",
    "format",
    "default",
];

fn tools_incompatibility(old_tools: &[Value], new_tools: &[Value]) -> Option<String> {
    if old_tools == new_tools {
        return None;
    }
    let old_map = match index_tools(old_tools, "initialized session") {
        Ok(map) => map,
        Err(reason) => return Some(reason),
    };
    let new_map = match index_tools(new_tools, "candidate") {
        Ok(map) => map,
        Err(reason) => return Some(reason),
    };
    for (name, old_tool) in &old_map {
        let Some(new_tool) = new_map.get(name) else {
            return Some(format!(
                "candidate tools/list removed tool {name} from the initialized session"
            ));
        };
        if let Err(reason) = tool_compatible(old_tool, new_tool) {
            return Some(format!(
                "candidate tools/list schema differs for tool {name} from the initialized session: {reason}"
            ));
        }
    }
    None
}

fn index_tools<'a>(
    tools: &'a [Value],
    who: &str,
) -> std::result::Result<BTreeMap<&'a str, &'a serde_json::Map<String, Value>>, String> {
    let mut indexed = BTreeMap::new();
    for tool in tools {
        let Some(obj) = tool.as_object() else {
            return Err(format!("{who} tools/list contains a non-object tool"));
        };
        let Some(name) = obj
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
        else {
            return Err(format!("{who} tools/list contains an unnamed tool"));
        };
        if !obj.get("inputSchema").is_some_and(Value::is_object) {
            return Err(format!(
                "{who} tools/list tool {name} lacks an object inputSchema"
            ));
        }
        if indexed.insert(name, obj).is_some() {
            return Err(format!("{who} tools/list contains duplicate tool {name}"));
        }
    }
    Ok(indexed)
}

fn tool_compatible(
    old: &serde_json::Map<String, Value>,
    new: &serde_json::Map<String, Value>,
) -> std::result::Result<(), String> {
    if old == new {
        return Ok(());
    }
    for key in old.keys().chain(new.keys()) {
        match key.as_str() {
            "name" | "inputSchema" => {}
            "description" | "title" => {
                if let Some(value) = new.get(key)
                    && !value.is_string()
                {
                    return Err(format!("tool field '{key}' is not a string"));
                }
            }
            other => {
                if old.get(other) != new.get(other) {
                    return Err(format!("tool field '{other}' changed"));
                }
            }
        }
    }
    let old_schema = old
        .get("inputSchema")
        .filter(|value| value.is_object())
        .ok_or_else(|| "initialized inputSchema is not an object".to_string())?;
    let new_schema = new
        .get("inputSchema")
        .filter(|value| value.is_object())
        .ok_or_else(|| "candidate inputSchema is not an object".to_string())?;
    let mut ctx = SchemaCheckCtx {
        old_root: old_schema,
        new_root: new_schema,
        active_refs: BTreeSet::new(),
    };
    ctx.check(old_schema, new_schema, "inputSchema", 0)
}

struct SchemaCheckCtx<'a> {
    old_root: &'a Value,
    new_root: &'a Value,
    active_refs: BTreeSet<(Option<String>, Option<String>)>,
}

impl<'a> SchemaCheckCtx<'a> {
    fn check(
        &mut self,
        old: &'a Value,
        new: &'a Value,
        path: &str,
        depth: usize,
    ) -> std::result::Result<(), String> {
        if depth > MAX_SCHEMA_DEPTH {
            return Err(format!("schema nesting depth exceeded at {path}"));
        }
        // Only short-circuit equality when no nested $ref can resolve to a
        // modified $defs entry.
        if old == new && !contains_ref(old) {
            return Ok(());
        }

        let old_ref = extract_ref(old, path, false)?;
        let new_ref = extract_ref(new, path, true)?;
        if old_ref.is_some() || new_ref.is_some() {
            let key = (old_ref.map(str::to_owned), new_ref.map(str::to_owned));
            if !self.active_refs.insert(key.clone()) {
                return Err(format!("cyclic $ref at {path}"));
            }
            let resolved_old = match old_ref {
                Some(reference) => resolve_local_ref(self.old_root, reference)
                    .ok_or_else(|| format!("unresolvable $ref '{reference}' at {path}"))?,
                None => old,
            };
            let resolved_new = match new_ref {
                Some(reference) => resolve_local_ref(self.new_root, reference)
                    .ok_or_else(|| format!("unresolvable $ref '{reference}' at {path}"))?,
                None => new,
            };
            let result = self.check(resolved_old, resolved_new, path, depth + 1);
            self.active_refs.remove(&key);
            return result;
        }

        let (old_obj, new_obj) = match (old, new) {
            (Value::Object(old_obj), Value::Object(new_obj)) => (old_obj, new_obj),
            (Value::Object(_) | Value::Bool(_), Value::Bool(true)) => return Ok(()),
            _ => return Err(format!("incompatible non-object schema at {path}")),
        };

        let old_is_root = std::ptr::eq(old, self.old_root);
        let new_is_root = std::ptr::eq(new, self.new_root);
        check_known_keywords(old_obj, path, old_is_root, false)?;
        check_known_keywords(new_obj, path, new_is_root, true)?;

        if old_obj.contains_key("anyOf") {
            if !has_only_any_of_and_meta(old_obj, old_is_root) {
                return Err(format!("unsupported keyword combination with anyOf at {path}"));
            }
            let branches = old_obj["anyOf"]
                .as_array()
                .filter(|branches| !branches.is_empty())
                .ok_or_else(|| format!("invalid anyOf at {path}"))?;
            for (index, branch) in branches.iter().enumerate() {
                self.check(branch, new, &format!("{path}.anyOf[{index}]"), depth + 1)?;
            }
            return Ok(());
        }
        if new_obj.contains_key("anyOf") {
            if !has_only_any_of_and_meta(new_obj, new_is_root) {
                return Err(format!("unsupported keyword combination with anyOf at {path}"));
            }
            let branches = new_obj["anyOf"]
                .as_array()
                .filter(|branches| !branches.is_empty())
                .ok_or_else(|| format!("invalid anyOf at {path}"))?;
            let mut last_err = None;
            for branch in branches {
                match self.check(old, branch, path, depth + 1) {
                    Ok(()) => return Ok(()),
                    Err(error) => last_err = Some(error),
                }
            }
            return Err(last_err.unwrap_or_else(|| format!("incompatible anyOf at {path}")));
        }

        let old_values = extract_enum_or_const(old_obj, path)?;
        let new_values = extract_enum_or_const(new_obj, path)?;
        let old_types = effective_types(old_obj, old_values.as_deref(), path)?;
        let new_types = parse_type_mask(new_obj.get("type"), path)?;
        if (old_types & !new_types) != 0 {
            return Err(format!("incompatible type at {path}"));
        }

        if let Some(new_vals) = &new_values {
            let Some(old_vals) = &old_values else {
                return Err(format!("added enum/const restriction at {path}"));
            };
            for value in old_vals {
                if !new_vals.iter().any(|candidate| candidate == value) {
                    return Err(format!("removed enum value {value} at {path}"));
                }
            }
        }

        for &keyword in EXACT_CONSTRAINT_KEYWORDS {
            if old_obj.get(keyword) != new_obj.get(keyword) {
                return Err(format!("schema constraint '{keyword}' changed at {path}"));
            }
        }

        let old_required = parse_required(old_obj.get("required"), path)?;
        let new_required = parse_required(new_obj.get("required"), path)?;
        for req in &new_required {
            if !old_required.contains(req) {
                return Err(format!("newly required property '{req}' at {path}"));
            }
        }

        let old_props = parse_properties(old_obj.get("properties"), path)?;
        let new_props = parse_properties(new_obj.get("properties"), path)?;
        for (prop_name, old_prop) in &old_props {
            let Some(new_prop) = new_props.get(prop_name) else {
                return Err(format!("removed property '{prop_name}' at {path}"));
            };
            let child_path = format!("{path}.properties.{prop_name}");
            self.check(old_prop, new_prop, &child_path, depth + 1)?;
        }

        match (old_obj.get("additionalProperties"), new_obj.get("additionalProperties")) {
            (Some(Value::Bool(false)), None | Some(Value::Bool(_)) | Some(Value::Object(_))) => {}
            (None | Some(Value::Bool(true)), None | Some(Value::Bool(true))) => {}
            (None | Some(Value::Bool(true)), Some(Value::Bool(false)) | Some(Value::Object(_)))
            | (Some(Value::Object(_)), Some(Value::Bool(false))) => {
                return Err(format!("additionalProperties narrowed at {path}"));
            }
            (Some(old_sub @ Value::Object(_)), None | Some(Value::Bool(true))) => {
                for (prop_name, new_prop) in &new_props {
                    if !old_props.contains_key(prop_name) {
                        let child_path = format!("{path}.properties.{prop_name}");
                        self.check(old_sub, new_prop, &child_path, depth + 1)?;
                    }
                }
            }
            (Some(old_sub @ Value::Object(_)), Some(new_sub @ Value::Object(_))) => {
                let ap_path = format!("{path}.additionalProperties");
                self.check(old_sub, new_sub, &ap_path, depth + 1)?;
                for (prop_name, new_prop) in &new_props {
                    if !old_props.contains_key(prop_name) {
                        let child_path = format!("{path}.properties.{prop_name}");
                        self.check(old_sub, new_prop, &child_path, depth + 1)?;
                    }
                }
            }
            _ => return Err(format!("invalid additionalProperties at {path}")),
        }

        match (old_obj.get("items"), new_obj.get("items")) {
            (None, None) => {}
            (Some(old_item), None) => {
                if !matches!(old_item, Value::Object(_) | Value::Bool(_)) {
                    return Err(format!("unsupported items schema at {path}"));
                }
            }
            (None, Some(_)) => {
                return Err(format!("items schema narrowed at {path}"));
            }
            (Some(old_item), Some(new_item)) => {
                if !matches!(old_item, Value::Object(_) | Value::Bool(_))
                    || !matches!(new_item, Value::Object(_) | Value::Bool(_))
                {
                    return Err(format!("unsupported items schema at {path}"));
                }
                let item_path = format!("{path}.items");
                self.check(old_item, new_item, &item_path, depth + 1)?;
            }
        }

        Ok(())
    }
}

fn contains_ref(value: &Value) -> bool {
    match value {
        Value::Object(map) => map.contains_key("$ref") || map.values().any(contains_ref),
        Value::Array(items) => items.iter().any(contains_ref),
        _ => false,
    }
}

fn extract_ref<'a>(
    schema: &'a Value,
    path: &str,
    check_prose_types: bool,
) -> std::result::Result<Option<&'a str>, String> {
    let Some(obj) = schema.as_object() else {
        return Ok(None);
    };
    let Some(ref_value) = obj.get("$ref") else {
        return Ok(None);
    };
    let Some(reference) = ref_value.as_str() else {
        return Err(format!("non-string $ref at {path}"));
    };
    for (key, value) in obj {
        match key.as_str() {
            "$ref" => {}
            "description" | "title" => {
                if check_prose_types && !value.is_string() {
                    return Err(format!("schema field '{key}' is not a string at {path}"));
                }
            }
            other => {
                return Err(format!(
                    "unsupported sibling keyword '{other}' alongside $ref at {path}"
                ));
            }
        }
    }
    Ok(Some(reference))
}

fn resolve_local_ref<'a>(root: &'a Value, reference: &str) -> Option<&'a Value> {
    let (table, raw_name) = if let Some(name) = reference.strip_prefix("#/$defs/") {
        ("$defs", name)
    } else if let Some(name) = reference.strip_prefix("#/definitions/") {
        ("definitions", name)
    } else {
        return None;
    };
    if raw_name.is_empty() || raw_name.contains('/') {
        return None;
    }
    let name = raw_name.replace("~1", "/").replace("~0", "~");
    root.get(table)?.as_object()?.get(&name)
}

fn check_known_keywords(
    obj: &serde_json::Map<String, Value>,
    path: &str,
    is_root: bool,
    check_prose_types: bool,
) -> std::result::Result<(), String> {
    for (key, value) in obj {
        match key.as_str() {
            "description" | "title" => {
                if check_prose_types && !value.is_string() {
                    return Err(format!("schema field '{key}' is not a string at {path}"));
                }
            }
            "$defs" | "definitions" if is_root => {
                if !value.is_object() {
                    return Err(format!("schema field '{key}' is not an object at {path}"));
                }
            }
            "type"
            | "properties"
            | "required"
            | "additionalProperties"
            | "enum"
            | "const"
            | "items"
            | "anyOf" => {}
            keyword if EXACT_CONSTRAINT_KEYWORDS.contains(&keyword) => {}
            other => {
                return Err(format!("unrecognized schema keyword '{other}' at {path}"));
            }
        }
    }
    Ok(())
}

fn has_only_any_of_and_meta(obj: &serde_json::Map<String, Value>, is_root: bool) -> bool {
    obj.contains_key("anyOf")
        && obj.keys().all(|key| {
            matches!(key.as_str(), "anyOf" | "description" | "title")
                || (is_root && matches!(key.as_str(), "$defs" | "definitions"))
        })
}

fn extract_enum_or_const<'a>(
    obj: &'a serde_json::Map<String, Value>,
    path: &str,
) -> std::result::Result<Option<Vec<&'a Value>>, String> {
    if obj.contains_key("enum") && obj.contains_key("const") {
        return Err(format!("unsupported combination of enum and const at {path}"));
    }
    if let Some(enum_val) = obj.get("enum") {
        let Some(values) = enum_val.as_array().filter(|values| !values.is_empty()) else {
            return Err(format!("invalid enum at {path}"));
        };
        return Ok(Some(values.iter().collect()));
    }
    if let Some(const_val) = obj.get("const") {
        return Ok(Some(vec![const_val]));
    }
    Ok(None)
}

fn effective_types(
    obj: &serde_json::Map<String, Value>,
    enum_or_const: Option<&[&Value]>,
    path: &str,
) -> std::result::Result<u8, String> {
    if let Some(schema_type) = obj.get("type") {
        return parse_type_mask(Some(schema_type), path);
    }
    if let Some(values) = enum_or_const {
        let mut mask = 0u8;
        for value in values {
            mask |= match value {
                Value::Null => TYPE_NULL,
                Value::Bool(_) => TYPE_BOOL,
                Value::Object(_) => TYPE_OBJECT,
                Value::Array(_) => TYPE_ARRAY,
                Value::String(_) => TYPE_STRING,
                Value::Number(num) if num.is_i64() || num.is_u64() => TYPE_INTEGER,
                Value::Number(_) => TYPE_NUMBER,
            };
        }
        return Ok(mask);
    }
    Ok(TYPE_ALL)
}

fn parse_type_mask(value: Option<&Value>, path: &str) -> std::result::Result<u8, String> {
    fn bit(name: &str, path: &str) -> std::result::Result<u8, String> {
        match name {
            "null" => Ok(TYPE_NULL),
            "boolean" => Ok(TYPE_BOOL),
            "object" => Ok(TYPE_OBJECT),
            "array" => Ok(TYPE_ARRAY),
            "integer" => Ok(TYPE_INTEGER),
            "number" => Ok(TYPE_NUMBER | TYPE_INTEGER),
            "string" => Ok(TYPE_STRING),
            other => Err(format!("unrecognized schema type '{other}' at {path}")),
        }
    }
    match value {
        None => Ok(TYPE_ALL),
        Some(Value::String(name)) => bit(name, path),
        Some(Value::Array(items)) if !items.is_empty() => {
            let mut mask = 0u8;
            for item in items {
                let Some(name) = item.as_str() else {
                    return Err(format!("non-string entry in schema type array at {path}"));
                };
                mask |= bit(name, path)?;
            }
            Ok(mask)
        }
        Some(_) => Err(format!("invalid schema type at {path}")),
    }
}

fn parse_required<'a>(
    value: Option<&'a Value>,
    path: &str,
) -> std::result::Result<BTreeSet<&'a str>, String> {
    match value {
        None => Ok(BTreeSet::new()),
        Some(Value::Array(items)) => {
            let mut set = BTreeSet::new();
            for item in items {
                let Some(name) = item.as_str() else {
                    return Err(format!("non-string entry in required at {path}"));
                };
                set.insert(name);
            }
            Ok(set)
        }
        Some(_) => Err(format!("invalid required field at {path}")),
    }
}

fn parse_properties<'a>(
    value: Option<&'a Value>,
    path: &str,
) -> std::result::Result<BTreeMap<&'a str, &'a Value>, String> {
    match value {
        None => Ok(BTreeMap::new()),
        Some(Value::Object(map)) => Ok(map.iter().map(|(k, v)| (k.as_str(), v)).collect()),
        Some(_) => Err(format!("invalid properties at {path}")),
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct ServingState {
    pub front_pid: u32,
    pub harness_pid: u32,
    pub backend_pid: u32,
    pub front_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub front_build: Option<String>,
    pub backend_version: String,
    pub deferred: Option<String>,
    #[serde(default, deserialize_with = "present_starttime", skip_serializing_if = "Option::is_none")]
    pub harness_starttime: Option<u64>,
    pub front_starttime: u64,
    pub backend_starttime: u64,
}

// Only omission identifies an older front. A present null is a broken report.
fn present_starttime<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<u64>, D::Error> {
    serde::Deserialize::deserialize(deserializer).map(Some)
}

pub(super) fn reported_state(root: &std::path::Path, front_pid: u32) -> Option<ServingState> {
    let state: ServingState = serde_json::from_slice(&std::fs::read(
        root.join("mcp-fronts").join(format!("{front_pid}.json"))).ok()?).ok()?;
    (state.front_pid == front_pid).then_some(state)
}

pub fn serving_state(root: &std::path::Path, front_pid: u32) -> Option<ServingState> {
    let state = reported_state(root, front_pid)?;
    let parent = crate::agent_id::get_parent_of_pid(front_pid)?;
    let owned = match state.harness_starttime {
        Some(stamp) => {
            #[cfg(unix)]
            let parent = crate::agent_id::mcp_front_harness(parent);
            stamp != 0 && parent == state.harness_pid
                && crate::daemon::pid_matches_fingerprint(state.harness_pid, stamp)
        }
        // Older reports never established ownership across a wrapper.
        None => parent == state.harness_pid,
    };
    (owned
        && crate::agent_id::get_parent_of_pid(state.backend_pid) == Some(front_pid)
        && crate::daemon::pid_matches_fingerprint(front_pid, state.front_starttime)
        && crate::daemon::pid_matches_fingerprint(state.backend_pid, state.backend_starttime))
        .then_some(state)
}

/// The private backend's launch command, before its stdio is wired.
#[cfg(unix)]
fn backend_command(program: &std::path::Path, standby: bool, control_fd: std::os::fd::RawFd) -> crate::bounded_process::AsyncCommand {
    let mut command = crate::bounded_process::AsyncCommand::new(program);
    command.args(["serve", "--backend", "--control-fd", &control_fd.to_string()]);
    if standby { command.arg("--standby"); }
    // A hot update swaps backends while the front lives on; readiness records outlive the swap by naming the front.
    command.env(crate::factory_tools_ready::FRONT_PID_ENV, std::process::id().to_string());
    command
}

#[cfg(unix)]
fn spawn_backend(program: &std::path::Path, standby: bool) -> Result<Backend> {
    use std::os::fd::AsRawFd;
    use std::process::Stdio;
    let image = crate::socket::ExeIdentity::from_exe_path(program.to_owned());
    let (control, child_control) = std::os::unix::net::UnixStream::pair()?;
    let fd = child_control.as_raw_fd();
    let mut command = backend_command(program, standby, fd);
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).kill_on_drop(true);
    // SAFETY: after fork this closure performs only the async-signal-safe
    // fcntl call. Exactly the intentional private control socket survives exec.
    unsafe {
        command.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) == -1 { return Err(std::io::Error::last_os_error()); }
            Ok(())
        });
    }
    let mut child = command.spawn().context("start private MCP backend")?;
    drop(child_control);
    if image.is_stale() { bail!("installed binary changed while starting backend") }
    control.set_nonblocking(true)?;
    let control = tokio::net::UnixStream::from_std(control)?;
    let (control_read, control_write) = control.into_split();
    Ok(Backend { input: Box::new(child.stdin.take().context("backend stdin")?),
        output: Box::new(child.stdout.take().context("backend stdout")?),
        control_input: Box::new(control_write), control_output: Box::new(control_read),
        child: Some(child), image: Some(image), retry_after_drain: None })
}

#[cfg(unix)]
async fn watch_updates(
    program: std::path::PathBuf,
    image: std::sync::Arc<std::sync::Mutex<Option<crate::socket::ExeIdentity>>>,
    updates: mpsc::Sender<Backend>,
    mut spawn: impl FnMut(&std::path::Path, bool) -> Result<Backend>,
) {
    let mut ticks = tokio::time::interval(Duration::from_secs(30));
    let mut attempted = None;
    let mut drain_retry: Option<tokio::sync::oneshot::Receiver<()>> = None;
    loop {
        ticks.tick().await;
        if drain_retry.as_mut().is_some_and(|retry| retry.try_recv().is_ok()) {
            attempted = None;
            drain_retry = None;
        }
        let stale = image.lock().map(|image| image.as_ref()
            .is_some_and(crate::socket::ExeIdentity::is_stale)).unwrap_or(false);
        if !stale || updates.capacity() == 0 { continue; }
        let installed = crate::socket::ExeIdentity::from_exe_path(program.clone());
        if attempted.as_ref() == Some(&installed) { continue; }
        // Failures and incompatibility suppress this image until the next
        // install. A drain timeout alone permits another idle-boundary attempt.
        attempted = Some(installed);
        crate::timings::auto_reload_noticed();
        match spawn(&program, true) {
            Ok(mut backend) => {
                let (retry, deferred) = tokio::sync::oneshot::channel();
                backend.retry_after_drain = Some(retry);
                drain_retry = Some(deferred);
                if updates.send(backend).await.is_err() { break; }
            },
            Err(error) => serve_stderr!("[Cassy] MCP upgrade deferred; current backend remains serving: {error}"),
        }
    }
}

pub(super) const TRANSPORT_CLOSED: &str = "front_transport_closed";

#[cfg(unix)]
pub(super) fn release_front_session(
    root: &std::path::Path, id: &str, backend: u32, start: Option<u64>,
) -> Result<()> {
    super::runtime::release_backend_tasks(root, id, TRANSPORT_CLOSED, backend, start)
}

#[cfg(unix)]
pub(super) async fn run(
    classify_parent: fn(u32) -> super::parent_watchdog::ParentState,
) -> Result<()> {
    let root = super::runtime::resolve_mcp_serve_root()?;
    let harness_pid = crate::agent_id::mcp_front_harness(std::os::unix::process::parent_id());
    let harness_starttime = crate::daemon::read_pid_starttime(harness_pid);
    let watchdog = super::parent_watchdog::spawn(classify_parent);
    let input = super::pre_initialize_guard::spawn(tokio::io::stdin(), tokio::io::stdout());
    let program = std::env::args_os().next().map(std::path::PathBuf::from)
        .filter(|path| path.is_absolute()).unwrap_or(std::env::current_exe()?);
    let mut backend = spawn_backend(&program, false)?;
    let ready = {
        let mut control = Frames::new(&mut backend.control_output);
        tokio::select! {
        result = timeout(STARTUP_TIMEOUT, control.read()) =>
            result.context("initial MCP backend startup timed out")??
                .context("initial MCP backend exited during startup")?,
        () = watchdog.tripped() => return Ok(()),
        }
    };
    let ready: Value = serde_json::from_slice(&ready)?;
    if let Some(error) = ready["error"].as_str() {
        bail!("initial MCP backend startup failed: {error}");
    }
    if ready["event"] != "ready" {
        bail!("initial MCP backend did not confirm readiness");
    }
    let image = backend.image.clone();
    let image = std::sync::Arc::new(std::sync::Mutex::new(image));
    let (updates, update_rx) = mpsc::channel(1);
    let (events, mut event_rx) = mpsc::channel(8);
    let image_watch = image.clone();
    let watcher = tokio::spawn(watch_updates(program, image_watch, updates, spawn_backend));
    let pid = std::process::id();
    let path = root.join("mcp-fronts").join(format!("{pid}.json"));
    let report_path = path.clone();
    let reporter = tokio::spawn(async move {
        let mut state: Option<ServingState> = None;
        while let Some(event) = event_rx.recv().await {
            match event {
                Event::Serving { version, pid: Some(backend_pid), image: serving_image } => {
                    crate::timings::auto_reload_served(&version);
                    if let Ok(mut image) = image.lock() { *image = serving_image; }
                    serve_stderr!("[Cassy] MCP serving backend {version} (PID {backend_pid}); stable front {} (PID {pid})", cas_types::CAS_VERSION);
                    let (hash, _) = cas_factory_ops::host::host().build_identity();
                    state = Some(ServingState { front_pid: pid,
                        front_build: Some(hash.to_owned()),
                        harness_pid, harness_starttime: Some(harness_starttime.unwrap_or(0)), backend_pid,
                        front_version: cas_types::CAS_VERSION.into(), backend_version: version, deferred: None,
                        front_starttime: crate::daemon::read_pid_starttime(pid).unwrap_or(0),
                        backend_starttime: crate::daemon::read_pid_starttime(backend_pid).unwrap_or(0) });
                }
                Event::Deferred(reason) => {
                    serve_stderr!("[Cassy] MCP upgrade deferred; current backend remains serving: {reason}");
                    if let Some(state) = &mut state { state.deferred = Some(reason); }
                }
                _ => continue,
            }
            if let Some(state) = &state {
                let save = || -> Result<()> {
                    std::fs::create_dir_all(report_path.parent().unwrap())?;
                    let temp = report_path.with_extension("tmp");
                    std::fs::write(&temp, serde_json::to_vec(state)?)?;
                    std::fs::rename(temp, &report_path)?;
                    Ok(())
                };
                if let Err(error) = save() { serve_stderr!("[Cassy] MCP serving-version report failed: {error}"); }
            }
        }
        state
    });
    let result = tokio::select! {
        result = relay(input, tokio::io::stdout(), backend, update_rx, events) => result,
        () = watchdog.tripped() => Ok(()),
    };
    watcher.abort();
    if let Ok(Some(serving)) = reporter.await
        && !super::runtime::live_factory_worker_harness(harness_pid, harness_starttime)
        && let Ok(id) = crate::agent_id::read_session_for_mcp(&root)
    {
        release_front_session(&root, &id, serving.backend_pid, Some(serving.backend_starttime))?;
    }
    let _ = std::fs::remove_file(path);
    result
}

#[cfg(test)]
#[path = "front/tests.rs"]
mod tests;
