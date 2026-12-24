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

use crate::server::CasCore;
use crate::tools::service::CasService;

/// Always injected by the client, and cut at 2 KB by Claude Code: keep it to
/// routing guidance, well under 200 characters. The load lists are the role
/// lists the CLAUDE.md block and launch contracts name (cas-b538).
pub(crate) fn server_instructions() -> String {
    use cas_types::tool_contract::{SUPERVISOR_TOOLS, WORKER_TOOLS};
    format!(
        "Call Cassy MCP tools directly. In Codex use mcp__cs__<tool> outside functions.exec. If deferred, load {} together. Factory supervisors add {}.",
        WORKER_TOOLS.join(", "),
        SUPERVISOR_TOOLS[WORKER_TOOLS.len()..].join(", ")
    )
}

/// Newest MCP revision Cassy negotiates. rmcp would otherwise echo any newer
/// revision a client requests; the ceiling keeps the handshake and result
/// shapes clients have always received.
pub(crate) const MCP_PROTOCOL_VERSION: ProtocolVersion = ProtocolVersion::V_2025_03_26;

const WORKER_MCP_ACTIVITY_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);
const MCP_HEARTBEAT_INTERVAL: std::time::Duration =
    std::time::Duration::from_secs(cas_types::DEFAULT_HEARTBEAT_INTERVAL_SECS);

/// Reserve before any identity/store lookup, without holding a mutex across
/// SQLite. Concurrent clones skip an in-progress attempt; a failed attempt
/// releases its reservation so registration or transient errors can recover.
struct WorkerMcpActivityPermit<'a> {
    state: &'a std::sync::Mutex<crate::server::WorkerMcpActivityState>,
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
    use crate::server::AgentIdentitySource;
    let already_bound = core.agent_id.get().is_some();
    let id = core.get_registered_agent_id_read_only().ok()?;
    // A first request can resolve the registered server session from its
    // environment/PID mapping. Public registration must never rebind it.
    if !already_bound {
        let _ = core.bind_agent_identity(id.clone(), AgentIdentitySource::ServerInternal);
    }
    if !core.has_server_internal_identity(&id) { return None; }
    // Not a reload by ID: a successor that reused it is not this caller.
    let agent = core.current_registration(&id)?;
    Some((core.open_agent_store().ok()?, agent))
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
        .is_some_and(|(agents, agent)| agents.heartbeat_registration(&agent).unwrap_or(false));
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
                .enable_tool_list_changed()
                .enable_resources()
                .enable_resources_list_changed()
                .enable_prompts()
                .build(),
        );
        info.protocol_version = MCP_PROTOCOL_VERSION;
        info.server_info = Implementation::new("cas", cas_types::CAS_VERSION)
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
            let role = crate::harness_policy::role_name_from_env().unwrap_or_default();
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
    if context.arguments.as_ref().is_none_or(|args| !args.contains_key("action"))
        && route.attr.input_schema.get("required").and_then(|v| v.as_array())
            .is_some_and(|fields| fields.iter().any(|field| field == "action"))
    {
        let hint = match name.as_str() {
            "task" => r#"For example, {"action":"list"}."#,
            "coordination" => r#"For example, {"action":"peers"}."#,
            _ => "Choose an action from this tool's input schema.",
        };
        return Err(rmcp::ErrorData::invalid_params(
            format!("{name} requires a top-level `action` argument. {hint}"), None,
        ));
    }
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
pub fn caller_transcript_path(agent: &crate::types::Agent) -> Option<std::path::PathBuf> {
    if super::factory_ops::worker_cli_from_agent(agent) != cas_mux::SupervisorCli::Claude {
        return None;
    }
    let cwd = std::env::current_dir().ok()?;
    let slug = crate::factory_context_reset::claude_project_slug(&cwd.to_string_lossy());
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

pub fn response_grace(tool: &str, arguments: Option<&serde_json::Map<String, serde_json::Value>>) -> std::time::Duration {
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

pub type ToolResult = Result<rmcp::model::CallToolResult, rmcp::ErrorData>;

/// cas-3b81: the note label carrying a late close's final outcome.
const LATE_CLOSE_NOTE_MARKER: &str = "CLOSE_OUTCOME";
/// cas-3937: marks a task note recording work that finished after a
/// COMMITTED early answer.
const POST_COMMIT_NOTE_MARKER: &str = "POST_COMMIT_OUTCOME";

pub fn first_tool_text(result: &rmcp::model::CallToolResult) -> Option<&str> {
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
        "arguments": {"action": "notes", "id": id, "offset": 0, "limit": crate::tools::core::task::TASK_PAGE_LIMIT},
    }));
    let hint = receipt.task_id().map(|id| format!(
        "\nRead: task action=notes id={id} offset=0 limit={}",
        crate::tools::core::task::TASK_PAGE_LIMIT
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
    #[cfg(any(test, feature = "test-support"))]
    pub async fn call_with_deadline<F>(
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

    pub async fn call_with_deadline_and_grace<F>(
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
            let _memory_call = crate::server::memory::Call::started();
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
                        let limit = args
                            .get("limit")
                            .and_then(serde_json::Value::as_u64)
                            .unwrap_or(crate::tools::core::task::TASK_PAGE_LIMIT as u64)
                            .clamp(
                                crate::tools::core::task::TASK_PAGE_MIN_LIMIT as u64,
                                crate::tools::core::task::TASK_PAGE_LIMIT as u64,
                            );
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
    #[cfg(any(test, feature = "test-support"))]
    pub async fn append_factory_context(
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
    pub async fn append_factory_context_for_caller(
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
                let input = cas_core::hooks::HookInput {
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
                let fallback = crate::host::hooks::fallback_context(&this.inner.cas_root, &input);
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
                    crate::tools::truncate_str(&text, 400).to_string()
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
                "arguments": {"action": "notes", "id": task_id, "offset": 0, "limit": crate::tools::core::task::TASK_PAGE_LIMIT},
            },
            "elapsed_ms": start.elapsed().as_millis() as u64, "budget_ms": budget.as_millis() as u64,
            "timings": timings,
        }));
        Ok(answer)
    }

    pub fn record_late_close_outcome(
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
                    crate::tools::core::task::lifecycle::close_ops::gate_text::compact_receipt(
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

pub fn potentially_mutating_call(tool_name: &str, action: &str) -> bool {
    match tool_name {
        "task" => !matches!(
            action,
            "show" | "list" | "ready" | "blocked" | "dep_list" | "available" | "mine"
        ),
        "memory" => !matches!(action, "get" | "list" | "recent" | "history" | "as_of"),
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
mod tests;
