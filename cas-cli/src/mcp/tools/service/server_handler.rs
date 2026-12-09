use std::collections::HashMap;

use rmcp::ServerHandler;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, GetPromptRequestParams, GetPromptResponse,
    Implementation,
    ListPromptsResult, ListResourcesResult, ListToolsResult, PaginatedRequestParams,
    ProtocolVersion, ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, ResourceContents,
    ServerCapabilities, ServerConfig,
};
use rmcp::service::{RequestContext, RoleServer};
use tracing::{info, warn};

use crate::mcp::server::CasCore;
use crate::mcp::tools::service::CasService;

/// Always injected by the client, and cut at 2 KB by Claude Code: keep it to
/// routing guidance, well under 200 characters. The load lists are the role
/// lists the CLAUDE.md block and launch contracts name (cas-b538).
pub(crate) fn server_instructions() -> String {
    use cas_types::tool_contract::{SUPERVISOR_TOOLS, WORKER_TOOLS};
    format!(
        "Cassy: tasks, memory, search and factory coordination. If these tools are deferred, load {} together before first use; supervisors add {}.",
        WORKER_TOOLS.join(", "),
        SUPERVISOR_TOOLS[WORKER_TOOLS.len()..].join(", ")
    )
}

/// Newest MCP revision Cassy negotiates. rmcp would otherwise echo any newer
/// revision a client requests; the ceiling keeps the handshake and result
/// shapes clients have always received.
pub(crate) const MCP_PROTOCOL_VERSION: ProtocolVersion = ProtocolVersion::V_2025_03_26;

const WORKER_MCP_ACTIVITY_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);
const MCP_HEARTBEAT_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

/// Reserve before any identity/store lookup, without holding a mutex across
/// SQLite. Concurrent clones skip an in-progress attempt; a failed attempt
/// releases its reservation so registration or transient errors can recover.
struct WorkerMcpActivityPermit<'a> {
    state: &'a std::sync::Mutex<crate::mcp::server::WorkerMcpActivityState>,
    recorded: bool,
    not_worker: bool,
}

impl<'a> WorkerMcpActivityPermit<'a> {
    fn acquire(core: &'a CasCore) -> Option<Self> {
        let mut state = core.worker_mcp_activity.lock().ok()?;
        if state.not_worker || state.recording || state.last_recorded_at.is_some_and(|at| at.elapsed() < WORKER_MCP_ACTIVITY_INTERVAL) {
            return None;
        }
        state.recording = true;
        Some(Self { state: &core.worker_mcp_activity, recorded: false, not_worker: false })
    }
}

impl Drop for WorkerMcpActivityPermit<'_> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.state.lock() {
            if self.recorded { state.last_recorded_at = Some(std::time::Instant::now()); }
            if self.not_worker { state.not_worker = true; }
            state.recording = false;
        }
    }
}

/// Heartbeat/registration telemetry is neither progress nor proof of life.
fn is_lifecycle_call(tool: &str, action: &str) -> bool {
    matches!(tool, "coordination" | "agent")
        && matches!(action, "heartbeat" | "register" | "unregister" | "session_start" | "session_end")
}

/// The registered agent this server authenticated, never a subject named by a
/// tool payload.
fn authenticated_caller(core: &CasCore) -> Option<(std::sync::Arc<dyn crate::store::AgentStore>, cas_types::Agent)> {
    use crate::mcp::server::AgentIdentitySource;
    let already_bound = core.agent_id.get().is_some();
    let id = core.get_registered_agent_id_read_only().ok()?;
    // A first request can resolve the registered server session from its
    // environment/PID mapping. Public registration must never rebind it.
    if !already_bound {
        let _ = core.bind_agent_identity(id.clone(), AgentIdentitySource::ServerInternal);
    }
    if !core.has_server_internal_identity(&id) { return None; }
    let agents = core.open_agent_store().ok()?;
    let agent = agents.get(&id).ok()?;
    Some((agents, agent))
}

/// G-113 / cas-d800: train and CI-retry authority read the caller's heartbeat,
/// but a supervisor that only makes MCP calls never ran the daemon tick that
/// refreshes it. Any call from the authenticated caller is proof of life.
fn refresh_caller_heartbeat(core: &CasCore, tool: &str, action: &str) {
    if is_lifecycle_call(tool, action) { return; }
    {
        let Ok(mut state) = core.worker_mcp_activity.lock() else { return };
        if state.last_heartbeat_at.is_some_and(|at| at.elapsed() < MCP_HEARTBEAT_INTERVAL) { return; }
        state.last_heartbeat_at = Some(std::time::Instant::now());
    }
    let refreshed = authenticated_caller(core)
        .is_some_and(|(agents, agent)| agents.heartbeat(&agent.id).is_ok());
    if !refreshed
        && let Ok(mut state) = core.worker_mcp_activity.lock() {
        state.last_heartbeat_at = None;
    }
}

/// Activity belongs to this server's authenticated caller, never a subject
/// named by a tool payload. Heartbeat/registration telemetry is not progress.
fn record_worker_mcp_activity(core: &CasCore, tool: &str, action: &str) {
    use cas_types::{AgentRole, AgentStatus, Event, EventEntityType, EventType};
    if is_lifecycle_call(tool, action) { return; }
    let Some(mut permit) = WorkerMcpActivityPermit::acquire(core) else { return };
    let Some((_, agent)) = authenticated_caller(core) else { return };
    let id = agent.id.clone();
    if agent.role != AgentRole::Worker {
        // Standard is a bootstrap role: registration can reconcile the same
        // caller to Worker after this request. Only stable factory roles cache.
        permit.not_worker = matches!(agent.role, AgentRole::Supervisor | AgentRole::Director);
        return;
    }
    if !matches!(agent.status, AgentStatus::Active | AgentStatus::Idle) {
        return;
    }
    if let Ok(events) = crate::store::open_event_store(&core.cas_root) {
        let event = Event::new(EventType::WorkerActivity, EventEntityType::Agent, &id,
            format!("MCP activity: {tool} {action}"))
            .with_session(&id)
            .with_metadata(serde_json::json!({"source":"mcp_dispatch", "tool":tool, "action":action}));
        match events.record(&event) {
            Ok(_) => permit.recorded = true,
            Err(error) => tracing::debug!(%error, "worker MCP activity could not be recorded"),
        }
    }
}

#[allow(clippy::manual_async_fn)]
impl ServerHandler for CasService {
    fn get_info(&self) -> ServerConfig {
        let mut info = ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .enable_resources_list_changed()
                .enable_prompts()
                .build(),
        );
        info.protocol_version = MCP_PROTOCOL_VERSION;
        info.server_info = Implementation::new("cas", env!("CARGO_PKG_VERSION"))
            .with_title("Coding Agent System")
            .with_description("Unified context system for AI agents: persistent memory, tasks, rules, and skills across sessions.");
        info.instructions = Some(server_instructions());
        info
    }

    fn supported_protocol_versions(&self) -> std::borrow::Cow<'static, [ProtocolVersion]> {
        std::borrow::Cow::Borrowed(ProtocolVersion::known_up_to(&MCP_PROTOCOL_VERSION))
    }

    fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = Result<ListResourcesResult, rmcp::ErrorData>> + Send + '_
    {
        async move {
            let start = std::time::Instant::now();
            info!(method = "resources/list", "MCP resources/list START");
            if let Ok(mut peer_guard) = self.inner.peer.write() {
                if peer_guard.is_none() {
                    *peer_guard = Some(context.peer.clone());
                }
            }

            let resources = self.inner.build_resources();
            info!(
                method = "resources/list",
                count = resources.len(),
                elapsed_ms = start.elapsed().as_millis() as u64,
                "MCP resources/list DONE"
            );
            Ok(ListResourcesResult::with_all_items(resources))
        }
    }

    fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = Result<ReadResourceResponse, rmcp::ErrorData>> + Send + '_
    {
        async move {
            let content = self.inner.read_resource_content(&request.uri)?;
            Ok(ReadResourceResult::new(vec![ResourceContents::text(content, &request.uri)]).into())
        }
    }

    fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = Result<ListPromptsResult, rmcp::ErrorData>> + Send + '_
    {
        async move {
            Ok(ListPromptsResult::with_all_items(CasCore::build_prompts()))
        }
    }

    fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = Result<GetPromptResponse, rmcp::ErrorData>> + Send + '_
    {
        async move {
            let args: HashMap<String, String> = request
                .arguments
                .unwrap_or_default()
                .into_iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k, s.to_string())))
                .collect();
            self.inner.get_prompt_content(&request.name, &args).map(Into::into)
        }
    }

    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = Result<ListToolsResult, rmcp::ErrorData>> + Send + '_
    {
        async move {
            let start = std::time::Instant::now();
            info!(method = "tools/list", "MCP tools/list START");
            let role = std::env::var("CAS_AGENT_ROLE").unwrap_or_default();
            let tools = super::tool_schema::mark_always_loaded(self.tool_definitions(), &role);
            info!(
                method = "tools/list",
                count = tools.len(),
                elapsed_ms = start.elapsed().as_millis() as u64,
                "MCP tools/list DONE"
            );
            // GH #2128: the daemon holds this worker's first wake until its tools are listed.
            crate::factory_tools_ready::note_tools_listed(&self.inner.cas_root, &context.id.to_string());

            Ok(ListToolsResult::with_all_items(tools))
        }
    }

    fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = Result<CallToolResponse, rmcp::ErrorData>> + Send + '_
    {
        async move {
            let start = std::time::Instant::now();
            let tool_name = request.name.clone();
            let request_id = format!("{}", context.id);
            // Keep enough of the request to distinguish a committed task close
            // from an unknown write when the response deadline wins the race.
            // `ToolCallContext` consumes `request` below.
            let timeout_arguments = request.arguments.clone();
            let caller_tool_use =
                claude_tool_use_id(request.meta.as_deref()).or_else(|| claude_tool_use_id(Some(&*context.meta)));
            info!(method = "tools/call", tool = %tool_name, id = %request_id, "MCP call_tool START");
            // cas-b1dd: the handler owns its service clone so it can outlive an
            // early answer; a deadline never drops work past its commit.
            let service = self.clone();
            let handler = tracing::Instrument::instrument(
                async move {
                    let arguments = request.arguments.clone();
                    let tool = request.name.to_string();
                    let actor = service.inner.get_registered_agent_id_read_only().ok()
                        .and_then(|id| service.inner.open_agent_store().ok()?.get(&id).ok())
                        .map(|agent| crate::agent_model::AgentModel::from_agent(&agent));
                    let tcc = rmcp::handler::server::tool::ToolCallContext::new(
                        &service, request, context,
                    );
                    let result = dispatch_tool(&service, tcc).await;
                    crate::gates::facts::observe_tool_result_as(
                        &service.inner.cas_root, arguments.as_ref(), &result,
                        actor.as_ref(), Some(&tool),
                    );
                    result
                },
                tracing::Span::current(),
            );

            let budget = std::time::Duration::from_secs(55);
            let result = self
                .call_with_deadline_and_grace(
                    &tool_name,
                    timeout_arguments.as_ref(),
                    budget,
                    response_grace(&tool_name, timeout_arguments.as_ref()),
                    handler,
                )
                .await;
            let remaining = budget.saturating_sub(start.elapsed());
            self.append_factory_context_for_caller(
                result,
                remaining.min(std::time::Duration::from_millis(500)),
                caller_tool_use,
            )
            .await
            .map(Into::into)
        }
    }
}

/// Run the named route directly. `ToolRouter::call` turns an argument
/// deserialization failure into an `isError` tool result; Cassy has always
/// answered it with a JSON-RPC invalid-params error, which callers rely on.
async fn dispatch_tool(
    service: &CasService,
    context: rmcp::handler::server::tool::ToolCallContext<'_, CasService>,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    let router = &service.tool_router;
    let name = context.name().to_owned();
    let route = router
        .map
        .get(name.as_str())
        .filter(|_| !router.is_disabled(&name))
        .ok_or_else(|| rmcp::ErrorData::invalid_params("tool not found", None))?;
    (route.call)(context).await.and_then(completed_tool_call)
}

/// Cassy tools always answer inline: none asks the client for input or
/// materializes a task, so any other response is a server bug.
fn completed_tool_call(
    response: CallToolResponse,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    match response {
        CallToolResponse::Complete(result) => Ok(result),
        other => Err(rmcp::ErrorData::internal_error(
            format!("tool returned a non-inline response: {other:?}"),
            None,
        )),
    }
}

/// cas-badb (GH #1302): Claude Code tags every MCP call with the id of the
/// `tool_use` that issued it. Subagents share the parent's MCP server, so this
/// id is the only per-call evidence of who is calling.
fn claude_tool_use_id(meta: Option<&rmcp::model::MetaObject>) -> Option<String> {
    meta?
        .get("claudecode/toolUseId")?
        .as_str()
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

/// Whether `tool_use_id` was issued by the session's own top-level turn: a
/// non-sidechain assistant record in its main transcript. A subagent's calls
/// are written to `<session>/subagents/` (or, in older builds, as sidechain
/// records), so they never match. Claude flushes the record about 50-100 ms
/// after the call starts; wait up to `wait` for it.
fn top_level_tool_use(transcript: &std::path::Path, tool_use_id: &str, wait: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + wait;
    loop {
        if transcript_tail_has_top_level_tool_use(transcript, tool_use_id) {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

fn transcript_tail_has_top_level_tool_use(transcript: &std::path::Path, tool_use_id: &str) -> bool {
    const TAIL: u64 = 512 * 1024;
    let Some((_, tail)) = super::worker_liveness::read_jsonl_tail(transcript, TAIL) else {
        return false;
    };
    tail.lines()
        .filter(|line| line.contains(tool_use_id))
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .any(|record| {
            record["type"] == "assistant"
                && record["isSidechain"] != true
                && record["message"]["content"].as_array().is_some_and(|content| {
                    content
                        .iter()
                        .any(|block| block["type"] == "tool_use" && block["id"] == tool_use_id)
                })
        })
}

/// This MCP process belongs to the caller's cwd/account. A supervisor has no
/// worker clone, so worker-status's conventional worktree path is unsuitable.
fn caller_transcript_path(agent: &crate::types::Agent) -> Option<std::path::PathBuf> {
    if super::factory_ops::worker_cli_from_agent(agent) != cas_mux::SupervisorCli::Claude {
        return None;
    }
    let cwd = std::env::current_dir().ok()?;
    let slug: String = cwd
        .to_string_lossy()
        .chars()
        .map(|c| if matches!(c, '/' | '.') { '-' } else { c })
        .collect();
    let account = agent
        .metadata
        .get("worker_account_dir")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("CLAUDE_CONFIG_DIR").map(std::path::PathBuf::from))
        .or_else(|| dirs::home_dir().map(|home| home.join(".claude")))?;
    let session = agent.cc_session_id.as_deref().unwrap_or(&agent.id);
    let path = account
        .join("projects")
        .join(slug)
        .join(format!("{session}.jsonl"));
    path.is_file().then_some(path)
}

/// cas-b1dd: once a request's terminal task mutation has committed (a close's
/// Closed write, a note append), the caller is answered after at most this
/// much more post-commit work; the rest finishes in the background.
const POST_COMMIT_GRACE: std::time::Duration = std::time::Duration::from_secs(15);

fn response_grace(tool: &str, arguments: Option<&serde_json::Map<String, serde_json::Value>>) -> std::time::Duration {
    let action = arguments.and_then(|args| args.get("action")).and_then(serde_json::Value::as_str);
    if matches!((tool, action), ("factory", Some("worktree_merge")) | ("task", Some("close"))) {
        std::time::Duration::ZERO
    } else if matches!((tool, action), ("verification", Some("add"))) {
        std::time::Duration::from_secs(1)
    } else {
        POST_COMMIT_GRACE
    }
}
// Receipt validation and persistence are already complete. Give fast closes a
// short chance to return inline without making a batch wait on selector work.
const BATCH_RECEIPT_POST_COMMIT_GRACE: std::time::Duration = std::time::Duration::from_secs(1);

type ToolResult = Result<rmcp::model::CallToolResult, rmcp::ErrorData>;

/// cas-3b81: the note label carrying a late close's final outcome.
const LATE_CLOSE_NOTE_MARKER: &str = "CLOSE_OUTCOME";
/// cas-3937: marks a task note recording work that finished after a
/// COMMITTED early answer.
const POST_COMMIT_NOTE_MARKER: &str = "POST_COMMIT_OUTCOME";

fn first_tool_text(result: &rmcp::model::CallToolResult) -> Option<&str> {
    result.content.iter().find_map(|content| match content {
        rmcp::model::ContentBlock::Text(text) => Some(text.text.as_str()),
        _ => None,
    })
}

fn committed_task_answer(
    receipt: &super::mutation_receipt::Receipt,
    description: &str,
) -> rmcp::model::CallToolResult {
    let (followup, kind) = match receipt.action() {
        "start" => (
            "Assignment accepted. Start follow-up continues in the background; read task notes for START CONTEXT and close checks when it finishes. Do not retry start.".to_string(),
            "start_context",
        ),
        "close" => (
            "Remaining close follow-up continues in the background; read task notes for its outcome. Do not retry.".to_string(),
            "close_outcome",
        ),
        action => (
            format!("Remaining {action} follow-up continues in the background; read task notes for its outcome. Do not retry."),
            "task_notes",
        ),
    };
    let recovery = receipt.task_id().map(|id| serde_json::json!({
        "kind": kind, "tool": "task",
        "arguments": {"action": "notes", "id": id, "offset": 0, "limit": 1600},
    }));
    let hint = receipt.task_id().map(|id| format!(
        "\nRead: task action=notes id={id} offset=0 limit=1600"
    )).unwrap_or_default();
    let mut answer = rmcp::model::CallToolResult::success(vec![rmcp::model::ContentBlock::text(format!(
        "COMMITTED: {description}. {followup}{hint}\nTiming (inclusive, + running): {}",
        receipt.timings(),
    ))]);
    answer.structured_content = Some(serde_json::json!({
        "mutation_outcome": "COMMITTED", "action": receipt.action(),
        "task_id": receipt.task_id(), "recovery": recovery,
    }));
    answer
}

fn refusal_text(joined: &Result<ToolResult, tokio::task::JoinError>) -> Option<&str> {
    match joined {
        Ok(Ok(result)) if result.is_error == Some(true) => first_tool_text(result),
        Ok(Err(error)) => Some(&error.message),
        _ => None,
    }
}

fn peer_publication_failed(joined: &Result<ToolResult, tokio::task::JoinError>) -> bool {
    matches!(joined, Ok(Ok(result)) if result.structured_content.as_ref()
        .and_then(|v| v["code"].as_str()) == Some("park_publication_failed"))
}

/// First line of a late close's answer, bounded for a task note.
pub(super) fn late_close_summary(joined: &Result<ToolResult, tokio::task::JoinError>) -> String {
    let text = match joined {
        Ok(Ok(result)) => {
            let text = first_tool_text(result).unwrap_or_default();
            if result.is_error == Some(true) {
                // The refusal body (offending claim and remedy) is what the
                // caller needs; the first line is only its heading.
                let body = text.split_whitespace().collect::<Vec<_>>().join(" ");
                let mut cap = 600.min(body.len());
                while !body.is_char_boundary(cap) {
                    cap -= 1;
                }
                let ellipsis = if cap < body.len() { "…" } else { "" };
                return format!("refused: {}{ellipsis}", &body[..cap]);
            } else {
                text.to_owned()
            }
        }
        Ok(Err(error)) => format!("error: {}", error.message),
        Err(error) => format!("handler ended abnormally: {error}"),
    };
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("(no output)");
    let mut summary: String = line.chars().take(300).collect();
    if line.chars().count() > 300 {
        summary.push('…');
    }
    summary
}

/// Post-commit duration of a request, logged when it is long enough to matter
/// (cas-b1dd): the stage the 55s deadline used to hide.
fn log_post_commit(tool: &str, receipt: &super::mutation_receipt::Receipt, how: &str) {
    if let Some(at) = receipt.terminal.get() {
        let post_commit = at.elapsed();
        if post_commit.as_millis() >= 1_000 {
            info!(tool, action = receipt.action(), task_id = receipt.task_id().unwrap_or_default(), post_commit_ms = post_commit.as_millis() as u64, how, "MCP post-commit work");
        }
    }
}

impl CasService {
    /// cas-3937: a factory request run through the MCP response budget
    /// and post-commit grace, as a real tool call is, so integration tests
    /// can drive slow post-commit work through the real handler.
    #[doc(hidden)]
    pub async fn factory_with_budget_for_testing(
        &self,
        req: cas_mcp::types::CoordinationRequest,
        budget: std::time::Duration,
        grace: std::time::Duration,
    ) -> ToolResult {
        let arguments = serde_json::to_value(&req)
            .ok()
            .and_then(|value| value.as_object().cloned());
        let service = self.clone();
        self.call_with_deadline_and_grace(
            "factory",
            arguments.as_ref(),
            budget,
            grace,
            async move {
                service
                    .factory(rmcp::handler::server::wrapper::Parameters(req))
                    .await
            },
        )
        .await
    }

    /// The deadline alone, with no early post-commit answer.
    #[cfg(test)]
    pub(crate) async fn call_with_deadline<F>(
        &self,
        tool_name: &str,
        arguments: Option<&serde_json::Map<String, serde_json::Value>>,
        budget: std::time::Duration,
        future: F,
    ) -> ToolResult
    where
        F: std::future::Future<Output = ToolResult> + Send + 'static,
    {
        let no_grace = budget.saturating_add(std::time::Duration::from_secs(3600));
        self.call_with_deadline_and_grace(tool_name, arguments, budget, no_grace, future)
            .await
    }

    pub(crate) async fn call_with_deadline_and_grace<F>(
        &self,
        tool_name: &str,
        arguments: Option<&serde_json::Map<String, serde_json::Value>>,
        budget: std::time::Duration,
        grace: std::time::Duration,
        future: F,
    ) -> ToolResult
    where
        F: std::future::Future<Output = ToolResult> + Send + 'static,
    {
        let action = arguments
            .and_then(|args| args.get("action"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let registration = tool_name == "coordination" && matches!(action, "register" | "session_start");
        let continuation_id = registration.then(|| uuid::Uuid::new_v4().to_string());
        let send = tool_name == "coordination" && matches!(action, "message" | "interrupt");
        let merge = tool_name == "factory" && action == "worktree_merge";
        let merge_deadline = merge.then(|| tokio::time::Instant::now() + budget.min(std::time::Duration::from_secs(5)));
        let spawn = tool_name == "factory" && action == "spawn_workers";
        // cas-c475 (GH #2323): a record slower than the budget answered a bare UNKNOWN.
        let record = tool_name == "factory" && action == "record_test_receipt";
        // Candidate/Git/CI waits have separate local bounds, not a bound on
        // their combined duration. Persist before starting non-cancellable work.
        let durable_receipt = if merge || spawn || record {
            use super::merge_response::Kind;
            let (kind, operation, name) = if spawn { (Kind::Spawn, "Spawn", "spawn") }
                else if record { (Kind::Record, "Test receipt", "record") }
                else { (Kind::Merge, "Merge", "merge") };
            let admit = if let Some(deadline) = merge_deadline {
                let root = self.inner.cas_root.clone();
                let args = arguments.cloned();
                let result = tokio::time::timeout_at(deadline, tokio::task::spawn_blocking(move ||
                    super::merge_response::MutationResponseReceipt::begin(&root, args.as_ref(), kind)
                )).await;
                match result {
                    Ok(Ok(admit)) => admit,
                    Ok(Err(error)) => Err(std::io::Error::other(error)),
                    Err(_) => return Err(rmcp::ErrorData::internal_error(
                        "Merge receipt admission exceeded the response budget. This request started no merge.",
                        Some(serde_json::json!({"mutation_outcome":"NOT_STARTED"})))),
                }
            } else {
                super::merge_response::MutationResponseReceipt::begin(&self.inner.cas_root, arguments, kind)
            };
            match admit.map_err(|error| rmcp::ErrorData {
                    code: if error.kind() == std::io::ErrorKind::InvalidInput {
                        rmcp::model::ErrorCode::INVALID_PARAMS
                    } else { rmcp::model::ErrorCode::INTERNAL_ERROR },
                    message: format!("{operation} receipt could not be persisted; no {name} started: {error}").into(),
                    data: None,
                })? {
                super::merge_response::Admission::Start(receipt) => Some(receipt),
                super::merge_response::Admission::Replay(answer) => return Ok(answer),
            }
        } else { None };
        let grace = if tool_name == "verification" && action == "batch_receipt" {
            grace.min(BATCH_RECEIPT_POST_COMMIT_GRACE)
        } else {
            grace
        };
        // Before spawning the handler: a call in flight is already activity.
        // This universal boundary also covers factory and proxy tool calls.
        let merge_caller = if merge { Some(self.inner.clone()) } else {
            refresh_caller_heartbeat(&self.inner, tool_name, action);
            record_worker_mcp_activity(&self.inner, tool_name, action);
            None
        };
        let task_id_key = if tool_name == "verification" || spawn || merge { "task_id" } else { "id" };
        let task_id = arguments
            .and_then(|args| args.get(task_id_key))
            .and_then(serde_json::Value::as_str);
        let receipt = super::mutation_receipt::Receipt::new(tool_name, action, task_id);
        if merge && let Some(durable) = &durable_receipt {
            let _ = receipt.merge_response.set(durable.clone());
        }
        let close_guard = if tool_name == "task" && action == "close" {
            super::close_continuation::worker_close_guard(self).map_err(|error|
                Self::error(rmcp::model::ErrorCode::INVALID_REQUEST, error))?
        } else { None };
        let handler_close_guard = close_guard.clone();
        let tool_work = self.tool_work.permit();
        let start = std::time::Instant::now();
        if tool_name == "task" && action == "close" {
            let reserve = std::time::Duration::from_secs(2).min(budget / 10);
            let _ = receipt.close_gate_deadline.set(crate::bounded_process::Deadline::after(budget - reserve));
        }
        let mut handle = tokio::spawn(super::mutation_receipt::scope(receipt.clone(), async move {
            let _tool_work = tool_work;
            let _close_guard = handler_close_guard;
            #[cfg(all(target_os = "linux", target_env = "gnu"))]
            let _memory_call = crate::mcp::server::memory::Call::started();
            if registration || merge || spawn {
                // Aborting an async task cannot cancel synchronous startup or
                // SQLite work. Keep runtime workers free to answer on time.
                let future = Box::pin(future);
                super::mutation_receipt::run_on_blocking_pool(async move {
                    if let Some(core) = merge_caller {
                        let _phase = super::mutation_receipt::phase("caller_activity");
                        refresh_caller_heartbeat(&core, "factory", "worktree_merge");
                        record_worker_mcp_activity(&core, "factory", "worktree_merge");
                    }
                    future.await
                }).await.unwrap_or_else(|error| {
                    if merge {
                        super::mutation_receipt::merge_outcome_unconfirmed();
                    }
                    Err(rmcp::ErrorData::internal_error(format!("Tool handler ended abnormally: {error}"), None))
                })
            } else {
                future.await
            }
        }));
        let deadline = tokio::time::Instant::from_std(start + budget);
        let post_commit_grace = {
            let receipt = receipt.clone();
            async move {
                loop {
                    if let Some(at) = receipt.terminal.get() {
                        tokio::time::sleep_until(tokio::time::Instant::from_std(*at + grace)).await;
                        return;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            }
        };
        if let Some(deadline) = merge_deadline {
            return durable_receipt.expect("merge receipt admitted")
                .wait_merge(self.clone(), handle, receipt, deadline, post_commit_grace).await;
        }
        enum Won {
            Handler(Result<ToolResult, tokio::task::JoinError>),
            Grace,
            Deadline,
        }
        let won = tokio::select! {
            biased;
            joined = &mut handle => Won::Handler(joined),
            // A confirmed terminal commit outranks an expiring budget. Its
            // receipt is a success even if both became observable together.
            () = post_commit_grace => Won::Grace,
            () = tokio::time::sleep_until(deadline) => Won::Deadline,
        };
        match won {
            Won::Handler(joined) => {
                // A fast post-park publication failure owes the same durable
                // retry as a close that already answered COMMITTED.
                if tool_name == "task" && action == "close" && peer_publication_failed(&joined)
                    && let Some(task_id) = task_id
                {
                    let continuation = super::close_continuation::LateClose::begin(self, task_id)
                        .map_err(|error| Self::error(rmcp::model::ErrorCode::INTERNAL_ERROR, error))?;
                    let note = late_close_summary(&joined);
                    let recorded = tokio::task::spawn_blocking(move || continuation.finish(note, true, true)).await;
                    if !matches!(recorded, Ok(Ok(()))) {
                        warn!(?recorded, "Park publication retained for daemon recovery");
                    }
                }
                if let Some(durable) = &durable_receipt {
                    let saved = durable.finish(&joined, &receipt, None);
                    if let Err(error) = saved {
                        warn!(%error, "Outcome receipt could not be updated");
                    }
                    if receipt.spawn.get().is_some()
                        && !matches!(&joined, Ok(Ok(result)) if result.is_error != Some(true))
                    {
                        return Ok(durable.answer(&receipt));
                    }
                }
                let elapsed = start.elapsed();
                if elapsed.as_secs() >= 5 {
                    info!(tool = tool_name, elapsed_ms = elapsed.as_millis() as u64, "MCP slow request");
                }
                log_post_commit(tool_name, &receipt, "returned");
                match joined {
                    Ok(mut result) => {
                        let timings = receipt.timings();
                        if !timings.is_empty() && action == "close"
                            && let Ok(answer) = &mut result
                        {
                            answer.content.push(rmcp::model::ContentBlock::text(format!("Timing (inclusive): {timings}")));
                        }
                        result
                    },
                    Err(error) => Err(rmcp::ErrorData {
                        code: rmcp::model::ErrorCode::INTERNAL_ERROR,
                        message: format!("Tool '{tool_name}' handler ended abnormally: {error}").into(),
                        data: None,
                    }),
                }
            }
            Won::Grace => {
                if let Some(durable) = durable_receipt {
                    let answer = durable.answer(&receipt);
                    durable.watch(self.clone(), handle, receipt);
                    return Ok(answer);
                }
                let elapsed = start.elapsed();
                let description = receipt.outcome.get().cloned().or_else(|| receipt
                    .commit
                    .get()
                    .map(|commit| commit.description.clone()))
                    .unwrap_or_else(|| "write committed".to_string());
                warn!(tool = tool_name, action = receipt.action(), task_id = receipt.task_id().unwrap_or_default(), elapsed_ms = elapsed.as_millis() as u64, grace_ms = grace.as_millis() as u64, "MCP answered after commit; post-commit work continues");
                if let Some(id) = &continuation_id {
                    self.record_registration_outcome(handle, receipt.clone(), arguments, id.clone());
                    let mut answer = rmcp::model::CallToolResult::success(vec![rmcp::model::ContentBlock::text(format!(
                        "COMMITTED: {description}. Registration follow-up continues; its final outcome will appear in your inbox. Continuation: {id}. Do not retry."
                    ))]);
                    answer.structured_content = Some(serde_json::json!({
                        "mutation_outcome": "COMMITTED", "continuation_id": id,
                    }));
                    return Ok(answer);
                }
                if tool_name == "task" && receipt.action() == "close" {
                    return self.close_continuation_answer(handle, receipt, start, budget);
                } else if !matches!(
                    (tool_name, receipt.action()),
                    ("verification", "batch_receipt" | "add")
                ) {
                    let watcher_receipt = receipt.clone();
                    let tool = tool_name.to_string();
                    tokio::spawn(async move {
                        let _ = handle.await;
                        log_post_commit(&tool, &watcher_receipt, "finished in the background");
                    });
                } else {
                    self.record_post_commit_outcome(handle, receipt.clone(), arguments, start);
                }
                if tool_name != "task" {
                    return Ok(rmcp::model::CallToolResult::success(vec![rmcp::model::ContentBlock::text(format!(
                        "COMMITTED: `{tool_name} action={action}` write committed ({description}). \
                         Remaining work continues in the background; its outcome is in task notes. Do not retry.",
                        action = receipt.action(),
                    ) + &format!("\nTiming (inclusive, + running): {}", receipt.timings()))]));
                }
                Ok(committed_task_answer(&receipt, &description))
            }
            Won::Deadline => {
                if let Some(durable) = durable_receipt {
                    let answer = durable.answer(&receipt);
                    durable.watch(self.clone(), handle, receipt);
                    return Ok(answer);
                }
                // A terminal start is already accepted, even if the total
                // response budget wins before its post-commit grace expires.
                if tool_name == "task" && action == "start" && receipt.terminal.get().is_some() {
                    let description = receipt.outcome.get().cloned()
                        .or_else(|| receipt.commit.get().map(|commit| commit.description.clone()))
                        .unwrap_or_else(|| "start committed".into());
                    let answer = committed_task_answer(&receipt, &description);
                    tokio::spawn(async move {
                        let _ = handle.await;
                        log_post_commit("task", &receipt, "finished in the background");
                    });
                    return Ok(answer);
                }
                let elapsed = start.elapsed();
                let commit = receipt.commit.get();
                // cas-cd0f (GH #2187): an uncommitted send keeps running under a
                // continuation the caller can query, instead of being aborted
                // mid-write behind a bare UNKNOWN with no identifier.
                let continuation_id = continuation_id.or_else(|| (send && commit.is_none())
                    .then(|| format!("{SEND_CONTINUATION_PREFIX}{}", uuid::Uuid::new_v4())));
                // cas-24d8: a close commits intermediate writes (a gate note,
                // a parked anchor) long before its Closed write. Reporting
                // those as COMMITTED told the supervisor a close was done
                // while the task was still awaiting_merge. Only the terminal
                // write makes a close committed; until then it is running.
                //
                // cas-3b81 (GH #1142): the same holds when nothing has
                // committed yet. The close runs on the blocking pool and
                // cannot be cancelled, so "UNKNOWN" was followed by a late
                // Closed write or refusal nobody saw. It keeps running, and
                // its final outcome is recorded on the task as a note.
                let task_close = tool_name == "task"
                    && receipt.action() == "close"
                    && receipt.task_id().is_some();
                if task_close {
                    if receipt.terminal.get().is_none()
                        && let Some(gate) = receipt.refuse_running_delivery_gate()
                    {
                        let refusal = crate::gates::tag(gate, format!(
                            "CLOSE GATE TIMED OUT: {}. No close or park was authorized. Retry close.",
                            crate::gates::find(gate).expect("registered delivery gate").title,
                        ));
                        return Ok(rmcp::model::CallToolResult::error(vec![rmcp::model::ContentBlock::text(refusal)]));
                    }
                    return self.close_continuation_answer(handle, receipt, start, budget);
                }
                if let Some(id) = &continuation_id {
                    self.record_registration_outcome(handle, receipt.clone(), arguments, id.clone());
                } else if commit.is_some()
                    && matches!((tool_name, receipt.action()), ("verification", "batch_receipt" | "add"))
                {
                    // cas-3937 review: committed, still running; keep its result.
                    self.record_post_commit_outcome(handle, receipt.clone(), arguments, start);
                } else if commit.is_none() {
                    // Nothing committed: cancel as before, so an UNKNOWN answer
                    // is not followed by a late write the caller never sees.
                    handle.abort();
                }
                // Full task history can outlive the response budget. Give read-only
                // callers an executable bounded request rather than a blind retry.
                // A notes append is a mutation, even with read options attached.
                let read_recovery = if commit.is_none() && tool_name == "task"
                    && (matches!(action, "show" | "get") || (action == "notes"
                        && arguments.is_some_and(|args| args.get("notes").is_none_or(serde_json::Value::is_null))))
                {
                    arguments.and_then(|args| {
                        let id = args.get("id")?.as_str()?;
                        let offset = args.get("offset").and_then(serde_json::Value::as_u64).unwrap_or(0);
                        let limit = args.get("limit").and_then(serde_json::Value::as_u64).unwrap_or(1600).clamp(4, 1600);
                        Some(serde_json::json!({
                            "tool": "task", "arguments": {
                                "action": action, "id": id, "full": false,
                                "offset": offset, "limit": limit,
                            },
                        }))
                    })
                } else { None };
                let outcome = if read_recovery.is_some() {
                    "not applicable (the timed-out call was read-only)".to_string()
                } else if let Some(id) = continuation_id.as_ref().filter(|_| send) {
                    format!("IN_PROGRESS (the send keeps running; query coordination action=message_status id={id}, and its final outcome will appear in your inbox; do not resend)")
                } else if let Some(id) = &continuation_id {
                    format!("{} (registration keeps running; its final outcome will appear in your inbox with continuation_id={id}; do not retry)",
                        if commit.is_some() { "COMMITTED" } else { "IN_PROGRESS" })
                } else {
                    self.mutation_timeout_outcome(tool_name, arguments, commit)
                };
                let timings = receipt.timings();
                let include_timings = (tool_name == "search" && action == "search")
                    || (tool_name == "verification" && receipt.action() == "add");
                let timing_suffix = if include_timings {
                    format!(" Timing (inclusive, + running): {timings}")
                } else {
                    String::new()
                };
                let pagination_hint = read_recovery.as_ref().map(|recovery| {
                    let args = &recovery["arguments"];
                    format!(" Use pagination: task action={action} id={} full=false offset={} limit={}; follow next= from each page.",
                        args["id"].as_str().unwrap_or_default(), args["offset"], args["limit"])
                }).unwrap_or_default();
                warn!(tool = tool_name, elapsed_ms = elapsed.as_millis() as u64, budget_ms = budget.as_millis() as u64, mutation_outcome = %outcome, "MCP response deadline elapsed");
                Err(rmcp::ErrorData {
                    code: rmcp::model::ErrorCode::INTERNAL_ERROR,
                    message: format!("Tool '{tool_name}' response deadline elapsed after {:.3}s (budget {:.3}s). Mutation outcome: {outcome}.{timing_suffix}{pagination_hint}", elapsed.as_secs_f64(), budget.as_secs_f64()).into(),
                    data: Some(serde_json::json!({
                        "mutation_outcome": if continuation_id.is_some() && commit.is_none() { "IN_PROGRESS" } else if commit.is_some() { "COMMITTED" } else if read_recovery.is_some() { "NOT_APPLICABLE" } else if potentially_mutating_call(tool_name, action) { "UNKNOWN" } else { "NOT_APPLICABLE" },
                        "code": read_recovery.as_ref().map(|_| "task_read_paginate"),
                        "recovery": read_recovery,
                        "continuation_id": continuation_id,
                        "notification_id": commit.and_then(|commit| commit.notification_id),
                        "elapsed_ms": elapsed.as_millis() as u64,
                        "budget_ms": budget.as_millis() as u64,
                        "timings": if include_timings { Some(timings) } else { None },
                    })),
                })
            }
        }
    }

    /// Preserve the tool's result and attach recoverable factory mail/recall.
    /// Only the registered process identity may read its inbox or transcript.
    #[cfg(test)]
    async fn append_factory_context(
        &self,
        result: Result<rmcp::model::CallToolResult, rmcp::ErrorData>,
    ) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
        self.append_factory_context_with_budget(result, std::time::Duration::from_millis(500))
            .await
    }

    /// The registered agent this MCP process speaks for, when it is the
    /// factory identity in this process's environment.
    fn registered_factory_agent(&self) -> Option<crate::types::Agent> {
        let id = self.inner.get_registered_agent_id_read_only().ok()?;
        let agent = self.inner.open_agent_store().ok()?.get(&id).ok()?;
        let name = std::env::var("CAS_AGENT_NAME").ok()?;
        (agent.name == name).then_some(agent)
    }

    /// cas-badb (GH #1302): the response fallback reads and acknowledges the
    /// registered session's own mail, so it runs only when the call came from
    /// that session's top-level turn. A Claude call tagged with a tool-use id
    /// that its top-level transcript does not show (a subagent, such as a
    /// task-verifier, sharing this server) neither surfaces nor consumes mail,
    /// and never receives mail deferred from an earlier response.
    async fn append_factory_context_for_caller(
        &self,
        result: Result<rmcp::model::CallToolResult, rmcp::ErrorData>,
        mut budget: std::time::Duration,
        caller_tool_use: Option<String>,
    ) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
        if result.is_ok() {
            if budget.is_zero() || crate::internal_llm::is_internal_invocation() {
                return result;
            }
            let started = std::time::Instant::now();
            let wait = (budget / 2).min(std::time::Duration::from_millis(300));
            let this = self.clone();
            let lookup = tokio::task::spawn_blocking(move || {
                let Some(agent) = this.registered_factory_agent() else {
                    return false;
                };
                let Some(tool_use) = caller_tool_use else {
                    // A shared Claude server cannot attribute an untagged call
                    // to the parent. Leave its mail for a proven call or hook.
                    let claude = super::factory_ops::worker_cli_from_agent(&agent)
                        == cas_mux::SupervisorCli::Claude;
                    if claude {
                        tracing::debug!(agent_id = %agent.id, "untagged Claude call skipped parent mailbox");
                    }
                    return !claude;
                };
                caller_transcript_path(&agent)
                    .is_some_and(|path| top_level_tool_use(&path, &tool_use, wait))
            });
            let proven = tokio::time::timeout(budget, lookup).await
                .is_ok_and(|result| result.unwrap_or(false));
            if !proven {
                return result;
            }
            budget = budget.saturating_sub(started.elapsed());
        }
        self.append_factory_context_with_budget(result, budget)
            .await
    }

    async fn append_factory_context_with_budget(
        &self,
        result: Result<rmcp::model::CallToolResult, rmcp::ErrorData>,
        budget: std::time::Duration,
    ) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
        let Ok(mut output) = result else {
            return result;
        };
        if budget.is_zero() {
            return Ok(output);
        }
        // Concurrent responses never wait for another response's context lock.
        let Ok(mut pending) = self.factory_context.try_lock() else {
            return Ok(output);
        };
        if pending.is_none() {
            let this = self.clone();
            *pending = Some(tokio::task::spawn_blocking(move || {
                if crate::internal_llm::is_internal_invocation() {
                    return None;
                }
                let agent = this.registered_factory_agent()?;
                let role = match agent.role {
                    crate::types::AgentRole::Supervisor => "supervisor",
                    crate::types::AgentRole::Worker => "worker",
                    _ => return None,
                };
                let input = crate::hooks::HookInput {
                    session_id: agent.cc_session_id.clone().unwrap_or(agent.id.clone()),
                    agent_role: Some(role.into()),
                    transcript_path: caller_transcript_path(&agent)
                        .map(|path| path.to_string_lossy().into_owned()),
                    ..Default::default()
                };
                // Mail attribution remains Claude-specific. Usage resolves
                // the registered worker's own harness/account independently.
                let usage_path = input.transcript_path.as_ref().map(std::path::PathBuf::from)
                    .or_else(|| super::factory_ops::worker_transcript_path_for_agent(&this.inner.cas_root, &agent));
                let notice = super::factory_ops::worker_context_notice(
                    &this.inner.cas_root, &agent, usage_path.as_deref(),
                );
                let fallback = crate::hooks::turn_context::fallback_context(&this.inner.cas_root, &input);
                match (notice, fallback) {
                    (Some(notice), Some(mail)) => Some(format!("{notice}\n{mail}")),
                    (Some(context), None) | (None, Some(context)) => Some(context),
                    (None, None) => None,
                }
            }));
        }
        let context = match tokio::time::timeout(budget, pending.as_mut().unwrap()).await {
            Ok(result) => {
                pending.take();
                result.ok().flatten()
            }
            Err(_) => {
                // Keep the handle: fallback_context may already have consumed mail.
                // Its completed output belongs on the next successful response.
                tracing::warn!("factory response context deferred; primary tool result preserved");
                None
            }
        };
        if let Some(context) = context {
            output.content.push(rmcp::model::ContentBlock::text(context));
        }
        Ok(output)
    }

    /// Keep a non-cancellable registration, or a send answered IN_PROGRESS
    /// (cas-cd0f), and its final caller notice alive.
    fn record_registration_outcome(
        &self,
        handle: tokio::task::JoinHandle<ToolResult>,
        receipt: std::sync::Arc<super::mutation_receipt::Receipt>,
        arguments: Option<&serde_json::Map<String, serde_json::Value>>,
        continuation_id: String,
    ) {
        let session_id = arguments.and_then(|args| args.get("session_id"))
            .and_then(serde_json::Value::as_str).map(str::to_string);
        let name = arguments.and_then(|args| args.get("name"))
            .and_then(serde_json::Value::as_str).map(str::to_string)
            .or_else(|| std::env::var("CAS_AGENT_NAME").ok());
        let session = std::env::var("CAS_FACTORY_SESSION").ok();
        let service = self.clone();
        let send = continuation_id.starts_with(SEND_CONTINUATION_PREFIX);
        let live = send.then(|| {
            let live = std::sync::Arc::new(LiveSend { receipt: receipt.clone(), finished: std::sync::OnceLock::new() });
            live_sends().insert(continuation_id.clone(), live.clone());
            live
        });
        // Backend replacement must also wait for the durable outcome, rather
        // than dropping the watcher just after its registration completed.
        let work = self.tool_work.permit();
        tokio::spawn(async move {
            let _work = work;
            let joined = handle.await;
            let errored = !matches!(&joined, Ok(Ok(result)) if result.is_error != Some(true));
            // A panic or cancellation is not a clean refusal: it may follow a write.
            let refused = matches!(&joined, Ok(Err(_))) || matches!(&joined, Ok(Ok(result)) if result.is_error == Some(true));
            if let Some(live) = &live { let _ = live.finished.set(refused); }
            let summary = late_close_summary(&joined);
            let outcome = if send { finished_send_outcome(receipt.commit.get().is_some(), refused) }
                else if receipt.commit.get().is_some() { "COMMITTED" } else { "UNKNOWN" };
            let notification_id = receipt.commit.get().and_then(|commit| commit.notification_id);
            let committed = receipt.commit.get().map(|commit| commit.description.clone());
            let recorded_id = continuation_id.clone();
            let result_status = if errored { "error" } else { "ok" };
            let recorded = tokio::task::spawn_blocking(move || {
                let agents = service.inner.open_agent_store().map_err(|error| error.message.to_string())?;
                let id = service.inner.agent_id.get().and_then(Option::as_deref)
                    .or(session_id.as_deref());
                let agent = id.and_then(|id| agents.get(id).ok());
                let recipient = match agent {
                    Some(agent) => crate::supervisor_notices::Recipient::agent(&agent),
                    None => crate::supervisor_notices::Recipient {
                        id: id.map(str::to_string).or_else(|| name.clone()).unwrap_or_else(|| "operator".into()),
                        name: name.unwrap_or_else(|| "operator".into()),
                        session,
                    },
                };
                let detail = format!(
                    "coordination action={} finished after its response. Mutation outcome: {outcome}. Continuation: {continuation_id}. Result: {summary}",
                    receipt.action(),
                );
                let context = serde_json::json!({
                    "continuation_id": continuation_id, "action": receipt.action(),
                    "session_id": session_id, "agent_id": recipient.id,
                    "mutation_outcome": outcome, "result_status": result_status,
                    "notification_id": notification_id, "committed": committed,
                });
                if send {
                    crate::supervisor_notices::enqueue_keyed(
                        &service.inner.cas_root, &recipient, "send_outcome", &detail,
                        &send_outcome_key(&continuation_id), Some(context),
                    )
                } else {
                    crate::supervisor_notices::enqueue_with_context(
                        &service.inner.cas_root, &recipient, "registration_outcome", &detail,
                        &continuation_id, Some(context),
                    )
                }.map_err(|error| error.to_string())
            }).await;
            if matches!(&recorded, Ok(Ok(()))) {
                // The durable notice now answers message_status for this id.
                live_sends().remove(&recorded_id);
            } else {
                warn!(?recorded, "MCP late mutation outcome could not be queued");
            }
        });
    }

    /// A response-layer timeout cancels the handler, but a synchronous store
    /// write may have committed just before that cancellation. Never leave a
    /// caller guessing whether retrying a mutating request would duplicate it.
    /// cas-3b81 (GH #1142): a close answered IN_PROGRESS at the response
    /// deadline keeps running; when it finishes, append its outcome and the
    /// task's resulting status to the task, so the caller can determine what
    /// happened with `task action=show` instead of guessing from "UNKNOWN".
    /// Appending is an atomic SQL append, so it cannot clobber the close's
    /// own row write.
    /// cas-3937 review: a non-task call that answered COMMITTED (a merge,
    /// after its push) keeps running. When it finishes, its result is
    /// appended to the task named by its `task_id` argument, so a close that
    /// a gate refused, or that failed, after the early answer is visible.
    /// Batch receipts record the continuation on every listed task; individual
    /// close results are also persisted as BATCH_CLOSE_OUTCOME notes.
    fn record_post_commit_outcome(
        &self,
        handle: tokio::task::JoinHandle<ToolResult>,
        receipt: std::sync::Arc<super::mutation_receipt::Receipt>,
        arguments: Option<&serde_json::Map<String, serde_json::Value>>,
        start: std::time::Instant,
    ) -> tokio::task::JoinHandle<()> {
        let mut task_ids: Vec<String> = if receipt.action() == "batch_receipt" {
            arguments
                .and_then(|args| args.get("task_ids"))
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(serde_json::Value::as_str)
                .filter(|id| !id.trim().is_empty())
                .map(str::to_string)
                .collect()
        } else {
            arguments
                .and_then(|args| args.get(if receipt.action() == "close" { "id" } else { "task_id" }))
                .and_then(serde_json::Value::as_str)
                .filter(|id| !id.trim().is_empty())
                .map(str::to_string)
                .into_iter()
                .collect()
        };
        task_ids.sort();
        task_ids.dedup();
        let service = self.clone();
        tokio::spawn(async move {
            let joined = handle.await;
            let tool = match (receipt.tool(), receipt.action()) {
                ("verification", "batch_receipt" | "add") => "verification",
                (_, "close") => "task",
                _ => "factory",
            };
            log_post_commit(tool, &receipt, "finished in the background");
            // cas-3937 review: the close's own outcome, not the merge
            // answer's first line (always its CI block).
            let recorded_close = receipt
                .followup
                .lock()
                .ok()
                .and_then(|followup| followup.clone())
                .map(|text| {
                    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                    crate::mcp::tools::truncate_str(&text, 400).to_string()
                });
            // cas-3fc8: a merge that fails after its close was recorded keeps
            // both: the close's outcome and the merge's own failure.
            let merge_failed = !matches!(&joined, Ok(Ok(result)) if result.is_error != Some(true));
            let followup = match recorded_close {
                Some(close) if merge_failed => {
                    format!("{close}. The merge itself then failed: {}", late_close_summary(&joined))
                }
                Some(close) => close,
                None => late_close_summary(&joined),
            };
            let action = receipt.action().to_string();
            let result_label = if action == "add" { "Verification continuation" } else { "Close outcome" };
            let timings = receipt.timings();
            let elapsed = start.elapsed();
            let recorded = tokio::task::spawn_blocking(move || {
                let store = service.inner.open_task_store().map_err(|error| error.message.to_string())?;
                let mut failures = Vec::new();
                for task_id in task_ids {
                    let status = store
                        .get(&task_id)
                        .map(|task| task.status.to_string())
                        .unwrap_or_else(|error| format!("unreadable ({error})"));
                    let note = format!(
                        "[{}] 📝 PROGRESS {POST_COMMIT_NOTE_MARKER}: `{action}` answered COMMITTED before its remaining work finished; that work finished after {:.1}s; task status now `{status}`. {result_label}: {followup}. Timing (inclusive): {timings}",
                        chrono::Utc::now().format("%Y-%m-%d %H:%M"),
                        elapsed.as_secs_f64(),
                    );
                    if let Err(error) = store.append_note(&task_id, &note) {
                        failures.push(format!("{task_id}: {error}"));
                    }
                }
                if !failures.is_empty() {
                    return Err(failures.join("; "));
                }
                Ok::<_, String>(())
            })
            .await;
            match recorded {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => warn!(error = %error, "MCP post-commit outcome not recorded"),
                Err(error) => warn!(error = %error, "MCP post-commit outcome recorder ended abnormally"),
            }
        })
    }

    /// A retained close is ordinary progress, even when its phases exceed the
    /// response budget. The journal exists before its identity is returned.
    fn close_continuation_answer(
        &self,
        handle: tokio::task::JoinHandle<ToolResult>,
        receipt: std::sync::Arc<super::mutation_receipt::Receipt>,
        start: std::time::Instant,
        budget: std::time::Duration,
    ) -> ToolResult {
        let outcome = if receipt.terminal.get().is_some() { "COMMITTED" } else { "IN_PROGRESS" };
        let description = receipt.outcome.get().map(|value| format!("{value}. ")).unwrap_or_default();
        let (continuation_id, _) = self.record_late_close_outcome(handle, receipt.clone(), start, budget)?;
        let task_id = receipt.task_id().expect("close continuation task id");
        let timings = receipt.timings();
        let mut answer = rmcp::model::CallToolResult::success(vec![rmcp::model::ContentBlock::text(format!(
            "{outcome}: {description}Close work continues in the background. Continuation: {continuation_id}. \
             Read `task action=show id={task_id}` for its {LATE_CLOSE_NOTE_MARKER} outcome. Do not retry.\n\
             Timing (inclusive, + running): {timings}",
        ))]);
        answer.structured_content = Some(serde_json::json!({
            "mutation_outcome": outcome, "continuation_id": continuation_id, "task_id": task_id,
            "action": receipt.action(), "recovery": {
                "kind": "close_outcome", "tool": "task",
                "arguments": {"action": "notes", "id": task_id, "offset": 0, "limit": 1600},
            },
            "elapsed_ms": start.elapsed().as_millis() as u64, "budget_ms": budget.as_millis() as u64,
            "timings": timings,
        }));
        Ok(answer)
    }

    fn record_late_close_outcome(
        &self,
        handle: tokio::task::JoinHandle<ToolResult>,
        receipt: std::sync::Arc<super::mutation_receipt::Receipt>,
        start: std::time::Instant,
        budget: std::time::Duration,
    ) -> Result<(String, tokio::task::JoinHandle<()>), rmcp::ErrorData> {
        let task_id = receipt.task_id().ok_or_else(|| Self::error(
            rmcp::model::ErrorCode::INTERNAL_ERROR, "Close continuation has no task id",
        ))?.to_string();
        // Acquire ownership before spawning: cancellation before the first
        // poll must retain both the journal and retirement accounting.
        let continuation = super::close_continuation::LateClose::begin(self, &task_id)
            .map_err(|error| Self::error(rmcp::model::ErrorCode::INTERNAL_ERROR,
                format!("Close may still be running, but its continuation journal could not be saved: {error}. Re-query task state before retrying.")))?;
        let id = continuation.id().to_owned();
        let disposition = if receipt.terminal.get().is_some() { "COMMITTED" } else { "IN_PROGRESS" };
        let service = self.clone();
        Ok((id, tokio::spawn(async move {
            let joined = handle.await;
            let elapsed = start.elapsed();
            let recorded = tokio::task::spawn_blocking(move || {
                // A checked disposition belongs to this request, unlike the row's
                // current status or the legacy error-shaped MERGE REQUIRED reply.
                let retry_peer_park = peer_publication_failed(&joined);
                // Legacy error-shaped parks carry this request's checked
                // disposition too. A typed publication failure must still
                // retain its actual failure and daemon retry ownership.
                let own_outcome = receipt.outcome.get().filter(|_|
                    !retry_peer_park && matches!(&joined, Ok(Ok(_))));
                let failed = !matches!(&joined, Ok(Ok(result)) if result.is_error != Some(true)
                    || own_outcome.is_some()
                    || result.structured_content.as_ref().and_then(|v| v["code"].as_str()) == Some("parked_awaiting_merge"));
                let summary = if let Some(outcome) = own_outcome {
                    outcome.clone()
                } else if let (Some(summary), Some(detail)) =
                    (receipt.park_refusal_summary.get(), refusal_text(&joined))
                {
                    let artifacts_root = service.inner.load_config().factory().artifacts_root;
                    crate::mcp::tools::core::task::lifecycle::close_ops::gate_text::compact_receipt(
                        &service.inner.cas_root, artifacts_root.as_deref(), &task_id,
                        "late-close-refusal", summary, detail,
                    )
                    .unwrap_or_else(|error| {
                        warn!(%task_id, %error, "full late close refusal receipt unavailable");
                        format!("{summary}\nFull refusal receipt unavailable.")
                    })
                } else {
                    late_close_summary(&joined)
                };
                let note = format!(
                    "A close answered {disposition} before its handler finished (response budget {:.0}s); finished after {:.1}s. Result: {summary}. Timing (inclusive): {}",
                    budget.as_secs_f64(),
                    elapsed.as_secs_f64(),
                    receipt.timings(),
                );
                continuation.finish(note, failed, retry_peer_park)
                    .map(|_| task_id)
            })
            .await;
            match recorded {
                Ok(Ok(task_id)) => {
                    info!(task_id = %task_id, elapsed_ms = elapsed.as_millis() as u64, "MCP late close outcome recorded")
                }
                Ok(Err(error)) => warn!(error = %error, "MCP late close outcome not recorded"),
                Err(error) => {
                    warn!(error = %error, "MCP late close outcome recorder ended abnormally")
                }
            }
        })))
    }

    fn mutation_timeout_outcome(
        &self,
        tool_name: &str,
        arguments: Option<&serde_json::Map<String, serde_json::Value>>,
        commit: Option<&super::mutation_receipt::Commit>,
    ) -> String {
        if let Some(commit) = commit {
            return format!("COMMITTED ({})", commit.description);
        }
        let action = arguments
            .and_then(|args| args.get("action"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();

        if !potentially_mutating_call(tool_name, action) {
            return "not applicable (the timed-out call was read-only)".to_string();
        }

        "UNKNOWN (the response deadline elapsed before Cassy could confirm a committed write; re-query state before retrying)".to_string()
    }
}

/// cas-cd0f (GH #2187): continuation ids of sends answered IN_PROGRESS at the
/// response deadline carry this prefix, so message_status can tell them from
/// numeric notification ids and peer message ids.
pub(crate) const SEND_CONTINUATION_PREFIX: &str = "send-";

fn send_outcome_key(continuation_id: &str) -> String {
    format!("send-outcome:{continuation_id}")
}

/// A send that outlived its response, until its outcome notice is durable.
struct LiveSend {
    receipt: std::sync::Arc<super::mutation_receipt::Receipt>,
    /// Set when the handler finishes: whether it returned a refusal.
    finished: std::sync::OnceLock<bool>,
}

/// cas-cd0f review: NOT_COMMITTED needs positive evidence. Every message write
/// records its commit before any later fallible step, so only a send that
/// returned a refusal without one wrote nothing. A success, panic or
/// cancellation without one is UNKNOWN, never "safe to send again".
fn finished_send_outcome(committed: bool, refused: bool) -> &'static str {
    match (committed, refused) {
        (true, _) => "COMMITTED",
        (false, true) => "NOT_COMMITTED",
        (false, false) => "UNKNOWN",
    }
}

fn live_sends() -> std::sync::MutexGuard<'static, HashMap<String, std::sync::Arc<LiveSend>>> {
    static LIVE: std::sync::OnceLock<std::sync::Mutex<HashMap<String, std::sync::Arc<LiveSend>>>> =
        std::sync::OnceLock::new();
    LIVE.get_or_init(Default::default).lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Reconcile a send continuation without resending: the running send's own
/// receipt while it is live in this process, else its durable outcome notice.
/// No notice and no live send means this server cannot know (for example it
/// restarted mid-send), and the answer says UNKNOWN rather than guessing.
pub(crate) fn send_continuation_status(
    cas_root: &std::path::Path,
    continuation_id: &str,
) -> Result<rmcp::model::CallToolResult, String> {
    let live = live_sends().get(continuation_id).cloned();
    let (outcome, notification_id, committed) = if let Some(live) = live {
        let commit = live.receipt.commit.get();
        let outcome = match live.finished.get() {
            Some(&refused) => finished_send_outcome(commit.is_some(), refused),
            None if commit.is_some() => "COMMITTED",
            None => "IN_PROGRESS",
        };
        (outcome, commit.and_then(|commit| commit.notification_id), commit.map(|commit| commit.description.clone()))
    } else {
        let notice = crate::store::open_supervisor_queue_store(cas_root)
            .and_then(|store| Ok(store.get_by_transition_key(&send_outcome_key(continuation_id))?))
            .map_err(|error| format!("Failed to query send outcome: {error}"))?;
        let context = notice
            .and_then(|notice| serde_json::from_str::<serde_json::Value>(&notice.payload).ok())
            .map(|payload| payload["context"].clone());
        match context {
            Some(context) => (
                match context["mutation_outcome"].as_str() {
                    Some("COMMITTED") => "COMMITTED",
                    Some("NOT_COMMITTED") => "NOT_COMMITTED",
                    _ => "UNKNOWN",
                },
                context["notification_id"].as_i64(),
                context["committed"].as_str().map(str::to_string),
            ),
            None => ("UNKNOWN", None, None),
        }
    };
    let guidance = match (outcome, notification_id) {
        ("COMMITTED", Some(id)) => format!(
            "the send committed as notification_id {id}; do not resend; query message_status notification_id={id} for delivery"),
        ("COMMITTED", None) => committed.clone().unwrap_or_else(|| "the send committed; do not resend".into()),
        ("NOT_COMMITTED", _) => "the send failed without writing a message; it is safe to send it once more".into(),
        ("IN_PROGRESS", _) => "the send is still running; query again; do not resend".into(),
        _ => "no write was confirmed (the send may have finished without a receipt, or this server restarted mid-send); check the recipient's inbox before resending".into(),
    };
    let mut answer = rmcp::model::CallToolResult::success(vec![rmcp::model::ContentBlock::text(
        format!("Send {continuation_id}: {outcome}: {guidance}."),
    )]);
    answer.structured_content = Some(serde_json::json!({
        "continuation_id": continuation_id,
        "mutation_outcome": outcome,
        "notification_id": notification_id,
        "committed": committed,
    }));
    Ok(answer)
}

pub(crate) fn potentially_mutating_call(tool_name: &str, action: &str) -> bool {
    match tool_name {
        "task" => !matches!(
            action,
            "show" | "list" | "ready" | "blocked" | "dep_list" | "available" | "mine"
        ),
        "memory" => !matches!(action, "get" | "list" | "recent"),
        // Search also has write actions (observe, feedback, entity extraction).
        // Only the known retrieval action is non-mutating for this receipt.
        "search" => action != "search",
        "factory" => !matches!(
            action,
            "worker_status"
                | "worker_activity"
                | "epic_status"
                | "gc_report"
                | "server_list"
                | "agent_list"
                | "lease_history"
                | "loop_status"
                | "queue_peek"
                | "worktree_list"
                | "worktree_show"
                | "worktree_status"
                | "db_branch_show"
        ),
        // A preview writes captures, never the theme.
        "theme" => !matches!(action, "read" | "preview" | "list"),
        // cas-e477: `peers` only reads the cloud agent registry.
        "coordination" => !matches!(action, "show" | "list" | "status" | "members" | "peers"),
        "rule" | "skill" | "spec" | "verification" | "system" | "team" | "pattern"
        | "knowledge" | "artifact" => !matches!(action, "show" | "list" | "status" | "members"),
        // Unknown tool/action schemas must be treated as write-capable: an
        // optimistic "not committed" answer would invite a duplicate write.
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::potentially_mutating_call;

    #[cfg(unix)]
    #[tokio::test]
    async fn worker_catalog_readiness_survives_sibling_front_exit_cas_a43b() {
        use crate::factory_tools_ready::{FRONT_PID_ENV, await_launch_listing, await_listing, path_for_test, tools_listed};
        use crate::mcp::{CasCore, CasService, daemon::pid_alive};
        use rmcp::ServiceExt;
        use std::process::Stdio;

        let mut env = crate::test_support::TestEnvGuard::temp_home();
        env.set("CAS_AGENT_ROLE", "worker");
        env.set("CAS_FACTORY_SESSION", "factory-test");
        env.set("CAS_AGENT_NAME", "worker-test");
        let first_launch = "codex-worker-test-first";
        let next_launch = "codex-worker-test-next";
        env.set("CAS_SESSION_ID", first_launch);
        let temp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let service = CasService::new(CasCore::with_daemon(root.clone(), None, None),
            #[cfg(feature = "mcp-proxy")] None);
        let ready = || tools_listed(&root, "factory-test", "worker-test", pid_alive);
        let spawn_front = || {
            crate::bounded_process::AsyncCommand::new("/bin/cat").stdin(Stdio::piped())
                .stdout(Stdio::null()).kill_on_drop(true).spawn().unwrap()
        };
        let connect = async || {
            let (client_io, server_io) = tokio::io::duplex(64 * 1024);
            let service = service.clone();
            let server = tokio::spawn(async move {
                service.serve(server_io).await.unwrap().waiting().await.unwrap();
            });
            (().serve(client_io).await.unwrap(), server)
        };

        await_launch_listing(&root, "factory-test", "worker-test", first_launch).unwrap();
        let marker = path_for_test(&root, "factory-test", "worker-test");
        let legacy_list = |pid: u32| {
            let staged = marker.with_extension(format!("pid{pid}"));
            std::fs::write(&staged, pid.to_string()).unwrap();
            std::fs::rename(staged, &marker).unwrap();
        };
        let mut primary_front = spawn_front();
        let (primary, primary_server) = connect().await;
        assert!(!ready());
        let primary_pid = primary_front.id().unwrap();
        env.set(FRONT_PID_ENV, &primary_pid.to_string());
        env.set("CAS_AGENT_NAME", "foreign-worker");
        primary.list_tools(None).await.unwrap();
        assert!(!ready());
        env.set("CAS_AGENT_NAME", "worker-test");
        assert!(primary.list_tools(None).await.unwrap().tools.iter().any(|tool| tool.name == "task"));
        assert!(ready());

        let mut sibling_front = spawn_front();
        let (sibling, sibling_server) = connect().await;
        env.set(FRONT_PID_ENV, &sibling_front.id().unwrap().to_string());
        sibling.list_tools(None).await.unwrap();
        sibling.cancel().await.unwrap();
        sibling_server.await.unwrap();
        sibling_front.kill().await.unwrap();
        primary.send_request(rmcp::model::PingRequest::default().into()).await.unwrap();
        assert!(ready(), "a listed live front must survive a sibling's exit");
        assert_eq!(std::fs::read_to_string(&marker).unwrap().parse::<u32>().unwrap(), primary_pid);

        let mut successor_front = spawn_front();
        let (successor, successor_server) = connect().await;
        let successor_pid = successor_front.id().unwrap();
        env.set(FRONT_PID_ENV, &successor_pid.to_string());
        successor.list_tools(None).await.unwrap();
        primary.cancel().await.unwrap();
        primary_server.await.unwrap();
        primary_front.kill().await.unwrap();
        assert!(ready(), "a genuinely listed successor keeps the same launch ready");

        await_launch_listing(&root, "factory-test", "worker-test", next_launch).unwrap();
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "awaiting");
        successor.list_tools(None).await.unwrap();
        assert!(!ready(), "a live predecessor's fresh catalog cannot open the next launch");
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "awaiting");
        legacy_list(successor_pid);
        assert!(!ready(), "an old writer cannot acknowledge a stamped launch");

        let mut next_front = spawn_front();
        let (next_client, next_server) = connect().await;
        let next_pid = next_front.id().unwrap();
        env.set(FRONT_PID_ENV, &next_pid.to_string());
        env.set("CAS_SESSION_ID", next_launch);
        assert!(!ready());
        next_client.list_tools(None).await.unwrap();
        assert!(ready());
        assert_eq!(std::fs::read_to_string(&marker).unwrap().parse::<u32>().unwrap(), next_pid);
        legacy_list(primary_pid);
        assert!(ready(), "a legacy writer does not replace stamped acknowledgments");

        await_listing(&root, "factory-test", "worker-test");
        assert!(!ready());
        legacy_list(successor_pid);
        assert!(ready(), "an unstamped launch still accepts a legacy listing");
        next_client.cancel().await.unwrap();
        next_server.await.unwrap();
        next_front.kill().await.unwrap();
        successor.cancel().await.unwrap();
        successor_server.await.unwrap();
        successor_front.kill().await.unwrap();
    }

    #[test]
    fn cas_4e19_authenticated_non_worker_verdict_skips_store_access_across_clones() {
        use crate::mcp::server::{AgentIdentitySource, CasCore};
        let _env = crate::test_support::TestEnvGuard::temp_home();
        for role in [cas_types::AgentRole::Supervisor, cas_types::AgentRole::Director] {
            let dir = tempfile::TempDir::new().unwrap();
            let root = crate::store::init_cas_dir(dir.path()).unwrap();
            let core = CasCore::with_daemon(root.clone(), None, None);
            let supervisor = cas_types::Agent::new_with_role("cached-supervisor".into(), "cached-supervisor".into(), role);
            core.open_agent_store().unwrap().register(&supervisor).unwrap();
            core.bind_agent_identity(supervisor.id.clone(), AgentIdentitySource::ServerInternal).unwrap();
            super::record_worker_mcp_activity(&core, "task", "notes");
            let before = cas_store::wait_budget::store_access_violations();
            {
                let _forbid = cas_store::wait_budget::forbid_store_access();
                for _ in 0..16 {
                    super::record_worker_mcp_activity(&core.clone(), "task", "notes");
                }
            }
            assert_eq!(cas_store::wait_budget::store_access_violations(), before,
                "a confirmed non-worker core must not read the store again");
            assert!(crate::store::open_event_store(&root).unwrap().list_by_type(cas_types::EventType::WorkerActivity, 100).unwrap().is_empty());

            let worker_core = CasCore::with_daemon(root.clone(), None, None);
            let worker = cas_types::Agent::new_with_role("independent-worker".into(), "independent-worker".into(), cas_types::AgentRole::Worker);
            worker_core.open_agent_store().unwrap().register(&worker).unwrap();
            worker_core.bind_agent_identity(worker.id.clone(), AgentIdentitySource::ServerInternal).unwrap();
            super::record_worker_mcp_activity(&worker_core, "task", "notes");
            assert!(crate::store::open_event_store(&root).unwrap().latest_worker_activity(&worker.id, &worker.name).unwrap().is_some(),
                "a non-worker verdict belongs only to that immutable caller core");
        }
    }

    #[test]
    fn cas_4e19_inactive_worker_verdict_is_retryable() {
        use crate::mcp::server::{AgentIdentitySource, CasCore};
        let _env = crate::test_support::TestEnvGuard::temp_home();
        let dir = tempfile::TempDir::new().unwrap();
        let root = crate::store::init_cas_dir(dir.path()).unwrap();
        let core = CasCore::with_daemon(root.clone(), None, None);
        let mut worker = cas_types::Agent::new_with_role("recovering-worker".into(), "recovering-worker".into(), cas_types::AgentRole::Worker);
        worker.status = cas_types::AgentStatus::Shutdown;
        core.open_agent_store().unwrap().register(&worker).unwrap();
        core.bind_agent_identity(worker.id.clone(), AgentIdentitySource::ServerInternal).unwrap();
        super::record_worker_mcp_activity(&core, "task", "notes");
        assert!(crate::store::open_event_store(&root).unwrap().latest_worker_activity(&worker.id, &worker.name).unwrap().is_none());
        worker.status = cas_types::AgentStatus::Active;
        core.open_agent_store().unwrap().update(&worker).unwrap();
        super::record_worker_mcp_activity(&core, "task", "notes");
        assert!(crate::store::open_event_store(&root).unwrap().latest_worker_activity(&worker.id, &worker.name).unwrap().is_some(),
            "inactive workers must not be cached as non-workers");
    }

    #[test]
    fn cas_4e19_standard_to_worker_reconciliation_records_activity() {
        use crate::mcp::server::{AgentIdentitySource, CasCore};
        use cas_types::{Agent, AgentRole};
        let _env = crate::test_support::TestEnvGuard::temp_home();
        let dir = tempfile::TempDir::new().unwrap();
        let root = crate::store::init_cas_dir(dir.path()).unwrap();
        let core = CasCore::with_daemon(root.clone(), None, None);
        let caller = Agent::new("bootstrap-worker".into(), "bootstrap-worker".into());
        core.open_agent_store().unwrap().register(&caller).unwrap();
        core.bind_agent_identity(caller.id.clone(), AgentIdentitySource::ServerInternal).unwrap();
        super::record_worker_mcp_activity(&core, "task", "notes");
        let events = crate::store::open_event_store(&root).unwrap();
        assert!(events.latest_worker_activity(&caller.id, &caller.name).unwrap().is_none());

        core.register_agent_with_hints(caller.id.clone(), caller.name.clone(), None, None,
            Some(AgentRole::Worker), AgentIdentitySource::ServerInternal).unwrap();
        assert_eq!(core.open_agent_store().unwrap().get(&caller.id).unwrap().role, AgentRole::Worker);
        super::record_worker_mcp_activity(&core.clone(), "task", "notes");
        assert!(events.latest_worker_activity(&caller.id, &caller.name).unwrap().is_some(),
            "a hook-created Standard row corrected to Worker must record MCP activity on the same core");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn cas_6eec_mcp_burst_records_one_activity_across_service_clones() {
        use crate::mcp::server::{CasCore, AgentIdentitySource};
        use crate::mcp::tools::service::CasService;
        let _env = crate::test_support::TestEnvGuard::temp_home();
        let dir = tempfile::TempDir::new().unwrap();
        let root = crate::store::init_cas_dir(dir.path()).unwrap();
        let core = CasCore::with_daemon(root.clone(), None, None);
        let worker = cas_types::Agent::new_with_role("burst-worker".into(), "burst-worker".into(), cas_types::AgentRole::Worker);
        core.open_agent_store().unwrap().register(&worker).unwrap();
        core.bind_agent_identity(worker.id.clone(), AgentIdentitySource::ServerInternal).unwrap();
        let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
        let calls = (0..16).map(|_| {
            let service = service.clone();
            tokio::spawn(async move {
                service.call_with_deadline_and_grace("task", None, std::time::Duration::from_secs(5),
                    std::time::Duration::from_secs(5), async { Ok(rmcp::model::CallToolResult::success(vec![])) }).await.unwrap();
            })
        });
        for call in futures::future::join_all(calls).await { call.unwrap(); }
        let events = crate::store::open_event_store(&root).unwrap();
        let rows = events.list_by_type(cas_types::EventType::WorkerActivity, 100).unwrap();
        assert_eq!(rows.len(), 1, "rapid concurrent MCP calls must share one throttled activity row");
        service.inner.worker_mcp_activity.lock().unwrap().last_recorded_at =
            Some(std::time::Instant::now() - std::time::Duration::from_secs(31));
        service.call_with_deadline_and_grace("task", None, std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(5), async { Ok(rmcp::model::CallToolResult::success(vec![])) }).await.unwrap();
        assert_eq!(events.list_by_type(cas_types::EventType::WorkerActivity, 100).unwrap().len(), 2,
            "activity resumes when the 30-second interval expires");
    }

    #[test]
    fn cas_6eec_activity_throttle_releases_failed_attempts_and_inflight_reservations() {
        use crate::mcp::server::{CasCore, AgentIdentitySource};
        let _env = crate::test_support::TestEnvGuard::temp_home();
        let dir = tempfile::TempDir::new().unwrap();
        let root = crate::store::init_cas_dir(dir.path()).unwrap();
        let core = CasCore::with_daemon(root.clone(), None, None);
        core.bind_agent_identity("late-worker".into(), AgentIdentitySource::ServerInternal).unwrap();
        super::record_worker_mcp_activity(&core, "task", "notes");
        assert!(core.worker_mcp_activity.lock().unwrap().last_recorded_at.is_none());
        let worker = cas_types::Agent::new_with_role("late-worker".into(), "late-worker".into(), cas_types::AgentRole::Worker);
        core.open_agent_store().unwrap().register(&worker).unwrap();
        let permit = super::WorkerMcpActivityPermit::acquire(&core).unwrap();
        assert!(super::WorkerMcpActivityPermit::acquire(&core.clone()).is_none(), "inflight reservation is shared");
        drop(permit);
        super::record_worker_mcp_activity(&core, "task", "notes");
        assert_eq!(crate::store::open_event_store(&root).unwrap().list_by_type(cas_types::EventType::WorkerActivity, 100).unwrap().len(), 1,
            "failed attempts must not silence a now-registered worker for 30s");
    }

    #[tokio::test]
    async fn cas_6eec_activity_rejects_payload_identity_and_heartbeat_or_public_registration() {
        use crate::mcp::server::{CasCore, AgentIdentitySource};
        use crate::mcp::tools::service::CasService;
        use cas_types::{Agent, AgentRole, AgentStatus};
        let _env = crate::test_support::TestEnvGuard::temp_home();
        for (index, (role, status, source, tool, action, expected)) in [
            (AgentRole::Worker, AgentStatus::Active, AgentIdentitySource::ServerInternal, "task", "notes", true),
            (AgentRole::Supervisor, AgentStatus::Active, AgentIdentitySource::ServerInternal, "task", "notes", false),
            (AgentRole::Worker, AgentStatus::Active, AgentIdentitySource::PublicRegistration, "task", "notes", false),
            (AgentRole::Worker, AgentStatus::Shutdown, AgentIdentitySource::ServerInternal, "task", "notes", false),
            (AgentRole::Worker, AgentStatus::Active, AgentIdentitySource::ServerInternal, "coordination", "heartbeat", false),
            (AgentRole::Worker, AgentStatus::Active, AgentIdentitySource::ServerInternal, "coordination", "register", false),
        ].into_iter().enumerate() {
            let dir = tempfile::TempDir::new().unwrap();
            let root = crate::store::init_cas_dir(dir.path()).unwrap();
            let core = CasCore::with_daemon(root.clone(), None, None);
            let mut caller = Agent::new_with_role(format!("caller-{index}"), format!("caller-{index}"), role);
            caller.status = status;
            core.open_agent_store().unwrap().register(&caller).unwrap();
            core.bind_agent_identity(caller.id.clone(), source).unwrap();
            let victim = Agent::new_with_role(format!("victim-{index}"), format!("victim-{index}"), AgentRole::Worker);
            core.open_agent_store().unwrap().register(&victim).unwrap();
            let args = serde_json::json!({"action": action, "id": victim.id, "target": victim.name, "session_id": victim.id});
            let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
            service.call_with_deadline_and_grace(tool, args.as_object(), std::time::Duration::from_secs(5),
                std::time::Duration::from_secs(5), async { Ok(rmcp::model::CallToolResult::success(vec![])) }).await.unwrap();
            let events = crate::store::open_event_store(&root).unwrap();
            assert_eq!(events.latest_worker_activity(&caller.id, &caller.name).unwrap().is_some(), expected, "case {index}");
            assert!(events.latest_worker_activity(&victim.id, &victim.name).unwrap().is_none(), "payload must not spoof another worker's activity");
        }
    }

    #[tokio::test]
    async fn cas_6eec_mcp_dispatch_records_its_authenticated_workers_activity() {
        use crate::mcp::tools::service::CasService;
        use rmcp::model::CallToolResult;
        let _env = crate::test_support::TestEnvGuard::temp_home();
        let dir = tempfile::TempDir::new().unwrap();
        let root = crate::store::init_cas_dir(dir.path()).unwrap();
        let core = crate::mcp::server::CasCore::with_daemon(root.clone(), None, None);
        let worker = cas_types::Agent::new_with_role("worker-session".into(), "worker".into(), cas_types::AgentRole::Worker);
        core.open_agent_store().unwrap().register(&worker).unwrap();
        core.bind_agent_identity(worker.id.clone(), crate::mcp::server::AgentIdentitySource::ServerInternal).unwrap();
        let events = crate::store::open_event_store(&root).unwrap();
        let worker_id = worker.id.clone();
        let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
        service.call_with_deadline_and_grace("task", None, std::time::Duration::from_secs(5), std::time::Duration::from_secs(5), async move {
            // A call in flight must already be visible, even before its result.
            let activity = events.latest_worker_activity(&worker_id, "worker").unwrap()
                .expect("authenticated MCP calls are worker activity");
            assert_eq!(activity.session_id.as_deref(), Some(worker_id.as_str()));
            assert_eq!(activity.event_type, cas_types::EventType::WorkerActivity);
            assert!((chrono::Utc::now() - activity.created_at).num_seconds() < 5);
            Ok(CallToolResult::success(vec![]))
        }).await.unwrap();
    }

    /// cas-d800 (G-113): a supervisor whose only activity is MCP calls reads as
    /// live to train authority once any non-lifecycle call goes through dispatch.
    #[tokio::test]
    async fn cas_d800_any_mcp_call_keeps_a_registered_supervisor_live_for_train_authority() {
        use crate::mcp::tools::service::CasService;
        use cas_types::{Agent, AgentRole};
        let _env = crate::test_support::TestEnvGuard::temp_home();
        let dir = tempfile::TempDir::new().unwrap();
        let root = crate::store::init_cas_dir(dir.path()).unwrap();
        let core = crate::mcp::server::CasCore::with_daemon(root.clone(), None, None);
        let mut supervisor = Agent::new_with_role("supervisor-session".into(), "supervisor".into(), AgentRole::Supervisor);
        supervisor.last_heartbeat = chrono::Utc::now()
            - chrono::Duration::seconds(crate::factory_supervisor_overlap::SUPERVISOR_LIVE_SECS + 120);
        let agents = core.open_agent_store().unwrap();
        agents.register(&supervisor).unwrap();
        agents.update(&supervisor).unwrap();
        core.bind_agent_identity(supervisor.id.clone(), crate::mcp::server::AgentIdentitySource::ServerInternal).unwrap();
        assert!(!crate::supervisor_notices::is_live(&agents.get(&supervisor.id).unwrap()), "fixture heartbeat must be stale");

        let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
        service.call_with_deadline_and_grace("task", None, std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(5), async { Ok(rmcp::model::CallToolResult::success(vec![])) }).await.unwrap();

        assert!(crate::supervisor_notices::is_live(&agents.get(&supervisor.id).unwrap()),
            "an MCP call from the registered supervisor must refresh the heartbeat train authority reads");
    }

    fn result_text(result: &rmcp::model::CallToolResult) -> String {
        serde_json::to_string(result).unwrap()
    }

    /// cas-b1dd: a note append commits, then post-commit work stalls. The
    /// caller is answered COMMITTED (a success, no retry invited) once the
    /// grace elapses, well inside the budget; the stalled work is not dropped
    /// and finishes in the background; the note exists exactly once.
    #[tokio::test]
    async fn stalled_post_commit_work_after_a_note_answers_committed_and_keeps_running_cas_b1dd() {
        use crate::mcp::server::CasCore;
        use crate::mcp::tools::service::CasService;
        use rmcp::handler::server::wrapper::Parameters;
        use std::sync::atomic::{AtomicBool, Ordering};
        let temp = tempfile::tempdir().unwrap();
        let core = CasCore::with_daemon(temp.path().join(".cas"), None, None);
        std::fs::create_dir_all(&core.cas_root).unwrap();
        let tasks = core.open_task_store().unwrap();
        tasks
            .add(&crate::types::Task::new("cas-note".into(), "existing".into()))
            .unwrap();
        let service = CasService::new(
            core,
            #[cfg(feature = "mcp-proxy")]
            None,
        );
        let arguments = serde_json::json!({"action":"notes", "id":"cas-note", "notes":"progress after the commit"});
        let finished = std::sync::Arc::new(AtomicBool::new(false));
        let sender = service.clone();
        let request = serde_json::from_value(arguments.clone()).unwrap();
        let done = finished.clone();
        let call = async move {
            let result = sender.task(Parameters(request)).await;
            // Post-commit work that outlives the grace (a blocked lock, the network).
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            done.store(true, Ordering::SeqCst);
            result
        };
        let started = std::time::Instant::now();
        let answered = service
            .call_with_deadline_and_grace(
                "task",
                arguments.as_object(),
                std::time::Duration::from_secs(10),
                std::time::Duration::from_millis(50),
                call,
            )
            .await
            .expect("a committed note is a success, not a tool error");
        assert!(started.elapsed() < std::time::Duration::from_secs(2), "answered within the grace, not the 10s budget");
        let text = result_text(&answered);
        assert_eq!(answered.is_error, Some(false));
        assert!(text.contains("cas-note"), "{text}");

        assert!(!finished.load(Ordering::SeqCst), "answered while post-commit work was still running");
        for _ in 0..50 {
            if finished.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(finished.load(Ordering::SeqCst), "post-commit work kept running after the answer");
        let notes = tasks.get("cas-note").unwrap().notes;
        assert_eq!(notes.matches("progress after the commit").count(), 1, "{notes}");
    }

    /// cas-b1dd: the terminal mark belongs to the close's Closed write. A
    /// close that commits and then stalls is answered COMMITTED within the
    /// grace, and the task is Closed exactly once.
    #[tokio::test]
    async fn stalled_post_commit_work_after_a_close_answers_committed_once_cas_b1dd() {
        use crate::mcp::server::CasCore;
        use crate::mcp::tools::service::CasService;
        use rmcp::handler::server::wrapper::Parameters;
        let temp = tempfile::tempdir().unwrap();
        let cas_root = temp.path().join(".cas");
        std::fs::create_dir_all(&cas_root).unwrap();
        std::fs::write(cas_root.join("config.toml"), "[verification]\nenabled = false\n").unwrap();
        let core = CasCore::with_daemon(cas_root, None, None);
        let tasks = core.open_task_store().unwrap();
        let mut task = crate::types::Task::new("cas-done".into(), "planning chore".into());
        task.task_type = crate::types::TaskType::Chore;
        task.status = crate::types::TaskStatus::InProgress;
        task.execution_note = Some("no-code".into());
        task.external_ref = Some("https://example.com/runbook".into());
        tasks.add(&task).unwrap();
        let service = CasService::new(
            core,
            #[cfg(feature = "mcp-proxy")]
            None,
        );

        // The close commits its Closed write, then its post-commit work stalls past the grace.
        let arguments = serde_json::json!({"action":"close", "id":"cas-done", "reason":"runbook updated"});
        let sender = service.clone();
        let request = serde_json::from_value(arguments.clone()).unwrap();
        let close = async move {
            let result = sender.task(Parameters(request)).await;
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            result
        };
        let answered = service
            .call_with_deadline_and_grace(
                "task",
                arguments.as_object(),
                std::time::Duration::from_secs(10),
                std::time::Duration::from_millis(50),
                close,
            )
            .await;
        let closed = tasks.get("cas-done").unwrap();
        if closed.status == crate::types::TaskStatus::Closed {
            let text = result_text(&answered.expect("a committed close is a success"));
            assert!(text.contains("cas-done"), "{text}");
            assert_eq!(closed.notes.matches("Closed: runbook updated").count(), 1, "{}", closed.notes);
        } else {
            // A close the gates refused never committed its Closed write, so
            // nothing may claim COMMITTED.
            let text = match &answered {
                Ok(result) => result_text(result),
                Err(error) => error.message.to_string(),
            };
            assert!(!text.contains("COMMITTED"), "{text}");
            panic!("fixture close was refused, so the close path was not exercised: {text}");
        }
    }

    const SPAWN_FIXTURE_SESSION: &str = "spawn-receipt-fixture";

    fn task_scoped_spawn_fixture(
        env: &mut crate::test_support::TestEnvGuard,
        task_id: &str,
    ) -> (tempfile::TempDir, std::path::PathBuf, crate::mcp::CasService) {
        use crate::mcp::{CasCore, CasService};

        env.set("CAS_AGENT_ROLE", "supervisor");
        env.set("CAS_AGENT_NAME", SPAWN_FIXTURE_SESSION);
        env.set("CAS_FACTORY_SESSION", SPAWN_FIXTURE_SESSION);
        env.set("CAS_FACTORY_BUILD_GUARD", "off");
        let temp = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let output = crate::bounded_process::Command::new("git").args(args)
                .current_dir(temp.path()).output().unwrap();
            assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        };
        git(&["init", "-b", "main"]);
        git(&["-c", "user.name=Fixture", "-c", "user.email=fixture@example.test",
            "commit", "--allow-empty", "-m", "fixture"]);
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let tasks = crate::store::open_task_store(&root).unwrap();
        tasks.add(&cas_types::Task::new(task_id.into(), "Spawn receipt fixture".into())).unwrap();
        let service = CasService::new(CasCore::with_daemon(root.clone(), None, None),
            #[cfg(feature = "mcp-proxy")] None);
        (temp, root, service)
    }

    #[tokio::test]
    async fn host_operations_spawn_routes_to_operator_before_queueing() {
        use rmcp::model::ErrorCode;
        use serde_json::json;
        use std::time::Duration;

        let mut env = crate::test_support::TestEnvGuard::temp_home();
        let task_id = "cas-host-operations";
        let (_temp, root, service) = task_scoped_spawn_fixture(&mut env, task_id);
        let tasks = crate::store::open_task_store(&root).unwrap();
        let mut task = tasks.get(task_id).unwrap();
        task.labels.push("host-operations".into());
        tasks.update(&task).unwrap();

        let request = serde_json::from_value(json!({
            "action": "spawn_workers", "task_id": task_id, "cli": "codex",
            "isolate": true, "force": true,
        })).unwrap();
        let refusal = service.factory_with_budget_for_testing(
            request, Duration::from_secs(5), Duration::ZERO,
        ).await.unwrap_err();
        assert_eq!(refusal.code, ErrorCode::INVALID_PARAMS);
        assert_eq!(refusal.data.unwrap(), json!({
            "error_code": "host_operations_handoff", "task_id": task_id,
        }));
        assert!(crate::store::open_spawn_queue_store(&root).unwrap().peek(10).unwrap().is_empty());
        let task = tasks.get(task_id).unwrap();
        assert_eq!(task.status, cas_types::TaskStatus::Open);
        assert!(task.assignee.is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn isolated_spawn_deadline_reconciles_one_queue_admission_cas_b5f3() {
        use rmcp::model::ErrorCode;
        use serde_json::{Value, json};
        use std::time::Duration;

        let mut env = crate::test_support::TestEnvGuard::temp_home();
        let task_id = "cas-spawn-receipt";
        let (_temp, root, service) = task_scoped_spawn_fixture(&mut env, task_id);
        let tasks = crate::store::open_task_store(&root).unwrap();
        let queue = crate::store::open_spawn_queue_store(&root).unwrap();
        let request = |count| serde_json::from_value(json!({
            "action": "spawn_workers", "count": count, "isolate": true,
            "task_id": task_id, "cli": "grok"
        })).unwrap();

        let refused = service.factory_with_budget_for_testing(
            request(2), Duration::from_secs(5), Duration::ZERO).await.unwrap_err();
        assert_eq!(refused.code, ErrorCode::INVALID_PARAMS);
        let mut receipts = std::fs::read_dir(root.join("spawn-receipts")).unwrap();
        let refusal = serde_json::from_slice::<Value>(
            &std::fs::read(receipts.next().unwrap().unwrap().path()).unwrap(),
        ).unwrap();
        assert!(receipts.next().is_none());
        assert_eq!(refusal["mutation_outcome"], "NOT_ADMITTED");
        assert_eq!(refusal["result"]["error"], json!(refused));
        assert!(queue.peek(10).unwrap().is_empty());

        let read = |path: &std::path::Path| {
            serde_json::from_slice::<Value>(&std::fs::read(path).unwrap()).unwrap()
        };
        let completed = async |answer: &Value| {
            let receipt_id = answer["receipt_id"].as_str().expect("receipt ID");
            let path = std::path::Path::new(answer["receipt_path"].as_str().expect("receipt path"));
            assert!(path.starts_with(&root));
            tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    let outcome = read(path);
                    assert_eq!(outcome["receipt_id"], receipt_id);
                    if outcome["state"] == "completed" {
                        break outcome;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }).await.expect("spawn receipt must reach its final state")
        };

        let writer = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        let result = service.factory_with_budget_for_testing(
            request(1), Duration::from_millis(120), Duration::ZERO).await;
        let retry = service.factory_with_budget_for_testing(
            request(1), Duration::from_millis(120), Duration::ZERO).await;
        let pending_rows: i64 = writer.query_row("SELECT count(*) FROM spawn_queue", [], |row| row.get(0)).unwrap();
        writer.execute_batch("ROLLBACK").unwrap();
        assert_eq!(pending_rows, 0);
        let answer = result.expect("deadline must return a durable spawn continuation");
        let answer = answer.structured_content.expect("structured continuation");
        assert_eq!(answer["mutation_outcome"], "IN_PROGRESS");
        let retry = retry.unwrap().structured_content.unwrap();
        assert_eq!(retry["receipt_id"], answer["receipt_id"]);
        let outcome = completed(&answer).await;
        assert_eq!(outcome["mutation_outcome"], "COMMITTED", "{outcome}");
        let admitted = queue.peek(10).unwrap();
        assert_eq!(admitted.len(), 1);
        assert_eq!(outcome["request_id"], admitted[0].id);
        assert_eq!(admitted[0].count, Some(1));
        assert!(admitted[0].isolate);
        assert_eq!(admitted[0].task_id.as_deref(), Some(task_id));
        assert_eq!(read(answer["receipt_path"].as_str().unwrap().as_ref()), outcome);
        let settled = service.factory_with_budget_for_testing(
            request(1), Duration::from_secs(5), Duration::ZERO).await.unwrap().structured_content.unwrap();
        assert_eq!(settled["request_id"], outcome["request_id"]);
        assert_eq!(queue.peek(10).unwrap().len(), 1);
        assert_eq!(tasks.get(task_id).unwrap().status, cas_types::TaskStatus::Open);

        let mut abnormal_request: cas_mcp::types::CoordinationRequest = request(1);
        abnormal_request.request_id = Some(uuid::Uuid::new_v4().to_string());
        let arguments = serde_json::to_value(abnormal_request).unwrap();
        let (release, wait) = tokio::sync::oneshot::channel();
        let (capture, original) = tokio::sync::oneshot::channel();
        let answer = service.call_with_deadline(
            "factory", arguments.as_object(), Duration::from_millis(120), async move {
                let error = super::super::panic_catch::dispatch_with_catch("factory", async move {
                    wait.await.unwrap();
                    panic!("spawn receipt fixture panic");
                }).await.unwrap_err();
                capture.send(json!(&error)).unwrap();
                Err(error)
            },
        ).await.unwrap().structured_content.unwrap();
        assert_eq!(answer["mutation_outcome"], "IN_PROGRESS");
        release.send(()).unwrap();
        let abnormal = completed(&answer).await;
        assert!(abnormal["request_id"].is_null());
        assert_eq!(abnormal["result"]["error"]["code"], json!(ErrorCode::INTERNAL_ERROR));
        assert_eq!(abnormal["result"]["error"], original.await.unwrap());
        assert_eq!(abnormal["mutation_outcome"], "UNKNOWN", "{abnormal}");
        assert_eq!(queue.peek(10).unwrap().len(), 1);

        let mut deliberate: cas_mcp::types::CoordinationRequest = request(1);
        deliberate.request_id = Some(uuid::Uuid::new_v4().to_string());
        let refused = service.factory_with_budget_for_testing(
            deliberate, Duration::from_secs(5), Duration::ZERO).await.unwrap_err();
        assert_eq!(refused.code, ErrorCode::INVALID_REQUEST);
        assert_eq!(queue.peek(10).unwrap().len(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn task_scoped_spawn_can_restaff_after_shutdown_cas_3a51() {
        use crate::ui::factory::{
            WorkerRetirement, assign_task_to_new_worker_with_review, settle_retired_worker_bindings,
        };
        use cas_store::{SpawnLifecycleState, SpawnRequest};
        use std::time::Duration;

        let mut env = crate::test_support::TestEnvGuard::temp_home();
        let task_id = "cas-restaff";
        let (_temp, root, service) = task_scoped_spawn_fixture(&mut env, task_id);
        let queue = crate::store::open_spawn_queue_store(&root).unwrap();
        let spawn = async || {
            let request = serde_json::from_value(serde_json::json!({
                "action":"spawn_workers", "isolate":true, "task_id":task_id, "cli":"grok"
            })).unwrap();
            let answer = service
                .factory_with_budget_for_testing(request, Duration::from_secs(5), Duration::ZERO)
                .await.unwrap();
            assert_ne!(answer.is_error, Some(true), "{answer:?}");
            tokio::time::timeout(Duration::from_secs(10), service.tool_work.wait_idle())
                .await.unwrap();
            answer
        };

        spawn().await;
        let [admitted]: [SpawnRequest; 1] = queue.poll(SPAWN_FIXTURE_SESSION, 10).unwrap().try_into().unwrap();
        let worker = &admitted.worker_names[0];
        queue.record_spawn_state(admitted.id, SpawnLifecycleState::Launched, Some(worker), None).unwrap();
        assert_eq!(spawn().await.structured_content.unwrap()["request_id"], admitted.id);
        assert!(queue.peek(10).unwrap().is_empty());

        let agents = crate::store::open_agent_store(&root).unwrap();
        let mut agent = cas_types::Agent::new_with_role("registered-worker".into(), worker.clone(), cas_types::AgentRole::Worker);
        agent.agent_type = cas_types::AgentType::Worker;
        agent.factory_session = Some(SPAWN_FIXTURE_SESSION.into());
        agents.register(&agent).unwrap();
        assign_task_to_new_worker_with_review(&root, task_id, worker).unwrap();
        queue.record_spawn_state(admitted.id, SpawnLifecycleState::Registered, Some(worker), None).unwrap();

        agents.unregister(&agent.id).unwrap();
        assert_eq!(settle_retired_worker_bindings(&root, agents.as_ref(), &agent, &[], WorkerRetirement::Shutdown), 1);

        spawn().await;
        let [queued]: [SpawnRequest; 1] = queue.peek(10).unwrap().try_into().unwrap();
        assert_ne!(queued.id, admitted.id);
        assert_eq!(queued.task_id.as_deref(), Some(task_id));
    }

    #[tokio::test]
    async fn message_timeout_after_commit_reports_notification_id_cas_e4a8() {
        use crate::mcp::server::CasCore;
        use crate::mcp::tools::service::CasService;
        use crate::test_support::TestEnvGuard;
        use rmcp::handler::server::wrapper::Parameters;
        let mut env = TestEnvGuard::temp_home();
        env.set("CAS_AGENT_NAME", "timeout-supervisor");
        env.set("CAS_AGENT_ROLE", "supervisor");
        let temp = tempfile::tempdir().unwrap();
        let core = CasCore::with_daemon(temp.path().join(".cas"), None, None);
        std::fs::create_dir_all(&core.cas_root).unwrap();
        core.register_agent("timeout-sender".into(), "timeout-supervisor".into(), None)
            .unwrap();
        // Unknown targets are refused before enqueue (cas-a19b). This
        // post-commit timeout fixture needs a routable local recipient.
        crate::store::open_agent_store(&core.cas_root)
            .unwrap()
            .register(&crate::types::Agent::new(
                "timeout-recipient-id".into(),
                "timeout-recipient".into(),
            ))
            .unwrap();
        let service = CasService::new(
            core,
            #[cfg(feature = "mcp-proxy")]
            None,
        );
        let arguments = serde_json::json!({
            "action": "message", "target": "timeout-recipient",
            "summary": "committed before slow handoff", "message": "durable message"
        });
        let sender = service.clone();
        let request = serde_json::from_value(arguments.clone()).unwrap();
        let call = async move {
            sender.coordination(Parameters(request)).await.unwrap();
            // Simulate post-commit work that outlives the response budget.
            std::future::pending::<Result<rmcp::model::CallToolResult, rmcp::ErrorData>>().await
        };
        let started = std::time::Instant::now();
        let error = service
            .call_with_deadline(
                "coordination",
                arguments.as_object(),
                std::time::Duration::from_millis(50),
                call,
            )
            .await
            .unwrap_err();
        assert!(
            started.elapsed() < std::time::Duration::from_secs(1),
            "post-commit work blocked response"
        );
        let rows = crate::store::open_prompt_queue_store(&service.inner.cas_root)
            .unwrap()
            .peek_all(10)
            .unwrap();
        let row = rows
            .iter()
            .find(|row| row.target == "timeout-recipient")
            .unwrap();
        let outcome = error.message.to_string();
        assert_eq!(
            error.data.as_ref().unwrap()["mutation_outcome"],
            "COMMITTED"
        );
        assert_eq!(error.data.as_ref().unwrap()["notification_id"], row.id);
    }

    /// GH #2187: a send whose enqueue is delayed past the response deadline
    /// returns a continuation id instead of a bare UNKNOWN. message_status on
    /// that id reports the send as still running, then as committed with the
    /// one notification it wrote, so the caller never has to resend.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn delayed_send_deadline_is_reconciled_by_continuation_id_cas_cd0f() {
        use crate::mcp::server::CasCore;
        use crate::mcp::tools::service::{CasService, mutation_receipt};
        use crate::test_support::TestEnvGuard;
        use rmcp::handler::server::wrapper::Parameters;
        let mut env = TestEnvGuard::temp_home();
        env.set("CAS_AGENT_NAME", "slow-sender");
        env.set("CAS_AGENT_ROLE", "supervisor");
        let temp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let core = CasCore::with_daemon(root.clone(), None, None);
        core.register_agent("slow-sender-id".into(), "slow-sender".into(), None).unwrap();
        crate::store::open_agent_store(&root).unwrap()
            .register(&crate::types::Agent::new("slow-recipient-id".into(), "slow-recipient".into()))
            .unwrap();
        let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
        let arguments = serde_json::json!({
            "action": "message", "target": "slow-recipient",
            "summary": "handoff", "message": "durable handoff",
        });
        let request = serde_json::from_value(arguments.clone()).unwrap();
        let (resume, blocked) = std::sync::mpsc::channel::<()>();
        let sender = service.clone();
        let future = async move {
            mutation_receipt::run_on_blocking_pool(async move {
                blocked.recv().unwrap();
                sender.coordination(Parameters(request)).await
            }).await.unwrap()
        };
        let error = service.call_with_deadline("coordination", arguments.as_object(),
            std::time::Duration::from_millis(50), future).await.unwrap_err();
        let data = error.data.unwrap();
        let status = |service: CasService, id: String| async move {
            let request = serde_json::from_value(serde_json::json!({"action": "message_status", "id": id})).unwrap();
            service.coordination(Parameters(request)).await.unwrap().structured_content.unwrap()
        };
        // Dropping `resume` on a failed assertion releases the blocked handler.
        let continuation = data["continuation_id"].as_str().map(str::to_string)
            .expect("an uncertain send must name its continuation");
        assert_eq!(data["mutation_outcome"], "IN_PROGRESS");
        assert_eq!(status(service.clone(), continuation.clone()).await["mutation_outcome"], "IN_PROGRESS");
        resume.send(()).unwrap();

        service.tool_work.wait_idle().await;
        let settled = status(service.clone(), continuation.clone()).await;
        let rows: Vec<_> = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(20).unwrap()
            .into_iter().filter(|row| row.target == "slow-recipient").collect();
        assert_eq!(rows.len(), 1, "the send is delivered at most once");
        assert_eq!(settled["mutation_outcome"], "COMMITTED");
        assert_eq!(settled["notification_id"], rows[0].id);
    }

    /// cas-cd0f review: a send that finishes after its deadline is reported
    /// NOT_COMMITTED (safe to resend) only when it errored without recording a
    /// write. A success without a receipt was reported safe to resend, which
    /// invited a duplicate; a write followed by a failure is still committed.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn late_send_outcome_needs_a_recorded_write_cas_cd0f() {
        use crate::mcp::server::CasCore;
        use crate::mcp::tools::service::{CasService, mutation_receipt};
        use crate::test_support::TestEnvGuard;
        use rmcp::handler::server::wrapper::Parameters;
        let mut env = TestEnvGuard::temp_home();
        env.set("CAS_AGENT_NAME", "slow-sender");
        env.set("CAS_AGENT_ROLE", "supervisor");
        let temp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let core = CasCore::with_daemon(root, None, None);
        core.register_agent("slow-sender-id".into(), "slow-sender".into(), None).unwrap();
        let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
        let arguments = serde_json::json!({"action": "message", "target": "peer", "summary": "s", "message": "m"});
        for (wrote, errored, expected) in [(false, false, "UNKNOWN"), (true, true, "COMMITTED"), (false, true, "NOT_COMMITTED")] {
            let (resume, blocked) = std::sync::mpsc::channel::<()>();
            let future = async move {
                mutation_receipt::run_on_blocking_pool(async move {
                    blocked.recv().unwrap();
                    if wrote { mutation_receipt::message_ref_committed("peer-outbox:7"); }
                    let text = vec![rmcp::model::ContentBlock::text("sent")];
                    Ok(if errored { rmcp::model::CallToolResult::error(text) } else { rmcp::model::CallToolResult::success(text) })
                }).await.unwrap()
            };
            let error = service.call_with_deadline("coordination", arguments.as_object(),
                std::time::Duration::from_millis(50), future).await.unwrap_err();
            let continuation = error.data.unwrap()["continuation_id"].as_str().unwrap().to_string();
            resume.send(()).unwrap();
            service.tool_work.wait_idle().await;
            let request = serde_json::from_value(serde_json::json!({"action": "message_status", "id": continuation})).unwrap();
            let status = service.coordination(Parameters(request)).await.unwrap().structured_content.unwrap();
            assert_eq!(status["mutation_outcome"], expected, "wrote={wrote} errored={errored}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn registration_deadline_surfaces_blocked_late_commit_cas_1550() {
        use crate::mcp::server::CasCore;
        use crate::mcp::tools::service::{CasService, mutation_receipt};
        use crate::test_support::TestEnvGuard;
        use rmcp::handler::server::wrapper::Parameters;
        let mut env = TestEnvGuard::temp_home();
        crate::store::known_repos::ensure_host_schema().unwrap();
        env.set("CAS_AGENT_ROLE", "supervisor");
        env.set("CAS_AGENT_NAME", "late-registration-owner");
        for action in ["register", "session_start"] {
            let temp = tempfile::tempdir().unwrap();
            let root = crate::store::init_cas_dir(temp.path()).unwrap();
            let core = CasCore::with_daemon(root.clone(), None, None);
            core.register_agent("durable-owner".into(), "late-registration-owner".into(), None).unwrap();
            let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
            let arguments = serde_json::json!({
                "action": action, "name": "late-registration-owner", "agent_type": "supervisor",
                "session_id": "late-harness",
            });
            let request = serde_json::from_value(arguments.clone()).unwrap();
            let (resume, blocked) = std::sync::mpsc::channel();
            let (started, waiting) = tokio::sync::oneshot::channel();
            let (finished, committed) = tokio::sync::oneshot::channel();
            let sender = service.clone();
            let future = async move {
                mutation_receipt::run_on_blocking_pool(async move {
                    let _ = started.send(());
                    blocked.recv().unwrap();
                    let result = sender.coordination(Parameters(request)).await;
                    let _ = finished.send(());
                    result
                }).await.unwrap()
            };
            let caller = service.clone();
            let call = tokio::spawn(async move {
                caller.call_with_deadline("coordination", arguments.as_object(),
                    std::time::Duration::from_millis(20), future).await
            });
            waiting.await.unwrap();
            let error = call.await.unwrap().unwrap_err();
            // Release the owned blocking handler before assertions, including
            // on the red path where abort cannot stop its pending write.
            resume.send(()).unwrap();
            committed.await.unwrap();
            service.tool_work.wait_idle().await;
            let data = error.data.unwrap();
            assert_eq!(data["mutation_outcome"], "IN_PROGRESS");
            assert!(data["continuation_id"].as_str().is_some_and(|id| !id.is_empty()));
            let rows = crate::store::open_supervisor_queue_store(&root).unwrap()
                .poll("durable-owner", 10).unwrap();
            assert_eq!(rows.len(), 1);
            let payload: serde_json::Value = serde_json::from_str(&rows[0].payload).unwrap();
            assert_eq!(payload["kind"], "registration_outcome");
            assert_eq!(payload["context"]["continuation_id"], data["continuation_id"]);
            assert_eq!(payload["context"]["mutation_outcome"], "COMMITTED");
            assert_eq!(payload["context"]["session_id"], "late-harness");
            let prompts = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(10).unwrap();
            assert_eq!(prompts.len(), 1);
            assert!(crate::supervisor_notices::is_action_envelope(&prompts[0].prompt));
            assert_eq!(service.inner.open_agent_store().unwrap().list(None).unwrap().len(), 1);
        }
    }

    #[tokio::test]
    async fn task_create_and_notes_timeouts_confirm_only_their_write_cas_e4a8() {
        use crate::mcp::server::CasCore;
        use crate::mcp::tools::service::CasService;
        use crate::test_support::TestEnvGuard;
        use rmcp::handler::server::wrapper::Parameters;
        let _env = TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let core = CasCore::with_daemon(temp.path().join(".cas"), None, None);
        std::fs::create_dir_all(&core.cas_root).unwrap();
        // Start must observe its own commit even without a notifying/syncing
        // wrapper marking the SQLite write for it (cas-d5f4).
        std::fs::write(core.cas_root.join("config.toml"), "[notifications]\nenabled=false\n").unwrap();
        let agent = crate::types::Agent::new_with_role("start-agent".into(), "start-agent".into(), crate::types::AgentRole::Standard);
        core.open_agent_store().unwrap().register(&agent).unwrap();
        core.set_agent_id_for_testing(agent.id.clone());
        let tasks = core.open_task_store().unwrap();
        tasks
            .add(&crate::types::Task::new(
                "cas-note".into(),
                "existing".into(),
            ))
            .unwrap();
        let service = CasService::new(
            core,
            #[cfg(feature = "mcp-proxy")]
            None,
        );
        for arguments in [
            serde_json::json!({"action":"create", "title":"timeout creation", "risk":"none"}),
            serde_json::json!({"action":"notes", "id":"cas-note", "notes":"committed note"}),
            serde_json::json!({"action":"start", "id":"cas-note", "brief":true}),
        ] {
            let sender = service.clone();
            let request = serde_json::from_value(arguments.clone()).unwrap();
            let call = async move {
                sender.task(Parameters(request)).await.unwrap();
                std::future::pending().await
            };
            let result = service
                .call_with_deadline(
                    "task",
                    arguments.as_object(),
                    std::time::Duration::from_millis(100),
                    call,
                )
                .await;

            let data = if arguments["action"] == "start" {
                // A terminal start now acknowledges assignment acceptance.
                // Create/note deadline errors still report their own commits.
                let answer = result.unwrap();
                assert_eq!(answer.is_error, Some(false));
                let data = answer.structured_content.unwrap();
                assert_eq!(data["action"], "start");
                assert_eq!(data["task_id"], "cas-note");
                assert_eq!(data["recovery"]["kind"], "start_context");
                data
            } else {
                result.unwrap_err().data.unwrap()
            };
            assert_eq!(data["mutation_outcome"], "COMMITTED");
        }
        assert_eq!(tasks.list(None).unwrap().len(), 2);
        assert_eq!(tasks.get("cas-note").unwrap().status, crate::types::TaskStatus::InProgress);
        assert!(
            tasks
                .get("cas-note")
                .unwrap()
                .notes
                .contains("committed note")
        );
    }

    /// cas-3937: a worktree_merge whose merge and push committed, followed
    /// by a slow phase (the close gate and verifier dispatch), reports the
    /// merged commit and push state: COMMITTED at the deadline, and an early
    /// success once the post-commit grace runs out. Never UNKNOWN.
    #[tokio::test]
    async fn a_committed_merge_with_a_slow_close_reports_its_outcome_cas_3937() {
        use crate::mcp::server::CasCore;
        use crate::mcp::tools::service::CasService;
        let _env = crate::test_support::TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        core.open_task_store().unwrap().add(&crate::types::Task::new(
            "cas-3fb4".into(), "published merge".into())).unwrap();
        let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
        let arguments = serde_json::json!({"action":"worktree_merge", "id":"sharp-cobra-83", "task_id":"cas-3fb4"});
        for (budget, grace) in [
            (std::time::Duration::from_secs(1), std::time::Duration::from_secs(30)),
            (std::time::Duration::from_secs(30), std::time::Duration::from_millis(50)),
        ] {
            let (resume, held) = tokio::sync::oneshot::channel();
            let answer = service.call_with_deadline_and_grace("factory", arguments.as_object(),
                budget, grace, async move {
                    super::super::mutation_receipt::merge_committed("4dd898a71", "epic/v57", "pushed to origin");
                    held.await.unwrap();
                    Ok(rmcp::model::CallToolResult::success(vec![]))
                }).await;
            let published = answer.as_ref().ok().and_then(|result| result.structured_content.as_ref())
                .and_then(|data| data["receipt_path"].as_str()).and_then(|path| std::fs::read(path).ok())
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
            resume.send(()).unwrap();
            service.tool_work.wait_idle().await;
            let answered = answer.expect("published merge must return its receipt");
            assert_eq!(answered.structured_content.as_ref().unwrap()["mutation_outcome"], "COMMITTED");
            assert_eq!(answered.structured_content.as_ref().unwrap()["state"], "merged");
            let published = published.expect("publication must be persisted while close is waiting");
            assert_eq!(published["state"], "merged");
            assert_eq!(published["mutation_outcome"], "COMMITTED");
            assert!(published["commit"].as_str().unwrap().contains("4dd898a71"));
        }
    }

    /// The real receipt handler must release its response budget once its
    /// immutable verdict exists, even while subsequent close work is held.
    #[tokio::test(start_paused = true)]
    async fn batch_receipt_returns_committed_before_slow_followup_cas_343c() {
        use crate::mcp::server::CasCore;
        use crate::mcp::tools::service::CasService;
        use crate::test_support::TestEnvGuard;
        use rmcp::handler::server::wrapper::Parameters;
        let _env = TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path();
        let root = crate::store::init_cas_dir(repo).unwrap();
        std::fs::write(root.join("config.toml"),
            "[project]\ncanonical_id='batch-response'\n[qa]\nmode='batch'\n").unwrap();
        let git = |args: &[&str]| {
            let out = crate::bounded_process::Command::new("git").args(args).current_dir(repo)
                .env("GIT_AUTHOR_NAME", "implementer").env("GIT_AUTHOR_EMAIL", "impl@example.test")
                .env("GIT_COMMITTER_NAME", "implementer").env("GIT_COMMITTER_EMAIL", "impl@example.test")
                .env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_SYSTEM", "/dev/null")
                .output().unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("README.md"), "delivery").unwrap();
        git(&["add", "README.md"]);
        git(&["-c", "commit.gpgsign=false", "commit", "-qm", "delivery"]);
        let head = git(&["rev-parse", "HEAD"]);
        let core = CasCore::with_daemon(root.clone(), None, None);
        let tasks = core.open_task_store().unwrap();
        for id in ["cas-batch-a", "cas-batch-b"] {
            let mut task = cas_types::Task::new(id.into(), "receipt delivery".into());
            task.assignee = Some("implementer".into());
            task.origin_project = Some("batch-response".into());
            task.deliverables.factory_branch_anchor = Some(head.clone());
            tasks.add(&task).unwrap();
        }
        let supervisor = cas_types::Agent::new_with_role("batch-recorder".into(), "batch-recorder".into(), cas_types::AgentRole::Supervisor);
        core.open_agent_store().unwrap().register(&supervisor).unwrap();
        core.set_agent_id_for_testing(supervisor.id);
        let ledger = repo.join("LEDGER.md");
        std::fs::write(&ledger, crate::qa_ledger::scaffold_with_coverage(
            &tasks.get("cas-batch-a").unwrap(), &[], &head, &["cas-batch-a".into(), "cas-batch-b".into()])).unwrap();
        let artifacts = cas_store::SqliteArtifactStore::open(&root).unwrap();
        let context = crate::artifacts::PublishContext {
            store: &artifacts,
            roots: crate::artifacts::paths::PublishRoots::new(&root, &repo.join("artifacts"), "cas-batch-a"),
            task_id: "cas-batch-a".into(), cloud: None,
        };
        let artifact = crate::artifacts::publish(&context, &ledger).unwrap().artifact.id;
        let arguments = serde_json::json!({"action":"batch_receipt", "verification_type":"task",
            "task_ids":["cas-batch-a","cas-batch-b"], "staging_sha":head,
            "ledger_artifact_id":artifact, "ledger_path":ledger, "ledger_author":"independent-reviewer"});
        let request = serde_json::from_value(arguments.clone()).unwrap();
        let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
        let sender = service.clone();
        let (release, held) = tokio::sync::oneshot::channel();
        let (finished, continued) = tokio::sync::oneshot::channel();
        let started = tokio::time::Instant::now();
        let answered = service.call_with_deadline_and_grace(
            "verification", arguments.as_object(), std::time::Duration::from_secs(7200),
            std::time::Duration::from_secs(3600), async move {
                let recorded = sender.verification(Parameters(request)).await?;
                held.await.unwrap();
                finished.send(()).unwrap();
                Ok(recorded)
            }).await.expect("the persisted batch must answer before its held continuation");
        // Not a wall-clock bound: the caller's grace is an hour, so only the batch
        // receipt's own short grace can answer in under half of it, however slow
        // the git and store work before the commit runs on a loaded host.
        assert!(started.elapsed() < std::time::Duration::from_secs(1800), "receipt waited on the caller's grace");
        let text = format!("{answered:?}");
        let receipts = cas_store::list_qa_batch_receipts(&root, "batch-response").unwrap();
        assert_eq!(receipts.len(), 1);
        assert_eq!(answered.is_error, Some(false));
        assert!(text.contains(&receipts[0].id), "{text}");
        assert_eq!(receipts[0].task_heads.len(), 2);
        release.send(()).unwrap();
        continued.await.expect("post-commit work must survive the early answer");
    }

    #[tokio::test(start_paused = true)]
    async fn verification_add_answers_after_verdict_commit_while_merge_continues() {
        use crate::mcp::server::CasCore;
        use crate::mcp::tools::service::CasService;
        let _env = crate::test_support::TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let task = cas_types::Task::new("cas-add-response".into(), "review".into());
        crate::store::open_task_store(&root).unwrap().add(&task).unwrap();
        let core = CasCore::with_daemon(root, None, None);
        let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
        let arguments = serde_json::json!({"action":"add", "task_id":task.id});
        let request = async {
            super::super::mutation_receipt::verification_add_committed(
                "cas-add-response", "ver-recorded",
            );
            let _phase = super::super::mutation_receipt::phase("verification_auto_merge");
            std::future::pending::<super::ToolResult>().await
        };
        let answered = service.call_with_deadline_and_grace(
            "verification",
            arguments.as_object(),
            std::time::Duration::from_secs(55),
            super::response_grace("verification", arguments.as_object()),
            request,
        ).await.expect("a committed verdict must answer before its merge finishes");
        let text = format!("{answered:?}");
        assert_eq!(answered.is_error, Some(false));
        assert!(text.contains("COMMITTED:"), "{text}");
        assert!(text.contains("verification_auto_merge="), "{text}");
    }

    #[tokio::test]
    async fn batch_close_failure_is_recorded_on_every_delivery_cas_343c() {
        use crate::mcp::server::CasCore;
        use crate::mcp::tools::service::{CasService, mutation_receipt};
        let _env = crate::test_support::TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let core = CasCore::with_daemon(root, None, None);
        let tasks = core.open_task_store().unwrap();
        for id in ["cas-batch-a", "cas-batch-b"] {
            tasks.add(&cas_types::Task::new(id.into(), "held delivery".into())).unwrap();
        }
        let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
        let arguments = serde_json::json!({"action":"batch_receipt", "task_ids":["cas-batch-a", "cas-batch-b", "cas-batch-a"]});
        let receipt = mutation_receipt::Receipt::new("verification", "batch_receipt", None);
        let handler = tokio::spawn(async {
            Err(rmcp::ErrorData { code: rmcp::model::ErrorCode::INTERNAL_ERROR,
                message: "committed selector failed".into(), data: None })
        });
        service.record_post_commit_outcome(handler, receipt, arguments.as_object(), std::time::Instant::now()).await.unwrap();
        for id in ["cas-batch-a", "cas-batch-b"] {
            let task = tasks.get(id).unwrap();
            assert_eq!(task.status, cas_types::TaskStatus::Open);
            assert!(task.notes.contains("POST_COMMIT_OUTCOME") && task.notes.contains("committed selector failed"), "{}", task.notes);
            assert_eq!(task.notes.matches("POST_COMMIT_OUTCOME").count(), 1);
        }
    }

    /// Whole-close response budget spans preflight, evidence sync and follow-up.
    /// A retained execution has a durable identity, not a transport failure.
    #[tokio::test]
    async fn close_deadline_after_an_intermediate_write_reports_in_progress_cas_24d8() {
        use crate::mcp::server::CasCore;
        use crate::mcp::tools::service::{CasService, mutation_receipt};
        let _env = crate::test_support::TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let service = CasService::new(
            CasCore::with_daemon(temp.path().join(".cas"), None, None),
            #[cfg(feature = "mcp-proxy")]
            None,
        );
        std::fs::create_dir_all(&service.inner.cas_root).unwrap();
        let tasks = service.inner.open_task_store().unwrap();
        for (id, phase, intermediate, committed) in [
            ("cas-preflight", "preflight", false, false),
            ("cas-evidence", "close_gates", true, false),
            ("cas-followup", "close_gates", true, true),
            ("cas-proof", "G-56", true, false),
        ] {
            tasks.add(&crate::types::Task::new(id.into(), "slow close".into())).unwrap();
            let arguments = serde_json::json!({"action":"close", "id":id});
            let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let started = calls.clone();
            let store = tasks.clone();
            let (release, held) = tokio::sync::oneshot::channel();
            let outcome = serde_json::json!({"task_id":id, "status":"awaiting_merge"}).to_string();
            let supplied_outcome = outcome.clone();
            let refusal = serde_json::json!({"code":"MERGE_REQUIRED", "task_id":id}).to_string();
            let supplied_refusal = refusal.clone();
            let answer = service.call_with_deadline(
                "task", arguments.as_object(), std::time::Duration::from_millis(20), async move {
                    started.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let _phase = mutation_receipt::phase(phase);
                    if intermediate { mutation_receipt::task_committed(id); }
                    if committed {
                        let mut task = store.get(id).unwrap();
                        task.status = crate::types::TaskStatus::AwaitingMerge;
                        store.update(&task).unwrap();
                        mutation_receipt::task_disposition_committed(id, &supplied_outcome);
                    }
                    held.await.unwrap();
                    if !committed && mutation_receipt::current().unwrap().close_gate_timeout.get().is_none() {
                        let mut task = store.get(id).unwrap();
                        task.status = crate::types::TaskStatus::AwaitingMerge;
                        store.update(&task).unwrap();
                        mutation_receipt::task_disposition_committed(id, &supplied_outcome);
                    }
                    // Older parks returned this error even after committing.
                    Ok(CasCore::tool_error(supplied_refusal))
                },
            ).await.expect("retained close must return a normal tool result");
            if phase == "G-56" {
                assert_eq!(answer.is_error, Some(true), "{answer:?}");
                assert!(crate::gates::codes_in(answer.content[0].as_text().unwrap().text.as_str()).contains(&"G-56"));
                assert!(answer.structured_content.is_none());
                release.send(()).unwrap();
                service.tool_work.wait_idle().await;
                assert_eq!(tasks.get(id).unwrap().status, crate::types::TaskStatus::Open);
                continue;
            }
            assert_eq!(answer.is_error, Some(false));
            let data = answer.structured_content.unwrap();
            assert_eq!(data["mutation_outcome"], if committed { "COMMITTED" } else { "IN_PROGRESS" });
            assert_eq!(data["task_id"], id);
            let continuation = data["continuation_id"].as_str().unwrap();
            uuid::Uuid::parse_str(continuation).unwrap();
            let journal = service.inner.cas_root.join("close-continuations").join(format!("{continuation}.json"));
            let pending: serde_json::Value = serde_json::from_slice(&std::fs::read(&journal).unwrap()).unwrap();
            assert_eq!(pending["id"], continuation);
            assert_eq!(pending["task_id"], id);
            assert!(pending["note"].is_null());
            assert_eq!(tasks.get(id).unwrap().status, if committed {
                crate::types::TaskStatus::AwaitingMerge
            } else { crate::types::TaskStatus::Open });
            release.send(()).unwrap();
            service.tool_work.wait_idle().await;
            let task = tasks.get(id).unwrap();
            assert_eq!(task.status, crate::types::TaskStatus::AwaitingMerge);
            assert_eq!(task.notes.matches(&format!("CLOSE_OUTCOME: continuation={continuation}")).count(), 1);
            // Exact caller payloads identify the original committed disposition.
            assert!(task.notes.contains(&outcome), "{}", task.notes);
            assert!(!task.notes.contains(&refusal), "{}", task.notes);
            assert!(!journal.exists());
            assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        }

        for (id, status, disposition) in [
            ("cas-closed", crate::types::TaskStatus::Closed, "closed"),
            ("cas-parked", crate::types::TaskStatus::AwaitingMerge, "parked awaiting_merge"),
        ] {
            let task = crate::types::Task::new(id.into(), "checked disposition".into());
            tasks.add(&task).unwrap();
            let arguments = serde_json::json!({"action":"close", "id":id});
            let (resume, held) = tokio::sync::oneshot::channel();
            let (finished, continued) = tokio::sync::oneshot::channel();
            let store = tasks.clone();
            let started = tokio::time::Instant::now();
            tokio::time::pause();
            let answer = service.call_with_deadline_and_grace(
                "task", arguments.as_object(), std::time::Duration::from_secs(55),
                super::response_grace("task", arguments.as_object()), async move {
                    let mut task = store.get(id).unwrap();
                    task.status = status;
                    store.update(&task).unwrap();
                    super::super::mutation_receipt::task_disposition_committed(id, disposition);
                    held.await.unwrap();
                    finished.send(()).unwrap();
                    Ok(rmcp::model::CallToolResult::success(vec![]))
                },
            ).await.expect("a durable disposition answers before held follow-up");
            let elapsed = started.elapsed();
            tokio::time::resume();
            assert_eq!(answer.is_error, Some(false));
            let data = answer.structured_content.unwrap();
            assert_eq!(data["mutation_outcome"], "COMMITTED");
            assert_eq!(data["task_id"], id);
            uuid::Uuid::parse_str(data["continuation_id"].as_str().unwrap()).unwrap();

            assert!(elapsed < std::time::Duration::from_secs(1), "committed close waited {elapsed:?}");
            assert_eq!(tasks.get(id).unwrap().status, status);
            resume.send(()).unwrap();
            continued.await.unwrap();
        }
    }

    /// cas-3fc8: after a merge's early COMMITTED answer, the task note says
    /// what its close concluded ("not eligible" rather than a blank) and,
    /// when the merge itself then fails, that failure too.
    #[tokio::test]
    async fn post_commit_note_names_an_ineligible_close_and_a_later_merge_failure_cas_3fc8() {
        use crate::mcp::server::CasCore;
        use crate::mcp::tools::service::CasService;
        use crate::test_support::TestEnvGuard;
        let _env = TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let core = CasCore::with_daemon(temp.path().join(".cas"), None, None);
        std::fs::create_dir_all(&core.cas_root).unwrap();
        let tasks = core.open_task_store().unwrap();
        tasks.add(&crate::types::Task::new("cas-merged".into(), "merged".into())).unwrap();
        let service = CasService::new(
            core,
            #[cfg(feature = "mcp-proxy")]
            None,
        );
        let arguments = serde_json::json!({"action": "worktree_merge", "id": "wt", "task_id": "cas-merged"});
        let merge = async {
            super::super::mutation_receipt::merge_committed("abc123", "epic/x", "pushed to origin");
            // Cassy's close found the task not eligible: its receipt is empty.
            super::super::mutation_receipt::merge_followup(
                &crate::mcp::tools::core::task::lifecycle::merge_close::CassyMergeClose::NotEligible
                    .followup("cas-merged"),
            );
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            Err(rmcp::ErrorData {
                code: rmcp::model::ErrorCode::INTERNAL_ERROR,
                message: "Failed to mark worker delivery complete: disk full".into(),
                data: None,
            })
        };
        let answered = service
            .call_with_deadline_and_grace(
                "factory",
                arguments.as_object(),
                std::time::Duration::from_secs(30),
                std::time::Duration::ZERO,
                merge,
            )
            .await
            .expect("the committed merge answers early");
        assert_eq!(answered.is_error, Some(false));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let notes = loop {
            let notes = tasks.get("cas-merged").unwrap().notes;
            if notes.contains("POST_COMMIT_OUTCOME") || std::time::Instant::now() > deadline {
                break notes;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        };

        service.tool_work.wait_idle().await;
        assert!(notes.contains("disk full"), "{notes}");
    }

    #[tokio::test]
    async fn late_close_continuation_loss_cas_eeda() {
        use crate::mcp::{CasCore, CasService};
        // A hard exit exercises the deadline path without running destructors.
        // Only the disposable child receives this selector and CAS root.
        if let Some(root) = std::env::var_os("CAS_EEDA_CRASH_ROOT") {
            let _env = crate::test_support::TestEnvGuard::new();
            let service = CasService::new(CasCore::with_daemon(root.into(), None, None),
                #[cfg(feature = "mcp-proxy")] None);
            let args = serde_json::json!({"action":"close", "id":"cas-crash"});
            let answer = service.call_with_deadline("task", args.as_object(),
                std::time::Duration::from_millis(20), std::future::pending()).await.unwrap();
            assert_eq!(answer.is_error, Some(false));
            assert_eq!(answer.structured_content.unwrap()["mutation_outcome"], "IN_PROGRESS");
            std::process::exit(0);
        }
        let _env = crate::test_support::TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let core = CasCore::with_daemon(temp.path().join(".cas"), None, None);
        std::fs::create_dir_all(&core.cas_root).unwrap();
        let tasks = core.open_task_store().unwrap();
        let root = core.cas_root.clone();
        let owner = cas_types::Agent::new_with_role("close-owner".into(), "close-owner".into(), cas_types::AgentRole::Supervisor);
        core.open_agent_store().unwrap().register(&owner).unwrap();
        let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
        tasks.add(&crate::types::Task::new("cas-lost".into(), "lost close".into())).unwrap();
        let receipt = super::super::mutation_receipt::Receipt::new("task", "close", Some("cas-lost"));
        let handler = tokio::spawn(std::future::pending());
        let abort_handler = handler.abort_handle();
        let (_, watcher) = service.record_late_close_outcome(
            handler, receipt, std::time::Instant::now(), std::time::Duration::from_secs(55),
        ).unwrap();
        super::super::close_continuation::recover(&root);
        assert!(tasks.get("cas-lost").unwrap().notes.is_empty());
        // Drop the real continuation before its first poll, as runtime
        // retirement can do. The handler's outcome remains unknown.
        watcher.abort();
        assert!(watcher.await.unwrap_err().is_cancelled());
        service.tool_work.wait_idle().await;
        abort_handler.abort();
        let task = tasks.get("cas-lost").unwrap();
        assert_eq!(task.status, crate::types::TaskStatus::Open);
        assert_eq!(task.notes.matches("CLOSE_OUTCOME:").count(), 1, "{}", task.notes);
        let queue = crate::store::open_supervisor_queue_store(&root).unwrap();
        assert_eq!(queue.list_pending(&owner.id).unwrap().len(), 1);

        tasks.add(&crate::types::Task::new("cas-panic".into(), "panicking close".into())).unwrap();
        let receipt = super::super::mutation_receipt::Receipt::new("task", "close", Some("cas-panic"));
        let handler = tokio::spawn(async { panic!("injected handler loss") });
        service.record_late_close_outcome(handler, receipt, std::time::Instant::now(),
            std::time::Duration::from_secs(55)).unwrap().1.await.unwrap();
        assert_eq!(tasks.get("cas-panic").unwrap().notes.matches("CLOSE_OUTCOME:").count(), 1);

        tasks.add(&crate::types::Task::new("cas-crash".into(), "backend exit".into())).unwrap();
        let crash_root = root.clone();
        let child = tokio::task::spawn_blocking(move || crate::bounded_process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "mcp::tools::service::server_handler::tests::late_close_continuation_loss_cas_eeda", "--nocapture"])
            .env("CAS_EEDA_CRASH_ROOT", crash_root).output().unwrap()).await.unwrap();
        assert!(child.status.success(), "{child:?}");
        assert!(tasks.get("cas-crash").unwrap().notes.is_empty());
        // Replay a saved pending journal after recovery, as a crash between
        // note append and cleanup would do. Both writes must remain singular.
        let journal_path = std::fs::read_dir(root.join("close-continuations")).unwrap()
            .map(|e| e.unwrap().path()).find(|p| p.extension().is_some_and(|s| s == "json")).unwrap();
        let journal = std::fs::read(&journal_path).unwrap();
        super::super::close_continuation::recover(&root);
        std::fs::write(journal_path, journal).unwrap();
        super::super::close_continuation::recover(&root);
        assert_eq!(tasks.get("cas-crash").unwrap().notes.matches("CLOSE_OUTCOME:").count(), 1);
        assert_eq!(queue.list_pending(&owner.id).unwrap().len(), 3);
        let prompts = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(10).unwrap();
        assert_eq!(prompts.len(), 3);
        assert!(prompts.iter().all(|p| crate::supervisor_notices::is_action_envelope(&p.prompt)));

        // The terminal commit lands between the grace poll's first check
        // and its next 20ms wake. The 10ms response deadline wins while
        // follow-up is still held; COMMITTED must retain its writer too.
        tasks.add(&crate::types::Task::new("cas-committed-deadline".into(), "committed before deadline".into())).unwrap();
        let args = serde_json::json!({"action":"close", "id":"cas-committed-deadline"});
        let store = tasks.clone();
        let (release, held) = tokio::sync::oneshot::channel();
        tokio::time::pause();
        let answer = service.call_with_deadline_and_grace("task", args.as_object(),
            std::time::Duration::from_millis(10), std::time::Duration::ZERO, async move {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                let mut task = store.get("cas-committed-deadline").unwrap();
                task.status = crate::types::TaskStatus::Closed;
                store.update(&task).unwrap();
                super::super::mutation_receipt::task_disposition_committed(&task.id, "closed");
                held.await.unwrap();
                Ok(rmcp::model::CallToolResult::success(vec![]))
            }).await.unwrap();
        tokio::time::resume();
        assert_eq!(answer.is_error, Some(false));
        assert_eq!(answer.structured_content.unwrap()["mutation_outcome"], "COMMITTED");
        release.send(()).unwrap();
        service.tool_work.wait_idle().await;
        let committed = tasks.get("cas-committed-deadline").unwrap();
        assert_eq!(committed.status, crate::types::TaskStatus::Closed);
        assert_eq!(committed.notes.matches("CLOSE_OUTCOME:").count(), 1, "{}", committed.notes);
    }

    /// cas-3b81 (GH #1142): a close still running at the deadline with
    /// nothing committed is not "UNKNOWN". It keeps running, the caller is
    /// told so, and its final outcome lands on the task as a note.
    #[tokio::test]
    async fn close_deadline_before_any_write_records_the_late_outcome_cas_3b81() {
        use crate::mcp::server::CasCore;
        use crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::park_reply;
        use crate::mcp::tools::service::CasService;
        use crate::test_support::TestEnvGuard;
        let _env = TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let core = CasCore::with_daemon(temp.path().join(".cas"), None, None);
        std::fs::create_dir_all(&core.cas_root).unwrap();
        let tasks = core.open_task_store().unwrap();
        tasks
            .add(&crate::types::Task::new(
                "cas-late".into(),
                "slow close".into(),
            ))
            .unwrap();
        let service = CasService::new(
            core,
            #[cfg(feature = "mcp-proxy")]
            None,
        );
        let arguments = serde_json::json!({"action":"close", "id":"cas-late"});
        let gates = [
            ("G3", "docs/qa/journeys.yaml"),
            ("G5", ".claude/CODEMAP.md"),
            ("G6", "docs/PRODUCT_OVERVIEW.md"),
        ];
        let [first, second, third] = gates.map(|(code, action)| {
            format!(
                "⚠️ UPKEEP ({code})\n\n{}\n\nNext: Fix {action} in this branch. {} Then retry `task action=close id=cas-late`.",
                "é".repeat(400),
                if code == "G3" { "é".repeat(200) } else { String::new() },
            )
        });
        let refusals = vec![format!("{first}\n\n{second}"), third];
        let refusal_payload = park_reply(refusals.clone());
        let close = async move {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            Ok(CasCore::tool_error(park_reply(refusals)))
        };
        let answer = service
            .call_with_deadline(
                "task",
                arguments.as_object(),
                std::time::Duration::from_millis(20),
                close,
            )
            .await
            .unwrap();

        assert_eq!(answer.is_error, Some(false));
        assert_eq!(answer.structured_content.unwrap()["mutation_outcome"], "IN_PROGRESS");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let notes = loop {
            let notes = tasks.get("cas-late").unwrap().notes;
            if notes.contains("CLOSE_OUTCOME") {
                break notes;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "late close outcome never recorded: {notes}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        };
        assert_eq!(tasks.get("cas-late").unwrap().status, crate::types::TaskStatus::Open);
        for (code, action) in gates {
            let row = notes.lines().find(|line| line.contains(code) && line.contains(action))
                .unwrap_or_else(|| panic!("missing {code} and {action}: {notes}"));
            assert!(row.len() <= 425, "{row}");
        }
        assert!(notes.len() < refusal_payload.len(), "{notes}");
        let detail = notes.split_whitespace()
            .find(|part| part.ends_with(".txt") && part.contains("/cas-late/receipts/"))
            .expect("a task-scoped receipt path");
        assert_eq!(std::fs::read_to_string(detail).unwrap(), refusal_payload);
        assert_eq!(notes.matches("CLOSE_OUTCOME").count(), 1, "{notes}");
    }

    /// Replay GH #1757: a 55s deadline, then a committed park at 142.5s
    /// returned in a legacy error-shaped result. A different request's old
    /// parked row must not turn a genuine refusal into a committed outcome.
    #[tokio::test]
    async fn late_close_outcome_prefers_own_park_receipt_cas_fd21() {
        use crate::mcp::server::CasCore;
        use crate::mcp::tools::service::{CasService, mutation_receipt};
        let _env = crate::test_support::TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let core = CasCore::with_daemon(temp.path().join(".cas"), None, None);
        std::fs::create_dir_all(&core.cas_root).unwrap();
        let tasks = core.open_task_store().unwrap();
        let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
        for own_park in [true, false] {
            let id = if own_park { "cas-own-park" } else { "cas-prior-park" };
            let mut task = crate::types::Task::new(id.into(), "late close disposition".into());
            if !own_park { task.status = crate::types::TaskStatus::AwaitingMerge; }
            tasks.add(&task).unwrap();
            let outcome = serde_json::json!({"task_id": id, "status": "awaiting_merge", "tip": "80330ed198c34a786be90a4348c2068ab2dd65cb"}).to_string();
            let refusal = serde_json::json!({"code": "MERGE_REQUIRED", "task_id": id}).to_string();
            let receipt = mutation_receipt::Receipt::new("task", "close", Some(id));
            let store = tasks.clone();
            let supplied_outcome = outcome.clone();
            let supplied_refusal = refusal.clone();
            let handle = tokio::spawn(mutation_receipt::scope(receipt.clone(), async move {
                if own_park {
                    let mut task = store.get(id).unwrap();
                    task.status = crate::types::TaskStatus::AwaitingMerge;
                    store.update(&task).unwrap();
                    mutation_receipt::task_disposition_committed(id, &supplied_outcome);
                }
                Ok(rmcp::model::CallToolResult::error(vec![rmcp::model::ContentBlock::text(supplied_refusal)]))
            }));
            service.record_late_close_outcome(
                handle, receipt, std::time::Instant::now() - std::time::Duration::from_millis(142_500),
                std::time::Duration::from_secs(55),
            ).unwrap().1.await.unwrap();
            let task = tasks.get(id).unwrap();
            assert_eq!(task.status, crate::types::TaskStatus::AwaitingMerge);
            // These are exact caller payloads, not assertions on human wording.
            assert!(task.notes.contains(if own_park { &outcome } else { &refusal }), "{}", task.notes);
            if own_park { assert!(!task.notes.contains(&refusal), "{}", task.notes); }
        }
    }

    #[test]
    fn late_close_summary_keeps_one_bounded_line_cas_3b81() {
        let long = format!("Closed task: cas-x - {}\nsecond line", "y".repeat(400));
        let joined = Ok(Ok(rmcp::model::CallToolResult::success(vec![
            rmcp::model::ContentBlock::text(long),
        ])));
        let summary = super::late_close_summary(&joined);
        assert!(summary.starts_with("Closed task: cas-x"), "{summary}");
        assert!(!summary.contains("second line"), "{summary}");
        assert_eq!(summary.chars().count(), 301, "{summary}");
    }

    #[tokio::test]
    async fn concurrent_timeout_receipts_do_not_turn_unknown_into_committed_cas_e4a8() {
        use crate::mcp::server::CasCore;
        use crate::mcp::tools::service::CasService;
        let temp = tempfile::tempdir().unwrap();
        let service = CasService::new(
            CasCore::with_daemon(temp.path().to_path_buf(), None, None),
            #[cfg(feature = "mcp-proxy")]
            None,
        );
        let arguments = serde_json::json!({"action":"message"});
        let budget = std::time::Duration::from_millis(10);
        let committed = async {
            super::super::mutation_receipt::message_committed(42);
            std::future::pending().await
        };
        let (committed, unknown) = tokio::join!(
            service.call_with_deadline("coordination", arguments.as_object(), budget, committed),
            service.call_with_deadline(
                "coordination",
                arguments.as_object(),
                budget,
                std::future::pending()
            ),
        );
        let committed = committed.unwrap_err().data.unwrap();
        assert_eq!(committed["mutation_outcome"], "COMMITTED");
        assert_eq!(committed["notification_id"], 42);
        let unknown = unknown.unwrap_err();
        let data = unknown.data.unwrap();
        // cas-cd0f: the uncommitted send keeps running under its continuation.
        assert_eq!(data["mutation_outcome"], "IN_PROGRESS");
        assert!(data["notification_id"].is_null());
        assert_eq!(data["budget_ms"], 10);
        assert!(data["elapsed_ms"].as_u64().unwrap() >= 10);
    }

    #[tokio::test]
    async fn slow_factory_context_preserves_result_and_retains_late_mail_cas_e4a8() {
        use crate::mcp::server::CasCore;
        use crate::mcp::tools::service::CasService;
        let temp = tempfile::tempdir().unwrap();
        let service = CasService::new(
            CasCore::with_daemon(temp.path().to_path_buf(), None, None),
            #[cfg(feature = "mcp-proxy")]
            None,
        );
        let (tx, rx) = tokio::sync::oneshot::channel();
        *service.factory_context.lock().await = Some(tokio::spawn(async move { rx.await.ok() }));
        let result = service
            .append_factory_context_with_budget(
                Ok(CasCore::success("notification_id: 42")),
                std::time::Duration::from_millis(10),
            )
            .await
            .unwrap();
        assert_eq!(result.content.len(), 1);
        assert!(
            service.factory_context.lock().await.is_some(),
            "late mail must remain reachable"
        );
        tx.send("late mail".into()).unwrap();
        let result = service
            .append_factory_context_with_budget(
                Ok(CasCore::success("next result")),
                std::time::Duration::from_secs(1),
            )
            .await
            .unwrap();
        assert_eq!(result.content.len(), 2);
        assert!(
            serde_json::to_string(&result)
                .unwrap()
                .contains("late mail")
        );
        assert!(
            service.factory_context.lock().await.is_none(),
            "delivered once"
        );
    }

    /// cas-7f57a: the worker sees its own prompt occupancy, not cumulative billing.
    #[tokio::test]
    async fn codex_worker_response_reports_measured_context_cas_7f57a() {
        use crate::{mcp::{CasCore, CasService}, test_support::TestEnvGuard};
        let mut env = TestEnvGuard::temp_home();
        env.set("CAS_AGENT_NAME", "context-worker");
        env.set("CAS_AGENT_ROLE", "worker");
        env.remove(crate::internal_llm::INTERNAL_LLM_ENV);
        let root = env.home().join("project/.cas");
        std::fs::create_dir_all(&root).unwrap();
        let core = CasCore::with_daemon(root.clone(), None, None);
        core.register_agent("context-session".into(), "context-worker".into(), None).unwrap();
        let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
        let account = env.home().join("codex-account");
        let sessions = account.join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let rollout = sessions.join("rollout-context-session.jsonl");
        let store = service.inner.open_agent_store().unwrap();
        let mut worker = store.get("context-session").unwrap();
        worker.metadata.insert("worker_cli".into(), "codex".into());
        worker.metadata.insert("worker_account_dir".into(), account.display().to_string());
        store.update(&worker).unwrap();
        let mut config = crate::config::Config::load(&root).unwrap();
        config.factory.get_or_insert_with(Default::default).context_recycle_threshold_percent = 50;
        for restart in [false, true] {
            config.factory.as_mut().unwrap().restart_worker_between_tasks = restart;
            config.save(&root).unwrap();
            for (input, window, expected) in [(226000, Some(475000), None),
                (268000, Some(475000), Some(Some(56))),
                (268000, Some(475000), None), // Same occupancy bucket is not repeated.
                (28000, Some(475000), None), (268000, None, Some(None))] {
                let row = serde_json::json!({"type":"event_msg", "payload":{"type":"token_count",
                    "info":{"total_token_usage":{"input_tokens":9000000},
                    "last_token_usage":{"input_tokens":input}, "model_context_window":window}}});
                std::fs::write(&rollout, format!("{row}\n")).unwrap();
                let original = CasCore::success("original result");
                let output = service.append_factory_context(Ok(original.clone())).await.unwrap();
                let text = serde_json::to_string(&output).unwrap();
                assert!(text.contains("original result"));
                if let Some(percent) = expected {
                    if let Some(percent) = percent {
                        assert!(text.contains(&format!("{percent}%")), "{text}");
                    } else {
                        assert_ne!(result_text(&output), result_text(&original));
                        assert!(!text.contains('%'), "unknown capacity must not invent a percentage: {text}");
                    }
                } else {
                    assert_eq!(result_text(&output), result_text(&original));
                }
            }
        }
    }

    #[tokio::test]
    async fn response_fallback_preserves_result_and_surfaces_mail_once() {
        use crate::mcp::server::CasCore;
        use crate::mcp::tools::service::CasService;
        use crate::test_support::TestEnvGuard;
        use cas_store::{PromptQueueStore, SqlitePromptQueueStore};
        let temp = tempfile::tempdir().unwrap();
        let _env = TestEnvGuard::with_optional_vars(&[
            ("CAS_AGENT_NAME", Some("response-worker")),
            ("CAS_AGENT_ROLE", Some("worker")),
            ("CAS_FACTORY_SESSION", Some("response-factory")),
            (crate::internal_llm::INTERNAL_LLM_ENV, None),
        ]);
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        core.register_agent("response-session".into(), "response-worker".into(), None)
            .unwrap();
        let service = CasService::new(
            core,
            #[cfg(feature = "mcp-proxy")]
            None,
        );
        let account = temp.path().join("account");
        let slug: String = std::env::current_dir()
            .unwrap()
            .to_string_lossy()
            .chars()
            .map(|c| if matches!(c, '/' | '.') { '-' } else { c })
            .collect();
        let transcripts = account.join("projects").join(slug);
        std::fs::create_dir_all(&transcripts).unwrap();
        std::fs::write(
            transcripts.join("response-session.jsonl"),
            r#"{"type":"user","promptId":"response-turn","message":{"content":"continue"}}"#,
        )
        .unwrap();
        let store = service.inner.open_agent_store().unwrap();
        let mut agent = store.get("response-session").unwrap();
        agent.metadata.insert(
            "worker_account_dir".into(),
            account.to_string_lossy().into_owned(),
        );
        agent.metadata.insert("worker_cli".into(), "claude".into());
        store.update(&agent).unwrap();
        assert_eq!(agent.role, crate::types::AgentRole::Worker);
        assert_eq!(agent.name, "response-worker");
        assert_eq!(
            service.inner.get_registered_agent_id_read_only().unwrap(),
            agent.id
        );
        assert_eq!(
            super::caller_transcript_path(&agent),
            Some(transcripts.join("response-session.jsonl"))
        );
        let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
        queue.init().unwrap();
        queue
            .enqueue_with_session(
                "supervisor",
                "response-worker",
                "mail via MCP fallback",
                "response-factory",
            )
            .unwrap();
        let output = service
            .append_factory_context(Ok(CasCore::success("original result")))
            .await
            .unwrap();
        assert_eq!(output.content.len(), 2);
        let text = serde_json::to_string(&output).unwrap();
        assert!(text.contains("original result"));
        assert!(text.contains("mail via MCP fallback"));
        let repeated = service
            .append_factory_context(Ok(CasCore::success("next result")))
            .await
            .unwrap();
        assert_eq!(repeated.content.len(), 1);
    }

    /// cas-badb (GH #1302): a subagent (here a task-verifier) shares its
    /// parent's MCP server. Its CAS tool calls must neither show nor consume
    /// the parent's mail; the parent's own next call still receives it.
    #[tokio::test]
    async fn subagent_mcp_call_does_not_consume_parent_mail_cas_badb() {
        use crate::mcp::server::CasCore;
        use crate::mcp::tools::service::CasService;
        use crate::test_support::TestEnvGuard;
        use cas_store::{DeliveryStage, PromptQueueStore, SqlitePromptQueueStore, SurfacingSource};
        let temp = tempfile::tempdir().unwrap();
        let _env = TestEnvGuard::with_optional_vars(&[
            ("CAS_AGENT_NAME", Some("parent-supervisor")),
            ("CAS_AGENT_ROLE", Some("supervisor")),
            ("CAS_FACTORY_SUPERVISOR_CLI", Some("claude")),
            ("CAS_FACTORY_SESSION", Some("badb-factory")),
            (crate::internal_llm::INTERNAL_LLM_ENV, None),
        ]);
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        core.register_agent("parent-session".into(), "parent-supervisor".into(), None)
            .unwrap();
        let service = CasService::new(
            core,
            #[cfg(feature = "mcp-proxy")]
            None,
        );
        let account = temp.path().join("account");
        let slug: String = std::env::current_dir()
            .unwrap()
            .to_string_lossy()
            .chars()
            .map(|c| if matches!(c, '/' | '.') { '-' } else { c })
            .collect();
        let transcripts = account.join("projects").join(slug);
        let subagents = transcripts.join("parent-session").join("subagents");
        std::fs::create_dir_all(&subagents).unwrap();
        let tool_use = |id: &str, sidechain: bool| {
            serde_json::json!({
                "type": "assistant",
                "isSidechain": sidechain,
                "message": {"content": [{"type": "tool_use", "id": id, "name": "mcp__cas__task"}]},
            })
            .to_string()
        };
        // The parent's transcript names the verifier's call only inside a
        // sidechain record and a tool result, never as its own tool_use.
        let parent = [
            serde_json::json!({"type":"user", "promptId":"parent-turn",
                "timestamp": (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339(),
                "message":{"content":"continue"}})
            .to_string(),
            tool_use("toolu_parent", false),
            tool_use("toolu_sidechain", true),
            serde_json::json!({"type": "user", "message": {"content": [
                {"type": "tool_result", "tool_use_id": "toolu_verifier"}]}})
            .to_string(),
        ]
        .join("\n");
        std::fs::write(transcripts.join("parent-session.jsonl"), &parent).unwrap();
        std::fs::write(
            subagents.join("agent-verifier.jsonl"),
            tool_use("toolu_verifier", false),
        )
        .unwrap();
        let store = service.inner.open_agent_store().unwrap();
        let mut agent = store.get("parent-session").unwrap();
        agent.metadata.insert(
            "worker_account_dir".into(),
            account.to_string_lossy().into_owned(),
        );
        agent.metadata.insert("worker_cli".into(), "claude".into());
        store.update(&agent).unwrap();
        let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
        queue.init().unwrap();
        let first_body = "peer ask for the parent ".to_owned() + &"a".repeat(2_600);
        let first = queue
            .enqueue_with_summary(
                "worker-a",
                "parent-supervisor",
                &crate::supervisor_message_wakes::attach_waking_kind(&first_body, "ask"),
                Some("badb-factory"),
                Some("review the pending branch"),
            )
            .unwrap();
        // The harness accepted the transport, but no recipient turn carried the body.
        queue.mark_transport_delivered(first).unwrap();
        queue
            .record_recipient_surfaced(
                first,
                "parent-supervisor",
                SurfacingSource::TransportDelivered,
            )
            .unwrap();
        let second_body = "next pending request ".to_owned() + &"b".repeat(2_600);
        let second = queue
            .enqueue_with_summary(
                "worker-b",
                "parent-supervisor",
                &crate::supervisor_message_wakes::attach_waking_kind(&second_body, "ask"),
                Some("badb-factory"),
                Some("second pending decision"),
            )
            .unwrap();
        let before = queue.message_delivery_report(first).unwrap().unwrap();
        assert_eq!(before.stage, DeliveryStage::Delivered);
        assert!(before.confirmed_at.is_none());
        // pin: the existing message_status JSON field must distinguish handoff from rendering.
        assert_eq!(
            serde_json::to_value(&before).unwrap()["recipient_receipt"],
            "transport_delivered"
        );
        let budget = std::time::Duration::from_millis(500);

        for caller in [
            Some("toolu_verifier"),
            Some("toolu_sidechain"),
            Some("toolu_unknown"),
            None,
        ] {
            let output = service
                .append_factory_context_for_caller(
                    Ok(CasCore::success("verifier result")),
                    budget,
                    caller.map(str::to_owned),
                )
                .await
                .unwrap();
            assert_eq!(
                output.content.len(),
                1,
                "{caller:?} must not see the parent's mail"
            );
            assert_eq!(
                queue.recipient_receipt(first, "parent-supervisor").unwrap(),
                Some(SurfacingSource::TransportDelivered)
            );
            assert!(
                queue
                    .message_delivery_report(first)
                    .unwrap()
                    .unwrap()
                    .confirmed_at
                    .is_none()
            );
        }
        // The next real parent turn automatically takes the provisional handoff.
        let next = serde_json::json!({"type":"user", "promptId":"parent-next-turn",
            "timestamp": chrono::Utc::now().to_rfc3339(), "message":{"content":"continue again"}});
        let transcript = transcripts.join("parent-session.jsonl");
        std::fs::write(
            &transcript,
            format!("{parent}\n{next}\n{}", tool_use("toolu_parent_next", false)),
        )
        .unwrap();
        let hook = crate::hooks::HookInput {
            session_id: "parent-session".into(),
            agent_role: Some("supervisor".into()),
            transcript_path: Some(transcript.to_string_lossy().into_owned()),
            ..Default::default()
        };
        let block = crate::hooks::handlers::handlers_middle::factory_inbox::surface_factory_inbox(
            Some(temp.path()),
            &hook,
        )
        .unwrap();
        assert!(block.contains(&format!("(msg {first})")));
        assert!(!block.contains(&first_body));
        let snapshot_fields = block[block.find("<cas-state>").unwrap()..].trim().splitn(3, '\n').nth(2).unwrap();
        assert!(!block.contains(&second_body), "overflow must remain unread");
        assert!(block.contains(&second.to_string()));
        // pin: overflow is actionable by id and original summary, not an anonymous count.
        assert!(block.contains("second pending decision"), "{block}");
        let rendered = queue.message_delivery_report(first).unwrap().unwrap();
        assert_eq!(
            rendered.recipient_receipt,
            Some(SurfacingSource::HookSurfaced)
        );
        assert!(rendered.confirmed_at.is_some());
        assert!(
            queue
                .message_delivery_report(second)
                .unwrap()
                .unwrap()
                .confirmed_at
                .is_none()
        );
        // The parent's next tool boundary recovers overflow without an explicit inbox poll.
        assert!(crate::state_snapshot::reset(temp.path(), &hook).is_none());
        let output = service
            .append_factory_context_for_caller(
                Ok(CasCore::success("parent result")),
                budget,
                Some("toolu_parent_next".into()),
            )
            .await
            .unwrap();
        assert_eq!(output.content.len(), 2);
        assert!(result_text(&output).contains(&format!("(msg {second})")));
        assert!(!result_text(&output).contains(&second_body));
        assert!(output.content.iter().filter_map(|block| block.as_text()).any(|text| text.text.contains(snapshot_fields)));
        assert_eq!(
            queue
                .recipient_receipt(second, "parent-supervisor")
                .unwrap(),
            Some(SurfacingSource::HookSurfaced)
        );
    }

    #[test]
    fn claude_tool_use_id_reads_call_meta_cas_badb() {
        let meta: rmcp::model::MetaObject =
            serde_json::from_value(serde_json::json!({"claudecode/toolUseId": "toolu_1"})).unwrap();
        assert_eq!(super::claude_tool_use_id(Some(&meta)).as_deref(), Some("toolu_1"));
        assert_eq!(super::claude_tool_use_id(None), None);
        let empty: rmcp::model::MetaObject = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(super::claude_tool_use_id(Some(&empty)), None);
    }

    #[tokio::test]
    async fn response_fallback_does_not_replay_transport_delivered_mail() {
        use crate::mcp::server::CasCore;
        use crate::mcp::tools::service::CasService;
        use crate::test_support::TestEnvGuard;
        use cas_store::{PromptQueueStore, SqlitePromptQueueStore};

        let temp = tempfile::tempdir().unwrap();
        let _env = TestEnvGuard::with_optional_vars(&[
            ("CAS_AGENT_NAME", Some("response-worker")),
            ("CAS_AGENT_ROLE", Some("worker")),
            ("CAS_FACTORY_SESSION", Some("response-factory")),
            (crate::internal_llm::INTERNAL_LLM_ENV, None),
        ]);
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        core.register_agent("response-session".into(), "response-worker".into(), None)
            .unwrap();
        let service = CasService::new(
            core,
            #[cfg(feature = "mcp-proxy")]
            None,
        );
        let account = temp.path().join("account");
        let slug: String = std::env::current_dir()
            .unwrap()
            .to_string_lossy()
            .chars()
            .map(|c| if matches!(c, '/' | '.') { '-' } else { c })
            .collect();
        let transcripts = account.join("projects").join(slug);
        std::fs::create_dir_all(&transcripts).unwrap();
        std::fs::write(
            transcripts.join("response-session.jsonl"),
            r#"{"type":"user","promptId":"response-turn","message":{"content":"continue"}}"#,
        )
        .unwrap();
        let store = service.inner.open_agent_store().unwrap();
        let mut agent = store.get("response-session").unwrap();
        agent.metadata.insert(
            "worker_account_dir".into(),
            account.to_string_lossy().into_owned(),
        );
        agent.metadata.insert("worker_cli".into(), "claude".into());
        store.update(&agent).unwrap();
        let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
        queue.init().unwrap();
        let id = queue
            .enqueue_with_session(
                "supervisor",
                "response-worker",
                "mail already injected by transport",
                "response-factory",
            )
            .unwrap();
        queue.mark_transport_delivered(id).unwrap();

        let output = service
            .append_factory_context(Ok(CasCore::success("original result")))
            .await
            .unwrap();
        assert_eq!(output.content.len(), 2);
        assert!(!result_text(&output).contains('%'));
        assert!(
            !serde_json::to_string(&output)
                .unwrap()
                .contains("mail already injected by transport")
        );
    }

    #[tokio::test(start_paused = true)]
    async fn cas_108b_committed_task_actions_preserve_identity_and_recovery() {
        use crate::mcp::server::CasCore;
        use crate::mcp::tools::service::{CasService, mutation_receipt};
        let _env = crate::test_support::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let core = CasCore::with_daemon(dir.path().join(".cas"), None, None);
        std::fs::create_dir_all(&core.cas_root).unwrap();
        let tasks = core.open_task_store().unwrap();
        let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
        for (action, id, status, kind, deadline) in [
            ("start", "cas-start", cas_types::TaskStatus::InProgress, "start_context", false),
            ("notes", "cas-notes", cas_types::TaskStatus::Open, "task_notes", false),
            ("close", "cas-close", cas_types::TaskStatus::Closed, "close_outcome", false),
            ("start", "cas-start-deadline", cas_types::TaskStatus::InProgress, "start_context", true),
        ] {
            tasks.add(&cas_types::Task::new(id.into(), "slow task operation".into())).unwrap();
            let args = serde_json::json!({"action":action, "id":id});
            let store = tasks.clone();
            let (resume, held) = tokio::sync::oneshot::channel();
            let (finished, continued) = tokio::sync::oneshot::channel();
            let answer = service.call_with_deadline_and_grace(
                "task", args.as_object(), std::time::Duration::from_secs(55),
                if deadline { std::time::Duration::from_secs(60) } else { std::time::Duration::ZERO }, async move {
                    let mut task = store.get(id).unwrap();
                    task.status = status;
                    store.update(&task).unwrap();
                    mutation_receipt::task_terminal_committed(id);
                    held.await.unwrap();
                    store.append_note(id, "caller-provided follow-up payload").unwrap();
                    finished.send(()).unwrap();
                    Ok(rmcp::model::CallToolResult::success(vec![]))
                },
            ).await.unwrap();
            let data = answer.structured_content.as_ref().expect("machine recovery receipt");
            assert_eq!(data["mutation_outcome"], "COMMITTED");
            assert_eq!(data["action"], action);
            assert_eq!(data["task_id"], id);
            assert_eq!(data["recovery"]["kind"], kind);
            assert_eq!(data["recovery"]["tool"], "task");
            assert_eq!(data["recovery"]["arguments"], serde_json::json!({
                "action":"notes", "id":id, "offset":0, "limit":1600,
            }));
            assert_eq!(tasks.get(id).unwrap().status, status);
            assert!(tasks.get(id).unwrap().notes.is_empty());
            resume.send(()).unwrap();
            continued.await.unwrap();
            // Recovery uses the real task dispatcher and reads the one durable payload.
            use rmcp::handler::server::wrapper::Parameters;
            let read = service.task(Parameters(serde_json::from_value(
                data["recovery"]["arguments"].clone(),
            ).unwrap())).await.unwrap();
            assert_eq!(read.is_error, Some(false));
            assert_eq!(tasks.get(id).unwrap().notes.matches("caller-provided follow-up payload").count(), 1);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cas_108b_slow_task_reads_return_executable_pagination() {
        use crate::mcp::server::CasCore;
        use crate::mcp::tools::service::CasService;
        use rmcp::handler::server::wrapper::Parameters;
        let _env = crate::test_support::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let core = CasCore::with_daemon(dir.path().join(".cas"), None, None);
        std::fs::create_dir_all(&core.cas_root).unwrap();
        let tasks = core.open_task_store().unwrap();
        let mut task = cas_types::Task::new("cas-slow-read".into(), "large task".into());
        task.notes = "caller supplied history\n".repeat(1000);
        tasks.add(&task).unwrap();
        let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
        for (index, (action, offset, limit)) in [("show", 0, 1600), ("get", 0, 1600), ("notes", 0, 1600), ("notes", 32, 2000)].into_iter().enumerate() {
            let args = serde_json::json!({"action":action, "id":task.id, "full":true, "offset":offset, "limit":limit});
            let sender = service.clone();
            let request = serde_json::from_value(args.clone()).unwrap();
            let error = service.call_with_deadline(
                "task", args.as_object(), std::time::Duration::from_secs(55 * (index as u64 + 1)), async move {
                    let read = sender.task(Parameters(request)).await.unwrap();
                    assert_eq!(read.is_error, Some(false));
                    std::future::pending().await
                },
            ).await.unwrap_err();
            let data = error.data.unwrap();
            assert_eq!(data["mutation_outcome"], "NOT_APPLICABLE");
            assert_eq!(data["code"], "task_read_paginate");
            assert_eq!(data["recovery"]["tool"], "task");
            assert_eq!(data["recovery"]["arguments"], serde_json::json!({
                "action":action, "id":task.id, "full":false, "offset":offset, "limit":1600,
            }));
            let read = service.task(Parameters(serde_json::from_value(
                data["recovery"]["arguments"].clone(),
            ).unwrap())).await.unwrap();
            assert_eq!(read.is_error, Some(false));
            assert!(super::first_tool_text(&read).unwrap().len() < 1800);
            assert_eq!(tasks.get(&task.id).unwrap().notes, task.notes);
        }
        // A notes write with full=true is not a read-only retry candidate.
        let args = serde_json::json!({"action":"notes", "id":task.id, "notes":"caller payload", "full":true});
        let sender = service.clone();
        let request = serde_json::from_value(args.clone()).unwrap();
        let error = service.call_with_deadline(
            "task", args.as_object(), std::time::Duration::from_secs(300), async move {
                sender.task(Parameters(request)).await.unwrap();
                std::future::pending().await
            },
        ).await.unwrap_err();
        let data = error.data.unwrap();
        assert_eq!(data["mutation_outcome"], "COMMITTED");
        assert!(data["recovery"].is_null());
        assert!(data["code"].is_null());
        assert_eq!(tasks.get(&task.id).unwrap().notes.matches("caller payload").count(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn read_only_search_deadline_cas_533a() {
        use crate::mcp::server::CasCore;
        use crate::mcp::tools::service::CasService;
        use crate::test_support::TestEnvGuard;
        use rmcp::handler::server::wrapper::Parameters;
        let _env = TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        let tasks = core.open_task_store().unwrap();
        tasks.init().unwrap();
        tasks.add(&cas_types::Task::new("cas-1214".into(), "Search evidence".into())).unwrap();
        let service = CasService::new(
            core,
            #[cfg(feature = "mcp-proxy")]
            None,
        );
        let arguments = serde_json::json!({
            "action": "search", "query": "cas-1214", "doc_type": "task",
            "limit": 3, "include_source": true, "max_tokens": 2000,
        });
        let sender = service.clone();
        let request = serde_json::from_value(arguments.clone()).unwrap();
        let call = async move {
            let result = sender.search(Parameters(request)).await.unwrap();
            assert!(result_text(&result).contains("cas-1214"));
            // Hold the response after the real incident's search has run.
            std::future::pending::<Result<rmcp::model::CallToolResult, rmcp::ErrorData>>().await
        };
        let error = service.call_with_deadline(
            "search", arguments.as_object(), std::time::Duration::from_secs(55), call,
        ).await.unwrap_err();
        assert_eq!(error.code, rmcp::model::ErrorCode::INTERNAL_ERROR);
        let data = error.data.unwrap();
        assert_eq!(data["mutation_outcome"], "NOT_APPLICABLE");
        assert!(data["notification_id"].is_null());
        assert_eq!(data["budget_ms"], 55_000);
        let timings = data["timings"].as_str().unwrap();
        for phase in ["search_index_open=", "search_task_load=", "search_task_refresh=", "search_lookup="] {
            assert!(timings.contains(phase), "missing machine phase {phase}: {timings}");
        }
    }

    #[test]
    fn timeout_backstop_never_treats_task_close_as_read_only() {
        assert!(potentially_mutating_call("task", "close"));
        assert!(!potentially_mutating_call("task", "show"));
        assert!(potentially_mutating_call("unknown_future_tool", "anything"));
        for action in ["observe", "retrieval_feedback", "entity_extract", "future_action"] {
            assert!(potentially_mutating_call("search", action), "{action}");
        }
    }

    /// cas-b538: these server instructions and the worker launch contract name
    /// one tool list per role. Each surface's list is read back from its
    /// rendered text, in order.
    #[test]
    fn every_surface_names_the_same_role_tool_lists() {
        use cas_types::tool_contract::{SUPERVISOR_TOOLS, WORKER_TOOLS};
        let prefixed = |text: &str, prefix: &str| -> Vec<String> {
            text.split(prefix)
                .skip(1)
                .map(|rest| rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect())
                .collect()
        };

        let contract = cas_pty::claude_worker_contract("worker-a");
        let load = contract.split(" Load ").nth(1).and_then(|rest| rest.split(';').next()).unwrap_or_default();
        assert_eq!(prefixed(load, "mcp__cas__"), WORKER_TOOLS, "{contract}");

        let instructions = super::server_instructions();
        let listed = |segment: &str| -> Vec<String> {
            segment.split([',', ' ']).filter(|word| !word.is_empty() && *word != "and").map(str::to_string).collect()
        };
        let worker = instructions.split(" load ").nth(1).and_then(|rest| rest.split(" together").next()).unwrap_or_default();
        let added = instructions.split("supervisors add ").nth(1).map(|rest| rest.trim_end_matches('.')).unwrap_or_default();
        assert_eq!(listed(worker), WORKER_TOOLS, "{instructions}");
        assert_eq!([listed(worker), listed(added)].concat(), SUPERVISOR_TOOLS, "{instructions}");

        // No published tool description sends agents to a Grep tool they lack.
        let grep_tool = regex::Regex::new(r"\bGrep\b").unwrap();
        for tool in crate::mcp::tools::service::CasService::tool_definitions_for_build() {
            let description = tool.description.as_deref().unwrap_or_default();
            assert!(!grep_tool.is_match(description), "{}: {description}", tool.name);
        }
    }
}
