//! MCP Tools Service for Cassy
//!
//! This module exposes consolidated meta-tools:
//! - cas_memory: All memory/entry operations
//! - cas_task: All task and dependency operations
//! - cas_rule: All rule operations
//! - cas_skill: All skill operations
//! - cas_coordination: Agent identity, messaging and reminders
//! - cas_search: Search, context, and entity operations
//! - cas_system: Diagnostics, stats, and maintenance
//! - cas_verification: Task quality gates
//! - cas_team: Team collaboration
//! - cas_pattern: Personal patterns
//! - cas_spec: Specifications
//! - cas_artifact: Publish and inspect durable task artifacts
//! - theme: Read, preview, set and revert Commander's theme
//! - mcp_search: Search tools across connected upstream MCP servers
//! - mcp_execute: Execute tool calls across connected upstream MCP servers

use std::borrow::Cow;
use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::ContentBlock;
use rmcp::model::{CallToolResult, ErrorCode};
use rmcp::{ErrorData as McpError, tool, tool_router};

use self::agent_search_system::message::delivery::{MessageDelivery, ReceiptPolicy};
use crate::async_runtime::heap_future;
use crate::server::CasCore;
use crate::tools::FixyRequest;

mod imports;

pub struct Application;

/// The application owns the operator wire format and factory activity tracking.
pub trait ServiceUiHooks: std::any::Any + Send + Sync {
    fn messages(&self) -> &'static MessageDelivery;
    fn receipt_policy(&self) -> &'static ReceiptPolicy;
    fn record_supervisor_mcp_call(&self);
}

static SERVICE_UI_HOST: std::sync::OnceLock<&'static dyn ServiceUiHooks> =
    std::sync::OnceLock::new();

pub fn install_service_ui_hooks(host: &'static dyn ServiceUiHooks) {
    let installed = *SERVICE_UI_HOST.get_or_init(|| host);
    crate::host::refuse_a_different_host(installed, host, "Cassy MCP service UI");
}

fn service_ui_host() -> &'static dyn ServiceUiHooks {
    *SERVICE_UI_HOST
        .get()
        .expect("Cassy MCP service UI host is not installed")
}

impl Application {
    /// Only a factory supervisor's calls are recorded, so no other caller
    /// reaches the application.
    pub(crate) fn record_supervisor_mcp_call() {
        if std::env::var("CAS_AGENT_ROLE").ok().as_deref() == Some("supervisor") {
            service_ui_host().record_supervisor_mcp_call();
        }
    }
}

/// The daemon's delivery deadlines and marker, shared by the receipt formatters.
pub(crate) fn receipt_policy() -> &'static ReceiptPolicy {
    service_ui_host().receipt_policy()
}

// Re-export types from cas-mcp for MCP tool parameters
pub use cas_mcp::{
    AgentRequest, ArtifactRequest, CoordinationRequest, ExecuteRequest, FactoryRequest,
    KnowledgeRequest, MemoryRequest, PatternRequest, RuleRequest, SearchContextRequest,
    SkillRequest, SpecRequest, SystemRequest, TaskRequest, TeamRequest, ThemeRequest,
    VerificationRequest,
};

// ============================================================================
// Git Blame Helper Types
// ============================================================================

/// A single line from git blame output
pub(super) struct GitBlameLine {
    pub(super) commit_hash: String,
    pub(super) line_number: usize,
    pub(super) author: String,
    pub(super) content: String,
}

/// Parse git blame porcelain format
pub(super) fn parse_git_blame_porcelain(content: &str) -> Vec<GitBlameLine> {
    let mut lines_iter = content.lines().peekable();
    let mut results = Vec::new();
    let mut line_number = 0usize;

    while let Some(header) = lines_iter.next() {
        // Header format: <hash> <orig-line> <final-line> [<num-lines>]
        let parts: Vec<&str> = header.split_whitespace().collect();
        if parts.is_empty() {
            continue;
        }

        let commit_hash = parts[0].to_string();

        // Read metadata lines until we hit the content line (starts with \t)
        let mut author = String::new();

        while let Some(line) = lines_iter.peek() {
            if line.starts_with('\t') {
                break;
            }
            let meta_line = lines_iter.next().unwrap();

            if let Some(author_val) = meta_line.strip_prefix("author ") {
                author = author_val.to_string();
            }
        }

        // Read content line (prefixed with tab)
        if let Some(content_line) = lines_iter.next() {
            line_number += 1;
            let content = content_line.strip_prefix('\t').unwrap_or(content_line);

            results.push(GitBlameLine {
                commit_hash,
                line_number,
                author,
                content: content.to_string(),
            });
        }
    }

    results
}

pub(super) use super::truncate_str;

/// Internal worktree request type used by handler methods.
/// The MCP-facing type is CoordinationRequest; this is used for internal dispatch.
#[derive(Debug)]
pub struct WorktreeRequest {
    pub action: String,
    pub id: Option<String>,
    pub task_id: Option<String>,
    pub all: Option<bool>,
    pub status: Option<String>,
    pub orphans: Option<bool>,
    pub dry_run: Option<bool>,
    pub force: Option<bool>,
    /// Explicit trunk merge intent (cas-0b32) — independent of force.
    pub allow_trunk: Option<bool>,
    /// cas-369f: remove worktree after merge (independent of force=dirty).
    pub cleanup: Option<bool>,
    pub supervisor_override: Option<bool>,
    pub reason: Option<String>,
}

// ============================================================================
// Tool Router Implementation
// ============================================================================

use rmcp::handler::server::router::tool::ToolRouter;

/// CAS MCP service with consolidated meta-tools
///
/// Provides action-based tools that consolidate related operations,
/// reducing MCP tool context overhead. Agent, factory, and worktree
/// tools are merged into a single `coordination` tool.
///
/// When a proxy engine is configured (via `.cas/proxy.toml`), two additional
/// tools (`mcp_search` and `mcp_execute`) are exposed for routing through
/// upstream MCP servers.
#[derive(Clone)]
pub struct CasService {
    pub inner: CasCore,
    /// MCP proxy engine for upstream server aggregation (optional).
    #[cfg(feature = "mcp-proxy")]
    pub proxy: Option<std::sync::Arc<cmcp_core::ProxyEngine>>,
    /// Tool router used internally by rmcp's #[tool_router] macro
    #[allow(dead_code)]
    tool_router: ToolRouter<Self>,
    /// Keep late context available for a later response instead of dropping mail.
    factory_context:
        std::sync::Arc<tokio::sync::Mutex<Option<tokio::task::JoinHandle<Option<String>>>>>,
    message_sweep_lock: std::sync::Arc<tokio::sync::Mutex<()>>,
    /// A tool future may outlive its response; backend retirement waits for it.
    pub tool_work: Arc<ToolWork>,
}

/// Nonblocking accounting: an abandoned idle request must never stop tools
/// from starting after the front's independent switch timeout.
#[derive(Default)]
pub struct ToolWork {
    active: AtomicUsize,
    idle: tokio::sync::Notify,
}

pub(crate) struct ToolWorkPermit(Arc<ToolWork>);

impl Drop for ToolWorkPermit {
    fn drop(&mut self) {
        if self.0.active.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.idle.notify_waiters();
        }
    }
}

impl ToolWork {
    pub(crate) fn permit(self: &Arc<Self>) -> ToolWorkPermit {
        self.active.fetch_add(1, Ordering::AcqRel);
        ToolWorkPermit(self.clone())
    }

    pub async fn wait_idle(&self) {
        loop {
            let changed = self.idle.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.active.load(Ordering::Acquire) == 0 { return; }
            changed.await;
        }
    }
}

impl CasService {
    pub async fn factory_remind(&self, req: FactoryRequest) -> Result<CallToolResult, McpError> {
        self.factory_remind_with(req, crate::host::host().reminder_hooks())
            .await
    }

    pub fn new(
        inner: CasCore,
        #[cfg(feature = "mcp-proxy")] proxy: Option<std::sync::Arc<cmcp_core::ProxyEngine>>,
    ) -> Self {
        Self {
            inner,
            #[cfg(feature = "mcp-proxy")]
            proxy,
            tool_router: Self::tool_router(),
            factory_context: Default::default(),
            message_sweep_lock: Default::default(),
            tool_work: Default::default(),
        }
    }

    /// The application's operator wire format, read when a message needs it so
    /// a service that sends none runs without the application.
    fn messages(&self) -> &'static MessageDelivery {
        service_ui_host().messages()
    }

    /// Names of all MCP tools registered on this service, in router order.
    ///
    /// Used by `cas serve` startup to log the actual registered tool set and to
    /// guard against shipping an empty registry (which would silently surface
    /// to the MCP client as "0 tools available" with no error). See cas-5c05.
    pub fn registered_tool_names(&self) -> Vec<String> {
        self.tool_router
            .list_all()
            .into_iter()
            .map(|t| t.name.into_owned())
            .collect()
    }

    /// Names compiled into this build without opening a store or starting an
    /// MCP server. Factory preflight uses this as local tool-availability
    /// evidence; an active MCP invocation separately records live observation.
    pub fn registered_tool_names_for_build() -> Vec<String> {
        Self::tool_router()
            .list_all()
            .into_iter()
            .map(|tool| tool.name.into_owned())
            .collect()
    }

    /// Tool definitions exactly as `tools/list` publishes them, with compact
    /// input schemas (see `tool_schema`).
    pub fn tool_definitions(&self) -> Vec<rmcp::model::Tool> {
        self.tool_router
            .list_all()
            .into_iter()
            .map(tool_schema::compact_tool)
            .collect()
    }

    /// [`Self::tool_definitions`] for this build, without opening a store.
    /// Tests pin the published surface (description length, action enums,
    /// schema size) against it.
    pub fn tool_definitions_for_build() -> Vec<rmcp::model::Tool> {
        Self::tool_router()
            .list_all()
            .into_iter()
            .map(tool_schema::compact_tool)
            .collect()
    }

    #[allow(dead_code)]
    fn success(text: impl Into<String>) -> CallToolResult {
        CasCore::success(text)
    }

    /// Append an advisory line to an already-successful result (cas-15f2).
    ///
    /// Used for a parameter that is accepted but has no effect: the caller
    /// should learn that, without the call failing. An error result is passed
    /// through untouched — a notice must never mask a real failure.
    fn append_notice(
        result: Result<CallToolResult, McpError>,
        notice: &str,
    ) -> Result<CallToolResult, McpError> {
        let Ok(mut ok) = result else {
            return result;
        };
        ok.content.push(ContentBlock::text(format!("\n\n{notice}")));
        Ok(ok)
    }

    fn error(code: ErrorCode, message: impl Into<String>) -> McpError {
        CasCore::error(code, message)
    }

    /// Resolve proxy authority exclusively from the server's registered Cassy
    /// identity and durable task leases. The dispatch payload never supplies
    /// any of these fields, so a caller cannot nominate a stronger role or a
    /// different task to an upstream policy.
    #[cfg(feature = "mcp-proxy")]
    fn proxy_caller(&self) -> Result<cmcp_core::ProxyCaller, McpError> {
        let agent_id = self.inner.get_registered_agent_id_read_only()?;
        let agent_store = self.inner.open_agent_store()?;
        let agent = agent_store.get(&agent_id).map_err(|_| {
            Self::error(
                ErrorCode::INVALID_REQUEST,
                "MCP proxy execution requires an authenticated registered Cassy session.",
            )
        })?;
        let mut active_task_ids: Vec<String> = agent_store
            .list_agent_leases(&agent_id)
            .map_err(|error| {
                Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    format!("Failed to resolve active task leases for MCP proxy policy: {error}"),
                )
            })?
            .into_iter()
            .map(|lease| lease.task_id)
            .collect();
        active_task_ids.sort();

        Ok(cmcp_core::ProxyCaller {
            agent_id: agent.id.clone(),
            role: agent.role,
            // Agent IDs are the canonical Cassy session IDs. Keep this explicit
            // in the proxy contract so policies do not have to infer it.
            session_id: agent.id,
            factory_session: agent.factory_session,
            active_task_ids,
        })
    }
}

#[tool_router]
impl CasService {
    // ========================================================================
    // cas_memory - All memory operations
    // ========================================================================

    #[tool(
        description = "Memory and opinions. RFC3339 validity dates."
    )]
    pub async fn memory(
        &self,
        Parameters(req): Parameters<MemoryRequest>,
    ) -> Result<CallToolResult, McpError> {
        let this = self.clone();
        panic_catch::dispatch_with_guidance("memory", this.inner.clone(), async move {
            Application::record_supervisor_mcp_call();
            let action = req.action.clone();
            let is_mutating = matches!(
                req.action.as_str(),
                "remember"
                    | "update"
                    | "replace"
                    | "delete"
                    | "archive"
                    | "unarchive"
                    | "helpful"
                    | "harmful"
                    | "mark_reviewed"
                    | "set_tier"
                    | "opinion_reinforce"
                    | "opinion_weaken"
                    | "opinion_contradict"
            );

            let result = match req.action.as_str() {
                "remember" => this.memory_remember(req).await,
                "get" => this.memory_get(req).await,
                "list" => this.memory_list(req).await,
                "update" => this.memory_update(req).await,
                "replace" => this.memory_replace(req).await,
                "history" => this.memory_history(req).await,
                "as_of" => this.memory_as_of(req).await,
                "delete" => this.memory_delete(req).await,
                "archive" => this.memory_archive(req).await,
                "unarchive" => this.memory_unarchive(req).await,
                "helpful" => this.memory_helpful(req).await,
                "harmful" => this.memory_harmful(req).await,
                "mark_reviewed" => this.memory_mark_reviewed(req).await,
                "recent" => this.memory_recent(req).await,
                "set_tier" => this.memory_set_tier(req).await,
                "opinion_reinforce" => this.memory_opinion_reinforce(req).await,
                "opinion_weaken" => this.memory_opinion_weaken(req).await,
                "opinion_contradict" => this.memory_opinion_contradict(req).await,
                _ => Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!(
                        "Unknown memory action: {}. Valid: {}",
                        req.action,
                        cas_mcp::actions::MEMORY_ACTIONS.join(", ")
                    ),
                )),
            };

            // Notify client of resource changes (Claude Code 2.1.0+)
            let succeeded = result.as_ref().is_ok_and(|result| result.is_error != Some(true));
            if is_mutating && succeeded {
                this.inner.notify_resources_changed().await;
            }

            // Track MCP tool usage
            crate::telemetry::track_mcp_tool("memory", &action, succeeded);

            result
        })
        .await
    }

    // ========================================================================
    // cas_task - All task operations
    // ========================================================================

    #[tool(
        description = "Task lifecycle and dependencies. Workers follow close guidance."
    )]
    pub async fn task(
        &self,
        Parameters(req): Parameters<TaskRequest>,
    ) -> Result<CallToolResult, McpError> {
        let this = self.clone();
        // cas-1567: box the action match once, as in coordination_dispatch.
        panic_catch::dispatch_with_guidance("task", this.inner.clone(), Box::pin(async move {
            Application::record_supervisor_mcp_call();
            let mut req = req;
            let action = canonical_task_action(&req.action).to_string();
            req.action.clone_from(&action);
            if req.branch.is_some() && action != "rebind_branch" {
                return Err(Self::error(ErrorCode::INVALID_PARAMS,
                    "branch is supported only for task action=rebind_branch"));
            }
            let event_task_id = req.id.clone().unwrap_or_default();
            let is_mutating = matches!(
                action.as_str(),
                "create"
                    | "update"
                    | "start"
                    | "close"
                    | "cancel"
                    | "reopen"
                    | "request_changes"
                    | "delete"
                    | "proposal_accept"
                    | "proposal_reject"
                    | "proposal_reconcile"
                    | "dep_add"
                    | "dep_remove"
                    | "claim"
                    | "release"
                    | "reset"
                    | "transfer"
                    | "rebind_branch"
                    | "recover_delivery"
            ) || (action == "notes" && req.notes.is_some());

            let result = match action.as_str() {
                "create" => this.task_create(req).await,
                "proposal_inbox" => this.task_proposal_inbox(req).await,
                "proposal_accept" => this.task_proposal_accept(req).await,
                "proposal_reject" => this.task_proposal_reject(req).await,
                "proposal_reconcile" => this.task_proposal_reconcile(req).await,
                "show" => this.task_show(req).await,
                "update" => this.task_update(req).await,
                "start" => this.task_start(req).await,
                "close" => {
                    // gate-audit[supervisor_override]: Selects manual-intervention attribution only; override authority is enforced by the delegated close handler.
                    let manual = if req.supervisor_override.unwrap_or(false) { None }
                        else { this.inner.resolve_live_supervisor_authority().ok() };
                    let was_closed = this.inner.open_task_store().ok().and_then(|s| s.get(&event_task_id).ok())
                        .is_some_and(|task| task.status == cas_types::TaskStatus::Closed);
                    let result = this.task_close(req).await;
                    if result.is_ok() {
                        if !was_closed && let Some(actor) = manual
                            && this.inner.open_task_store().ok().and_then(|s| s.get(&event_task_id).ok())
                                .is_some_and(|task| task.status == cas_types::TaskStatus::Closed) {
                            crate::quality_ledger::intervention(&this.inner.cas_root, cas_store::InterventionKind::ManualClose,
                                format!("manual_close|{event_task_id}|{}", chrono::Utc::now().timestamp_millis()),
                                Some(&event_task_id), Some(&actor.id), None);
                        }
                        mutation_receipt::task_committed(&event_task_id);
                        this.db_branch_after_task_end(&event_task_id).await;
                    }
                    result
                }
                "cancel" => {
                    let result = this.task_cancel(req).await;
                    if result.is_ok() {
                        this.db_branch_after_task_end(&event_task_id).await;
                    }
                    result
                }
                "reopen" => this.task_reopen(req).await,
                "request_changes" => this.task_request_changes(req).await,
                "delete" => this.task_delete(req).await,
                "list" => this.task_list(req).await,
                "ready" => this.task_ready(req).await,
                "blocked" => this.task_blocked(req).await,
                "notes" => this.task_notes(req).await,
                "dep_add" => this.task_dep_add(req).await,
                "dep_remove" => this.task_dep_remove(req).await,
                "dep_list" => this.task_dep_list(req).await,
                "claim" => this.task_claim(req).await,
                "release" => this.task_release(req).await,
                "reset" => this.task_reset(req).await,
                "transfer" => this.task_transfer(req).await,
                "rebind_branch" => this.task_rebind_branch(req).await,
                "recover_delivery" => this.task_recover_delivery(req).await,
                "available" => this.task_available(req).await,
                "mine" => this.task_mine(req).await,
                _ => Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!(
                        "Unknown task action: {}. Valid: {}",
                        action,
                        cas_mcp::actions::TASK_ACTIONS.join(", ")
                    ),
                )),
            };

            if let Err(error) = &result {
                let _ = crate::config::operator_policy::append_factory_session_event(
                    &this.inner.cas_root,
                    "error",
                    &[
                        ("tool", "task"),
                        ("action", &action),
                        ("task_id", &event_task_id),
                        ("message", error.message.as_ref()),
                    ],
                );
            }

            // Notify client of resource changes (Claude Code 2.1.0+)
            if is_mutating && result.is_ok() {
                this.inner.notify_resources_changed().await;
                // A task linked to Fixy writes its status and close note back
                // in the background; failures never reach this call.
                if !event_task_id.is_empty() && action != "close" {
                    crate::fixy::after_task_change(&this.inner.cas_root, &event_task_id);
                }
            }

            // Track MCP tool usage
            crate::telemetry::track_mcp_tool("task", &action, result.is_ok());

            result
        }))
        .await
    }

    // ========================================================================
    // cas_rule - All rule operations
    // ========================================================================

    #[tool(
        description = "Project rules; drafts become proven through helpful."
    )]
    pub async fn rule(
        &self,
        Parameters(req): Parameters<RuleRequest>,
    ) -> Result<CallToolResult, McpError> {
        let this = self.clone();
        panic_catch::dispatch_with_catch("rule", async move {
            Application::record_supervisor_mcp_call();
            let action = req.action.clone();
            let is_mutating = matches!(
                req.action.as_str(),
                "create" | "update" | "delete" | "restore" | "helpful" | "promote" | "harmful" | "sync" | "observe" | "reconcile"
            );

            let result = match req.action.as_str() {
                "create" => this.rule_create(req).await,
                "show" => this.rule_show(req).await,
                "update" => this.rule_update(req).await,
                "delete" => this.rule_delete(req).await,
                "history" => this.rule_history(req).await,
                "restore" => this.rule_restore(req).await,
                "list" => this.rule_list(req).await,
                "list_all" => this.rule_list_all(req).await,
                "helpful" => this.rule_helpful(req).await,
                "promote" => this.rule_promote(req).await,
                "harmful" => this.rule_harmful(req).await,
                "sync" => this.rule_sync(req).await,
                "check_similar" => this.rule_check_similar(req).await,
                "observe" => this.rule_observe(req).await,
                "candidates" => this.inner.cas_rule_candidates().await,
                "drift" => this.inner.cas_rule_drift(req.peer_snapshot).await,
                "reconcile" => this.inner.cas_rule_reconcile(req).await,
                _ => Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!(
                        "Unknown rule action: {}. Valid: create, show, update, delete, list, list_all, history, restore, helpful, promote, harmful, sync, check_similar, observe, candidates, drift, reconcile",
                        req.action
                    ),
                )),
            };

            // Notify client of resource changes (Claude Code 2.1.0+)
            if is_mutating && result.is_ok() {
                this.inner.notify_resources_changed().await;
            }

            // Track MCP tool usage
            crate::telemetry::track_mcp_tool("rule", &action, result.is_ok());

            result
        })
        .await
    }

    // ========================================================================
    // cas_skill - All skill operations
    // ========================================================================

    #[tool(
        description = "Skills. list shows enabled skills only, list_all shows every skill; sync writes enabled skills to .claude/skills/."
    )]
    pub async fn skill(
        &self,
        Parameters(req): Parameters<SkillRequest>,
    ) -> Result<CallToolResult, McpError> {
        let this = self.clone();
        panic_catch::dispatch_with_catch("skill", async move {
            Application::record_supervisor_mcp_call();
            let action = req.action.clone();
            let is_mutating = matches!(
                req.action.as_str(),
                "create" | "update" | "delete" | "restore" | "enable" | "disable" | "sync" | "use"
            );

            let result = match req.action.as_str() {
                "create" => this.skill_create(req).await,
                "show" => this.skill_show(req).await,
                "update" => this.skill_update(req).await,
                "delete" => this.skill_delete(req).await,
                "history" => this.skill_history(req).await,
                "restore" => this.skill_restore(req).await,
                "list" => this.skill_list(req).await,
                "list_all" => this.skill_list_all(req).await,
                "enable" => this.skill_enable(req).await,
                "disable" => this.skill_disable(req).await,
                "sync" => this.skill_sync(req).await,
                "use" => this.skill_use(req).await,
                _ => Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!(
                        "Unknown skill action: {}. Valid: create, show, update, delete, list, list_all, history, restore, enable, disable, sync, use",
                        req.action
                    ),
                )),
            };

            // Notify client of resource changes (Claude Code 2.1.0+)
            if is_mutating && result.is_ok() {
                this.inner.notify_resources_changed().await;
            }

            // Track MCP tool usage
            crate::telemetry::track_mcp_tool("skill", &action, result.is_ok());

            result
        })
        .await
    }

    // ========================================================================
    // cas_coordination - Agent identity, messaging and reminders
    // ========================================================================

    #[tool(
        description = "Agent identity, messages, reminders. Fleet and Slack use factory."
    )]
    pub async fn coordination(
        &self,
        Parameters(req): Parameters<CoordinationRequest>,
    ) -> Result<CallToolResult, McpError> {
        let action = canonical_coordination_action(&req.action).to_string();
        // Only agent actions dispatch here; retired factory routes fail before mutation.
        let result = match action.as_str() {
            // cas-269ab: one action registry (`cas_mcp::actions`) drives the
            // published enum, this routing and the invalid-action message.
            // Aliases are canonicalized above.
            agent if cas_mcp::actions::COORDINATION_ACTIONS.contains(&agent) => {
                self.coordination_dispatch(req).await
            }
            moved if cas_mcp::actions::FACTORY_ACTIONS.contains(&moved) => {
                Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!(
                        "Factory action `{moved}` is available only through the factory tool: `{}factory action={moved}`",
                        self.inner.guidance_prefix()
                    ),
                ))
            }
            _ => Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                format!(
                    "Unknown coordination action: '{action}'. Valid: {}. Supervisor fleet control is on the factory tool: {}",
                    cas_mcp::actions::COORDINATION_ACTIONS.join(", "),
                    cas_mcp::actions::FACTORY_ACTIONS.join(", ")
                ),
            )),
        };
        result
    }

    #[tool(
        description = "Factory: workers, queues, epics, worktrees, servers. Workers: own servers; Neon/Slack claims: supervisor. Identity/messages: coordination."
    )]
    pub async fn factory(
        &self,
        Parameters(req): Parameters<CoordinationRequest>,
    ) -> Result<CallToolResult, McpError> {
        let mut req = req;
        normalize_factory_aliases(&req.action, &mut req.target, &mut req.worker_names);
        let action = req.action.clone();
        let result = match action.as_str() {
            // cas-269ab: routed from the same registry as the published enum.
            fleet if cas_mcp::actions::FACTORY_ACTIONS.contains(&fleet) => {
                self.coordination_dispatch(req).await
            }
            _ => Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                format!(
                    "Unknown factory action: '{action}'. Valid: {}. Identity, messaging and reminders are on the coordination tool: {}",
                    cas_mcp::actions::FACTORY_ACTIONS.join(", "),
                    cas_mcp::actions::COORDINATION_ACTIONS.join(", ")
                ),
            )),
        };
        result
    }

    // ========================================================================
    // cas_search - Search, context, and entity operations
    // ========================================================================

    #[tool(
        description = "Cassy context, code, history and retrieval. Use rg for exact text."
    )]
    pub async fn search(
        &self,
        Parameters(req): Parameters<SearchContextRequest>,
    ) -> Result<CallToolResult, McpError> {
        let this = self.clone();
        panic_catch::dispatch_with_catch("search", async move {
            Application::record_supervisor_mcp_call();
            let action = req.action.clone();
            let result = match req.action.as_str() {
                "search" => this.search_impl(req).await,
                "retrieval_feedback" => this.retrieval_feedback_impl(req).await,
                "retrieval_metrics" => this.retrieval_metrics_impl(req).await,
                "skill_impact" | "impact_report" => this.skill_impact_impl(req).await,
                "context" => this.context_impl(req).await,
                "context_for_subagent" => this.context_for_subagent_impl(req).await,
                "observe" => this.observe_impl(req).await,
                "entity_list" => this.entity_list_impl(req).await,
                "entity_show" => this.entity_show_impl(req).await,
                "entity_extract" => this.entity_extract_impl(req).await,
                "code_search" => this.code_search_impl(req).await,
                "code_show" => this.code_show_impl(req).await,
                "grep" => this.grep_impl(req).await,
                "blame" => this.blame_impl(req).await,
                "history" => this.history_search_impl(req).await,
                _ => Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!(
                        "Unknown search action: {}. Valid: search, retrieval_feedback, retrieval_metrics, skill_impact, context, context_for_subagent, observe, entity_list, entity_show, entity_extract, code_search, code_show, grep, blame, history",
                        req.action
                    ),
                )),
            };

            // Track MCP tool usage
            crate::telemetry::track_mcp_tool("search", &action, result.is_ok());

            result
        })
        .await
    }

    // ========================================================================
    // cas_system - System and maintenance operations
    // ========================================================================

    #[tool(
        description = "Cassy version, diagnostics, stats, index maintenance, configuration reference, bug reports and upstream MCP proxy servers."
    )]
    pub async fn system(
        &self,
        Parameters(req): Parameters<SystemRequest>,
    ) -> Result<CallToolResult, McpError> {
        let this = self.clone();
        panic_catch::dispatch_with_catch("system", async move {
            Application::record_supervisor_mcp_call();
            // cas-3b51 regression seam: double-underscore action cannot
            // collide with real input; `#[cfg(test)]` strips in release.
            #[cfg(test)]
            if req.action == "__panic_for_test__" {
                panic!("forced test panic from system handler (cas-3b51 regression)");
            }

            let action = req.action.clone();
            let result = match req.action.as_str() {
                "estimate" => this.system_estimate(req).await,
                "version" => this.system_version().await,
                "preflight" => this.system_preflight().await,
                "doctor" => this.system_doctor(req).await,
                "stats" => this.system_stats(req).await,
                "info" => this.system_info(req).await,
                "reindex" => this.system_reindex(req).await,
                "maintenance_run" => this.system_maintenance_run(req).await,
                "maintenance_status" => this.system_maintenance_status(req).await,
                "config_docs" => this.system_config_docs().await,
                "config_search" => this.system_config_search(req).await,
                "report_cas_bug" => this.system_report_cas_bug(req).await,
                #[cfg(feature = "mcp-proxy")]
                "proxy_add" => this.system_proxy_add(req).await,
                #[cfg(feature = "mcp-proxy")]
                "proxy_remove" => this.system_proxy_remove(req).await,
                #[cfg(feature = "mcp-proxy")]
                "proxy_list" => this.system_proxy_list(req).await,
                #[cfg(feature = "mcp-proxy")]
                "proxy_health" => this.system_proxy_health(req).await,
                _ => Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!(
                        "Unknown system action: {}. Valid: estimate, version, preflight, doctor, stats, info, reindex, maintenance_run, maintenance_status, config_docs, config_search, report_cas_bug{}",
                        req.action,
                        if cfg!(feature = "mcp-proxy") { ", proxy_add, proxy_remove, proxy_list, proxy_health" } else { "" }
                    ),
                )),
            };

            // Track MCP tool usage
            crate::telemetry::track_mcp_tool("system", &action, result.is_ok());

            result
        })
        .await
    }

    // ========================================================================
    // cas_verification - Verification operations (task quality gates)
    // ========================================================================

    #[tool(
        description = "Task quality gates: verification verdicts, batch receipts and QA records."
    )]
    pub async fn verification(
        &self,
        Parameters(req): Parameters<VerificationRequest>,
    ) -> Result<CallToolResult, McpError> {
        let this = self.clone();
        panic_catch::dispatch_with_catch("verification", async move {
            Application::record_supervisor_mcp_call();
            let action = req.action.clone();
            let result = match req.action.as_str() {
                "shadow" => this.inner.shadow_review(req.review.as_deref()).await,
                "add" => this.verification_add(req).await,
                "show" => this.verification_show(req).await,
                "list" => this.verification_list(req).await,
                "latest" => this.verification_latest(req).await,
                "batch_receipt" => this.verification_batch_receipt(req).await,
                "qa_record" => this.verification_qa_record(req).await,
                "qa_waive" => this.verification_qa_waive(req).await,
                "qa_status" => this.verification_qa_status(req).await,
                "qa_reconcile" => this.verification_qa_reconcile(req).await,
                #[cfg(feature = "mcp-proxy")]
                "external_verify" => this.verification_external(req).await,
                _ => Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!(
                        "Unknown verification action: {}. Valid: shadow, add, show, list, latest, batch_receipt, qa_record, qa_waive, qa_status, qa_reconcile{}",
                        req.action,
                        if cfg!(feature = "mcp-proxy") {
                            ", external_verify"
                        } else {
                            ""
                        }
                    ),
                )),
            };

            // Track MCP tool usage
            crate::telemetry::track_mcp_tool("verification", &action, result.is_ok());

            result
        })
        .await
    }

    // ========================================================================
    // cas_artifact - Publish durable task artifacts (cassy#910)
    // ========================================================================

    #[tool(
        description = "Artifacts: publish a local path; runtime hashes, measures, records and uploads when Cloud is live, returning artifact_id even offline. Never compute digests or handle upload URLs. post: SHA-256-checked Slack share via Violet. publish notes/note_type: portable proof receipt. fetch task_id/id: download and verify on any machine."
    )]
    pub async fn artifact(
        &self,
        Parameters(req): Parameters<ArtifactRequest>,
    ) -> Result<CallToolResult, McpError> {
        let this = self.clone();
        panic_catch::dispatch_with_catch("artifact", async move {
            Application::record_supervisor_mcp_call();
            let action = req.action.clone();
            let is_mutating = matches!(action.as_str(), "publish" | "post" | "fetch" | "revoke");

            let result = match action.as_str() {
                "publish" => this.inner.artifact_publish(Parameters(req)).await,
                "show" => this.inner.artifact_show(Parameters(req)).await,
                "list" => this.inner.artifact_list(Parameters(req)).await,
                "fetch" => this.inner.artifact_fetch(Parameters(req)).await,
                "revoke" => this.inner.artifact_revoke(Parameters(req)).await,
                #[cfg(feature = "mcp-proxy")]
                "post" => this.artifact_post(req).await,
                #[cfg(not(feature = "mcp-proxy"))]
                "post" => Err(Self::error(
                    ErrorCode::INVALID_REQUEST,
                    "artifact post reaches Violet through the MCP proxy; rebuild with --features mcp-proxy",
                )),
                _ => Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!("Unknown artifact action: {action}. Valid: publish, show, list, fetch, post, revoke"),
                )),
            };

            if is_mutating && result.is_ok() {
                this.inner.notify_resources_changed().await;
            }

            crate::telemetry::track_mcp_tool("artifact", &action, result.is_ok());

            result
        })
        .await
    }

    #[tool(
        description = "Create and link Fixy items in the mapped project. Edit with a version check. Uses the saved Fixy key."
    )]
    pub async fn fixy(
        &self,
        Parameters(req): Parameters<FixyRequest>,
    ) -> Result<CallToolResult, McpError> {
        let this = self.clone();
        panic_catch::dispatch_with_catch("fixy", async move {
            Application::record_supervisor_mcp_call();
            let action = req.action.clone();
            let links_task = action == "create" && req.task_id.is_some();
            let result = match action.as_str() {
                "create" => this.fixy_dispatch(fixy_ops::Operation::Create, req).await,
                "edit" => this.fixy_dispatch(fixy_ops::Operation::Edit, req).await,
                _ => Err(Self::error(ErrorCode::INVALID_PARAMS, "Unknown Fixy action")),
            };
            let succeeded = result.as_ref().is_ok_and(|result| result.is_error != Some(true));
            if links_task && succeeded {
                this.inner.notify_resources_changed().await;
            }
            crate::telemetry::track_mcp_tool("fixy", &action, succeeded);
            result
        })
        .await
    }

    // ========================================================================
    // cas_knowledge - Distilled project wiki (pages, not opinions)
    // ========================================================================

    #[tool(
        description = "Distilled project knowledge: the repo wiki built by `cas knowledge build`. This is repo knowledge, distinct from the memory tool's personal entries and opinions."
    )]
    pub async fn knowledge(
        &self,
        Parameters(req): Parameters<KnowledgeRequest>,
    ) -> Result<CallToolResult, McpError> {
        let this = self.clone();
        panic_catch::dispatch_with_catch("knowledge", async move {
            Application::record_supervisor_mcp_call();
            let action = req.action.clone();
            let is_mutating = action == "write";

            let result = match action.as_str() {
                "search" => this.inner.knowledge_search(Parameters(req)).await,
                "read" => this.inner.knowledge_read(Parameters(req)).await,
                "write" => this.inner.knowledge_write(Parameters(req)).await,
                "list" => this.inner.knowledge_list(Parameters(req)).await,
                "status" => this.inner.knowledge_status(Parameters(req)).await,
                _ => Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!(
                        "Unknown knowledge action: {action}. Valid: search, read, write, list, status"
                    ),
                )),
            };

            if is_mutating && result.is_ok() {
                this.inner.notify_resources_changed().await;
            }

            crate::telemetry::track_mcp_tool("knowledge", &action, result.is_ok());

            result
        })
        .await
    }

    // ========================================================================
    // theme - Commander themes the agent sees before it applies them
    // ========================================================================

    #[tool(
        description = "Commander themes and the Cloud team library. Read cas-commander-themes before changing a theme."
    )]
    pub async fn theme(
        &self,
        Parameters(req): Parameters<ThemeRequest>,
    ) -> Result<CallToolResult, McpError> {
        let this = self.clone();
        panic_catch::dispatch_with_catch("theme", async move {
            Application::record_supervisor_mcp_call();
            let action = req.action.clone();

            let result = match action.as_str() {
                "read" => this.theme_read().await,
                "preview" => this.theme_preview(req).await,
                "set" => this.theme_set(req).await,
                "revert" => this.theme_revert(req).await,
                "save" => this.theme_save(req).await,
                "list" => this.theme_list().await,
                "rename" | "delete" => this.theme_edit_library(req).await,
                "apply_from_library" => this.theme_apply_from_library(req).await,
                "celebrate" => this.theme_celebrate(req).await,
                "save_show" | "list_shows" | "rename_show" | "delete_show" | "play_show" => {
                    this.theme_saved_shows(req).await
                }
                _ => Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!("Unknown theme action: {action}. Valid: {}", cas_mcp::actions::THEME_ACTIONS.join(", ")),
                )),
            };

            crate::telemetry::track_mcp_tool("theme", &action, result.is_ok());

            result
        })
        .await
    }

    // ========================================================================
    // cas_team - Team operations for multi-user collaboration
    // ========================================================================

    #[tool(
        description = "Team membership and sync: teams you belong to, team details, members and roles."
    )]
    pub async fn team(
        &self,
        Parameters(req): Parameters<TeamRequest>,
    ) -> Result<CallToolResult, McpError> {
        let this = self.clone();
        panic_catch::dispatch_with_catch("team", async move {
            Application::record_supervisor_mcp_call();
            let action = req.action.clone();
            let result = match req.action.as_str() {
                "list" => this.team_list(req).await,
                "show" => this.team_show(req).await,
                "members" => this.team_members(req).await,
                "sync" => this.team_sync(req).await,
                _ => Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!(
                        "Unknown team action: {}. Valid: list, show, members, sync",
                        req.action
                    ),
                )),
            };

            // Track MCP tool usage
            crate::telemetry::track_mcp_tool("team", &action, result.is_ok());

            result
        })
        .await
    }

    // ========================================================================
    // cas_pattern - Personal patterns (cross-project conventions)
    // ========================================================================

    #[tool(
        description = "Personal patterns: cross-project conventions, plus team suggestions (team_* actions require team_id)."
    )]
    pub async fn pattern(
        &self,
        Parameters(req): Parameters<PatternRequest>,
    ) -> Result<CallToolResult, McpError> {
        let this = self.clone();
        panic_catch::dispatch_with_catch("pattern", async move {
            Application::record_supervisor_mcp_call();
            let action = req.action.clone();
            let result = match req.action.as_str() {
                "create" => this.pattern_create(req).await,
                "list" => this.pattern_list(req).await,
                "show" => this.pattern_show(req).await,
                "update" => this.pattern_update(req).await,
                "archive" => this.pattern_archive(req).await,
                "adopt" => this.pattern_adopt(req).await,
                "helpful" => this.pattern_helpful(req).await,
                "harmful" => this.pattern_harmful(req).await,
                "team_suggestions" => this.team_suggestions(req).await,
                "team_new_suggestions" => this.team_new_suggestions(req).await,
                "team_create_suggestion" => this.team_create_suggestion(req).await,
                "team_share" => this.team_share(req).await,
                "team_adopt" => this.team_adopt_suggestion(req).await,
                "team_dismiss" => this.team_dismiss_suggestion(req).await,
                "team_recommend" => this.team_recommend_suggestion(req).await,
                "team_archive_suggestion" => this.team_archive_suggestion(req).await,
                "team_suggestion_analytics" => this.team_suggestion_analytics(req).await,
                _ => Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!(
                        "Unknown pattern action: {}. Valid: create, list, show, update, archive, adopt, helpful, harmful, team_suggestions, team_new_suggestions, team_create_suggestion, team_share, team_adopt, team_dismiss, team_recommend, team_archive_suggestion, team_suggestion_analytics",
                        req.action
                    ),
                )),
            };

            // Track MCP tool usage
            crate::telemetry::track_mcp_tool("pattern", &action, result.is_ok());

            result
        })
        .await
    }

    // ========================================================================
    // cas_spec - All spec operations
    // ========================================================================

    #[tool(
        description = "Specs: create, review (approve, reject, supersede), link to tasks and sync."
    )]
    pub async fn spec(
        &self,
        Parameters(req): Parameters<SpecRequest>,
    ) -> Result<CallToolResult, McpError> {
        let this = self.clone();
        panic_catch::dispatch_with_catch("spec", async move {
            Application::record_supervisor_mcp_call();
            let action = req.action.clone();
            let is_mutating = matches!(
                req.action.as_str(),
                "create"
                    | "update"
                    | "delete"
                    | "approve"
                    | "reject"
                    | "supersede"
                    | "link"
                    | "unlink"
                    | "sync"
            );

            let result = match req.action.as_str() {
                "create" => this.spec_create(req).await,
                "show" => this.spec_show(req).await,
                "update" => this.spec_update(req).await,
                "delete" => this.spec_delete(req).await,
                "list" => this.spec_list(req).await,
                "approve" => this.spec_approve(req).await,
                "reject" => this.spec_reject(req).await,
                "supersede" => this.spec_supersede(req).await,
                "link" => this.spec_link(req).await,
                "unlink" => this.spec_unlink(req).await,
                "sync" => this.spec_sync(req).await,
                "get_for_task" => this.spec_get_for_task(req).await,
                _ => Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!(
                        "Unknown spec action: {}. Valid: create, show, update, delete, list, approve, reject, supersede, link, unlink, sync, get_for_task",
                        req.action
                    ),
                )),
            };

            // Notify client of resource changes (Claude Code 2.1.0+)
            if is_mutating && result.is_ok() {
                this.inner.notify_resources_changed().await;
            }

            // Track MCP tool usage
            crate::telemetry::track_mcp_tool("spec", &action, result.is_ok());

            result
        })
        .await
    }

    // ========================================================================
    // mcp_search - Search across all connected MCP servers
    // ========================================================================

    #[tool(
        description = "Search across all tools from connected MCP servers. Pass a keyword query to filter by tool name and description (case-insensitive); use 'server:name' to filter by server. Builds without mcp-proxy return a rebuild instruction."
    )]
    pub async fn mcp_search(
        &self,
        #[allow(unused_variables)] Parameters(req): Parameters<ExecuteRequest>,
    ) -> Result<CallToolResult, McpError> {
        Application::record_supervisor_mcp_call();
        #[cfg(feature = "mcp-proxy")]
        {
            let proxy = self.proxy.as_ref().ok_or_else(|| {
                Self::error(
                    ErrorCode::INVALID_REQUEST,
                    "MCP proxy not configured. Add upstream servers to .cas/proxy.toml",
                )
            })?;

            match proxy.search(&req.code, req.max_length).await {
                Ok(value) => {
                    let text = serde_json::to_string_pretty(&value).unwrap_or_default();
                    crate::telemetry::track_mcp_tool("mcp_proxy", "search", true);
                    Ok(Self::success(text))
                }
                Err(e) => {
                    crate::telemetry::track_mcp_tool("mcp_proxy", "search", false);
                    Err(Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        format!("MCP search failed: {e}"),
                    ))
                }
            }
        }

        #[cfg(not(feature = "mcp-proxy"))]
        Err(Self::error(
            ErrorCode::INVALID_REQUEST,
            "MCP proxy requires mcp-proxy feature. Build with: cargo build --features mcp-proxy",
        ))
    }

    // ========================================================================
    // mcp_execute - Execute tool calls across connected MCP servers
    // ========================================================================

    #[tool(
        description = "Execute calls across connected MCP servers after registered-caller policy enforcement. Use JSON dispatch: {\"server\":\"name\",\"tool\":\"tool_name\",\"args\":{...}} or dot-call syntax. Builds without mcp-proxy return a rebuild instruction."
    )]
    pub async fn mcp_execute(
        &self,
        Parameters(req): Parameters<ExecuteRequest>,
    ) -> Result<CallToolResult, McpError> {
        Application::record_supervisor_mcp_call();
        #[cfg(feature = "mcp-proxy")]
        {
            let proxy = self.proxy.as_ref().ok_or_else(|| {
                Self::error(
                    ErrorCode::INVALID_REQUEST,
                    "MCP proxy not configured. Add upstream servers to .cas/proxy.toml",
                )
            })?;
            let caller = self.proxy_caller()?;

            // cas-53ce (GH #1168): proxy_health reads the published project
            // snapshot. Republish it when this call dropped or reconnected an
            // upstream, so health shows the execute path's live state.
            let health_epoch = proxy.health_epoch();
            let outcome = proxy.execute(&caller, &req.code, req.max_length).await;
            if proxy.health_epoch() != health_epoch {
                crate::write_proxy_health_cache(&self.inner.cas_root, proxy).await;
            }
            match outcome {
                Ok(result) => {
                    crate::telemetry::track_mcp_tool("mcp_proxy", "execute", true);
                    let mut content = vec![ContentBlock::text(result.text)];
                    for img in result.images {
                        content.push(ContentBlock::image(img.data, img.mime_type));
                    }
                    if result.is_error {
                        Ok(CallToolResult::error(content))
                    } else {
                        Ok(CallToolResult::success(content))
                    }
                }
                Err(e) => {
                    crate::telemetry::track_mcp_tool("mcp_proxy", "execute", false);
                    Err(McpError {
                        code: ErrorCode::INTERNAL_ERROR,
                        message: Cow::Owned(format!(
                            "MCP execute failed: {}",
                            cmcp_core::describe_upstream_call_error(&e)
                        )),
                        data: cmcp_core::upstream_mcp_error_data(&e),
                    })
                }
            }
        }

        #[cfg(not(feature = "mcp-proxy"))]
        Err(Self::error(
            ErrorCode::INVALID_REQUEST,
            "MCP proxy requires mcp-proxy feature. Build with: cargo build --features mcp-proxy",
        ))
    }
}

fn canonical_task_action(action: &str) -> &str {
    cas_mcp::actions::canonical_action(cas_mcp::actions::TASK_ACTION_ALIASES, action)
}

fn canonical_coordination_action(action: &str) -> &str {
    cas_mcp::actions::canonical_action(cas_mcp::actions::COORDINATION_ACTION_ALIASES, action)
}

fn normalize_factory_aliases(
    action: &str,
    target: &mut Option<String>,
    worker_names: &mut Option<String>,
) {
    match action {
        "shutdown_workers" if worker_names.is_none() => {
            *worker_names = target.take();
        }
        "hold_worker" | "release_worker" if target.is_none() => {
            *target = worker_names.take();
        }
        _ => {}
    }
}

/// Return explicitly supplied fields outside an action's allow-list.
///
/// Serialization keeps this fail-closed when a new union field is added: a
/// destructive action must opt into that field deliberately before accepting
/// it. `None` fields serialize as null and therefore do not count as supplied.
fn coordination_params_not_in(req: &CoordinationRequest, allowed: &[&str]) -> Vec<String> {
    let Ok(serde_json::Value::Object(fields)) = serde_json::to_value(req) else {
        return vec!["<request serialization failed>".to_string()];
    };
    let mut unsupported: Vec<String> = fields
        .into_iter()
        .filter(|(name, value)| !value.is_null() && !allowed.contains(&name.as_str()))
        .map(|(name, _)| name)
        .collect();
    unsupported.sort();
    unsupported
}

// ============================================================================
// Backwards-compatible wrapper methods for tests
// These are not exposed as MCP tools; use the matching public tool instead.
// ============================================================================

impl CasService {
    /// Shared dispatch behind the `coordination` and `factory` tools. Each
    /// tool decides which actions it accepts before calling this.
    // gate-audit[input]: Validates and dispatches the requested action; factory policy results remain tagged by their handlers.
    async fn coordination_dispatch(
        &self,
        req: CoordinationRequest,
    ) -> Result<CallToolResult, McpError> {
        let this = self.clone();
        // cas-1567: this match's debug-build future is the sum of its ~50 arm
        // futures (~100 KB). Moved by value through dispatch_with_guidance,
        // dispatch_with_catch and tokio::spawn, each frame kept its own copy
        // on the caller's 2 MiB test/request thread. Box it once here so the
        // wrappers move a pointer.
        panic_catch::dispatch_with_guidance("coordination", this.inner.clone(), Box::pin(async move {
            Application::record_supervisor_mcp_call();
            let mut req = req;
            let action = canonical_coordination_action(&req.action).to_string();
            req.action.clone_from(&action);
            if action == "spawn_workers"
                && req.prompt.as_deref().is_some_and(|prompt| !prompt.trim().is_empty())
            {
                return Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    "spawn_workers does not deliver `prompt` to the worker; no spawn was queued. `prompt` belongs to factory action=loop_start. Pass the brief as spawn_brief together with task_id; the worker reads it in its spawn message before task start. A message sent after registration can arrive after the worker has started.",
                ));
            }
            let event_target = req.target.clone().unwrap_or_default();
            let event_task_id = req.task_id.clone().unwrap_or_default();
            let capacity_assistance = matches!(action.as_str(), "message" | "interrupt")
                && req.blocker == Some(true);

            // Destructive operations fail closed on fields that belong to
            // another action in this unified request. Serde catches unknown
            // JSON keys; this catches known union fields that the selected
            // action would otherwise silently discard (the GH #197 incident
            // was exactly `shutdown_workers id=...` falling through to ALL).
            let allowed: Option<&[&str]> = match action.as_str() {
                "recycle_worker" => Some(&["action", "target"]),
                "restart_supervisor" => Some(&["action"]),
                "shutdown_workers" => {
                    Some(&["action", "id", "count", "worker_names", "force", "reason"])
                }
                "sync_all_workers" => {
                    Some(&["action", "id", "branch", "worker_names", "force"])
                }
                // Presentation flags are consumed by the cleanup projector;
                // they never alter the existing mutation consent gates.
                "gc_cleanup" => Some(&["action", "older_than_secs", "force", "dry_run", "artifacts", "reclaim_unknown_target", "full", "json"]),
                "server_stop" => Some(&["action", "id"]),
                "worktree_cleanup" => {
                    Some(&["action", "id", "all", "orphans", "dry_run", "force"])
                }
                "worktree_merge" => {
                    // `task_id` binds a delivery merge to its immutable task
                    // receipt.
                    Some(&[
                        "action",
                        "id",
                        "task_id",
                        "force",
                        "allow_trunk",
                        "cleanup",
                        "supervisor_override",
                        "reason",
                    ])
                }
                "claim" => Some(&["action", "external_ref", "request_id"]),
                "claim_status" => Some(&["action", "request_id"]),
                "release_claim" => Some(&["action", "resource_id", "expected_generation", "request_id"]),
                "transfer_claim" => Some(&["action", "resource_id", "expected_generation", "to_slot_id", "offer_ttl_secs", "request_id"]),
                "accept_claim" => Some(&["action", "handoff_id", "expected_generation", "request_id"]),
                _ => None,
            };
            if let Some(allowed) = allowed {
                let unsupported = coordination_params_not_in(&req, allowed);
                if !unsupported.is_empty() {
                    return Err(Self::error(
                        ErrorCode::INVALID_PARAMS,
                        format!(
                            "Unsupported parameter(s) for destructive action `{action}`: {}. Nothing was queued or changed.",
                            unsupported.join(", ")
                        ),
                    ));
                }
            }

            // cas-6a57: a debug-build poll frame reserves space for every arm it
            // could await. Unboxed, these arms made this frame 452 KB of the
            // stack every merge nests its close under.
            let result = match action.as_str() {
                // ---- Agent domain ----
                "register" | "unregister" | "whoami" | "heartbeat" | "session_start"
                | "session_end" | "loop_start" | "loop_cancel" | "loop_status"
                | "lease_history" | "queue_notify" | "queue_poll" | "queue_peek"
                | "queue_ack" | "inbox_poll" | "message" | "interrupt" | "message_ack"
                | "message_status" => {
                    // `interrupt` is sugar for `message` with urgent=true.
                    let agent_req = if action == "interrupt" {
                        let mut r = req.to_agent_request("message");
                        r.urgent = Some(true);
                        r
                    } else {
                        req.to_agent_request(&action)
                    };
                    // cas-15f2: `cross_session` is a reminder parameter.
                    // `AgentRequest` has no such field, so serde dropped it
                    // silently here and a supervisor who set it reasonably
                    // believed it had asked for cross-session delivery. Since
                    // cas-15f2 every message routes by the recipient's session
                    // unconditionally, so the flag is redundant rather than
                    // wrong — warn, do not reject, so existing callers keep
                    // working.
                    let cross_session_notice = matches!(
                        action.as_str(),
                        "message" | "interrupt"
                    ) && req.cross_session.unwrap_or(false);
                    match action.as_str() {
                        "register" => heap_future(|| this.agent_register(agent_req)).await,
                        "unregister" => heap_future(|| this.agent_unregister(agent_req)).await,
                        "whoami" => heap_future(|| this.agent_whoami(agent_req)).await,
                        "heartbeat" => heap_future(|| this.agent_heartbeat(agent_req)).await,
                        "session_start" => heap_future(|| this.agent_session_start(agent_req)).await,
                        "session_end" => heap_future(|| this.agent_session_end(agent_req)).await,
                        "loop_start" => heap_future(|| this.loop_start(agent_req)).await,
                        "loop_cancel" => heap_future(|| this.loop_cancel(agent_req)).await,
                        "loop_status" => heap_future(|| this.loop_status(agent_req)).await,
                        "lease_history" => heap_future(|| this.lease_history(agent_req)).await,
                        "queue_notify" => heap_future(|| this.queue_notify(agent_req)).await,
                        "queue_poll" => heap_future(|| this.queue_poll(agent_req)).await,
                        "queue_peek" => heap_future(|| this.queue_peek(agent_req)).await,
                        "queue_ack" => heap_future(|| this.queue_ack(agent_req)).await,
                        "inbox_poll" => heap_future(|| this.inbox_poll(agent_req)).await,
                        "message" | "interrupt" => {
                            let result = heap_future(|| this.message_send(agent_req)).await;
                            if cross_session_notice {
                                Self::append_notice(
                                    result,
                                    "Note: `cross_session` is ignored on action=message — it is a \
                                     reminder-scoped parameter. Messages are routed by the \
                                     recipient's registered factory session automatically, so no \
                                     flag is needed to reach an agent in another session.",
                                )
                            } else {
                                result
                            }
                        }
                        "message_ack" => heap_future(|| this.message_ack(agent_req)).await,
                        "message_status" => heap_future(|| this.message_status_query(agent_req)).await,
                        _ => unreachable!(),
                    }
                }
                // agent_list and agent_cleanup: prefixed to avoid collision with worktree
                "agent_list" => {
                    let agent_req = req.to_agent_request("list");
                    heap_future(|| this.agent_list(agent_req)).await
                }
                "agent_cleanup" => {
                    let agent_req = req.to_agent_request("cleanup");
                    heap_future(|| this.agent_cleanup(agent_req)).await
                }

                // cas-e477: read-only peer supervisor discovery.
                "peers" => heap_future(|| this.coordination_peers(req)).await,
                "peer_transcript" => heap_future(|| this.coordination_peer_transcript(req)).await,

                // cas-72d3: journaled external Slack-thread authority.
                "claim" | "claim_status" | "release_claim" | "transfer_claim" | "accept_claim"
                | "renew_claim" | "reply_intent" => heap_future(|| this.external_work(req)).await,

                // ---- Disposable database branches (cas-0033) ----
                "db_branch_create" => heap_future(|| this.db_branch_create(&req)).await,
                "db_branch_show" => heap_future(|| this.db_branch_show(&req)).await,
                "db_branch_delete" => heap_future(|| this.db_branch_delete(&req)).await,

                "recover_branch" => {
                    let task_id = req.task_id.as_deref().ok_or_else(|| Self::error(
                        ErrorCode::INVALID_PARAMS, "recover_branch requires task_id"))?;
                    let payload = req.payload.as_deref().ok_or_else(|| Self::error(
                        ErrorCode::INVALID_PARAMS, "recover_branch requires payload with branch, head and expected_remote"))?;
                    let recovery = this.clone();
                    let task_id = task_id.to_string();
                    let payload = payload.to_string();
                    tokio::task::spawn_blocking(move || crate::supervisor_branch_recovery::recover(&recovery.inner, &task_id, &payload))
                        .await.map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, format!("branch recovery worker failed: {error}")))?
                        .map(|receipt| Self::success(receipt.render()))
                        .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, format!("BRANCH RECOVERY REFUSED: {error:#}")))
                }

                // Supervisor attestation for a run performed outside a
                // refused worker lane; never executes Cargo during record.
                "record_test_receipt" => {
                    let task_id = req.task_id.as_deref().ok_or_else(|| Self::error(
                        ErrorCode::INVALID_PARAMS, "record_test_receipt requires task_id"))?;
                    let payload = req.payload.as_deref().ok_or_else(|| Self::error(
                        ErrorCode::INVALID_PARAMS, "record_test_receipt requires payload"))?;
                    // cas-c475 (GH #2323): Git and Cargo work that can outlast the response
                    // budget runs on the blocking pool, so the deadline answers on time and
                    // the write it committed is recorded on this request's receipt.
                    let recording = this.clone();
                    let (task_id, payload) = (task_id.to_string(), payload.to_string());
                    mutation_receipt::spawn_blocking(move || {
                        let receipt = crate::factory_worker_check::record_supervisor_test(&recording.inner, &task_id, &payload)?;
                        mutation_receipt::test_receipt_recorded(&task_id);
                        Ok::<_, anyhow::Error>(receipt)
                    })
                        .await.map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, format!("test receipt recording worker failed: {error}")))?
                        .map(Self::success)
                        .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error.to_string()))
                }

                // ---- Factory domain ----
                "spawn_workers" | "shutdown_workers" | "recycle_worker" | "hold_worker" | "release_worker"
                | "worker_status" | "worker_activity" | "worker_queue"
                | "clear_context" | "my_context" | "sync_all_workers" | "gc_report"
                | "gc_cleanup" | "epic_status" | "focus_epic" | "epic_split" | "remind" | "remind_list"
                | "remind_cancel" | "server_start" | "server_stop" | "server_list"
                | "candidate_request" | "restart_spawn_queue" | "restart_supervisor" | "standby" => {
                    let factory_req = req.to_factory_request();
                    match action.as_str() {
                        "spawn_workers" => heap_future(|| this.factory_spawn_workers(factory_req)).await,
                        "shutdown_workers" => heap_future(|| this.factory_shutdown_workers(factory_req)).await,
                        "recycle_worker" => heap_future(|| this.factory_recycle_worker(factory_req)).await,
                        "hold_worker" => heap_future(|| this.factory_set_worker_hold(factory_req, true)).await,
                        "release_worker" => heap_future(|| this.factory_set_worker_hold(factory_req, false)).await,
                        "worker_status" => heap_future(|| this.factory_worker_status(factory_req)).await,
                        "worker_queue" => heap_future(|| this.factory_worker_queue(factory_req)).await,
                        "clear_context" => heap_future(|| this.factory_clear_context(factory_req)).await,
                        "my_context" => heap_future(|| this.factory_my_context(factory_req)).await,
                        "worker_activity" => heap_future(|| this.factory_worker_activity(factory_req)).await,
                        "sync_all_workers" => heap_future(|| this.factory_sync_all_workers(factory_req)).await,
                        "gc_report" => heap_future(|| this.factory_gc_report(factory_req)).await,
                        "gc_cleanup" => heap_future(|| this.factory_gc_cleanup(factory_req)).await,
                        // cas-8f8f: per-child branch merge-state diagnostic.
                        // Same data source as the epic-close gate so report
                        // and gate cannot disagree.
                        "epic_status" => heap_future(|| this.factory_epic_status(factory_req)).await,
                        "focus_epic" => heap_future(|| this.factory_focus_epic(factory_req)).await,
                        // cas-4736: split an epic with a peer supervisor.
                        "epic_split" => heap_future(|| this.factory_epic_split(factory_req)).await,
                        "remind" => heap_future(|| this.factory_remind(factory_req)).await,
                        "remind_list" => heap_future(|| this.factory_remind_list(factory_req)).await,
                        "remind_cancel" => heap_future(|| this.factory_remind_cancel(factory_req)).await,
                        // cas-7c93 (GH #87): sanctioned lifecycle for servers
                        // that must outlive a task or be shared across workers.
                        "server_start" => heap_future(|| this.factory_server_start(factory_req)).await,
                        "server_stop" => heap_future(|| this.factory_server_stop(factory_req)).await,
                        "server_list" => heap_future(|| this.factory_server_list(factory_req)).await,
                        "candidate_request" => heap_future(|| this.factory_candidate_request(factory_req)).await,
                        // cas-94a0: park the session with its workers stopped, or status=resume.
                        "standby" => heap_future(|| this.factory_standby(factory_req)).await,
                        // cas-73b5 (GH #970): unwedge the spawn queue in place.
                        "restart_spawn_queue" => {
                            heap_future(|| this.factory_restart_spawn_queue(factory_req)).await
                        }
                        "restart_supervisor" => heap_future(|| this.factory_restart_supervisor(factory_req)).await,
                        _ => unreachable!(),
                    }
                }

                // ---- Worktree domain (prefixed with worktree_) ----
                "worktree_create" | "worktree_list" | "worktree_show" | "worktree_cleanup"
                | "worktree_merge" | "worktree_status" => {
                    let wt_action = action.strip_prefix("worktree_").unwrap();

                    // Gate: require System A (`worktrees.enabled`) for mutating or
                    // detail operations, but let `status`, `list`, and `merge`
                    // through always.
                    //
                    // `status` reports configuration — must work regardless.
                    // `list` must reflect reality: factory (System B) worktrees are
                    // created by `spawn_workers isolate=true` independently of the
                    // System A flag, and the handler distinguishes both systems in
                    // its output (cas-af86). Blocking `list` here was the bug:
                    // it returned a misleading "disabled" message even when workers
                    // were actively running in real git worktrees.
                    //
                    // `merge` is exempt for the same reason (cas-1d11): spawn's
                    // `isolate=true` never checks this flag (it gates on the
                    // separate `--worktrees` factory CLI flag instead, default
                    // on), so System-B worker worktrees exist and need merging
                    // regardless of `worktrees.enabled`. Blocking `merge` here
                    // left supervisors with no Cassy-tracked way to fold a spawned
                    // worker's branch back in — the reported fallback was manual
                    // `git worktree add` + merge + push, bypassing factory
                    // tracking/lease/cleanup entirely. `worktree_merge`'s own
                    // handler resolves System A first, then falls back to the
                    // System B `<cas_root>/worktrees/<assignee>` convention, and
                    // returns an accurate "not found" for neither — so removing
                    // this gate never masks a genuine absence, only the false
                    // "disabled" refusal for worktrees that demonstrably exist.
                    //
                    // `cleanup` is exempt for the same reason (cas-f102,
                    // GH #140). cas-1d11 kept it gated on the premise that
                    // cleanup is "pure WorktreeStore CRUD with no System-B
                    // analogue". That premise is false for RETIRED workers: a
                    // System-B worktree outlives its worker unless `cleanup=true`
                    // was passed at merge time, and merge is the only action that
                    // ever removes one — so a worker that finished without it
                    // leaves a worktree with no Cassy-tracked removal path at all,
                    // and the reported workaround was a manual `git worktree
                    // remove` that bypasses tracking exactly like the manual merge
                    // cas-1d11 fixed. `worktree_cleanup`'s own handler resolves
                    // System A first, then the System-B
                    // `<cas_root>/worktrees/<assignee>` convention, and returns an
                    // accurate "not found" for neither — so removing this gate
                    // never masks a genuine absence, only the false "disabled"
                    // refusal for worktrees that demonstrably exist on disk.
                    //
                    // create / show still genuinely require System A — they are
                    // pure WorktreeStore CRUD with no System-B analogue (nothing
                    // creates a System-B row to show, and `create` is the System-A
                    // constructor itself).
                    if wt_action != "status"
                        && wt_action != "list"
                        && wt_action != "merge"
                        && wt_action != "cleanup"
                    {
                        let config = crate::config::Config::load(&this.inner.cas_root)
                            .map_err(|e| {
                                Self::error(
                                    ErrorCode::INTERNAL_ERROR,
                                    format!("Failed to load config: {e}"),
                                )
                            })?;
                        if !config.worktrees_enabled() {
                            return Ok(Self::success(
                                crate::tools::core::workflow::SYSTEM_A_WORKTREES_DISABLED_MESSAGE,
                            ));
                        }
                    }

                    let wt_req = WorktreeRequest {
                        action: wt_action.to_string(),
                        id: req.id,
                        task_id: req.task_id,
                        all: req.all,
                        status: req.status,
                        orphans: req.orphans,
                        dry_run: req.dry_run,
                        force: req.force,
                        allow_trunk: req.allow_trunk,
                        cleanup: req.cleanup,
                        supervisor_override: req.supervisor_override,
                        reason: req.reason,
                    };
                    match wt_action {
                        "create" => heap_future(|| this.worktree_create(wt_req)).await,
                        "list" => heap_future(|| this.worktree_list(wt_req)).await,
                        "show" => heap_future(|| this.worktree_show(wt_req)).await,
                        "cleanup" => heap_future(|| this.worktree_cleanup(wt_req)).await,
                        "merge" => heap_future(|| this.worktree_merge(wt_req)).await,
                        "status" => heap_future(|| this.worktree_status(wt_req)).await,
                        _ => unreachable!(),
                    }
                }

                _ => Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!(
                        "Unknown coordination action: '{action}'. Valid: {}",
                        cas_mcp::actions::coordination_request_actions().join(", ")
                    ),
                )),
            };

            if capacity_assistance && result.as_ref().is_ok_and(|result| result.is_error != Some(true))
                && let Ok(worker_id) = this.inner.get_registered_agent_id_read_only()
            {
                if let Err(error) = crate::factory_capacity_wait::assistance_queued(
                    &this.inner.cas_root, &worker_id,
                    (!event_task_id.is_empty()).then_some(event_task_id.as_str()), &event_target, chrono::Utc::now())
                { tracing::warn!(%error, "capacity assistance queued but wait stamp failed"); }
            }

            // cas-0033: the supervisor's calls retry queued branch deletions
            // and delete branches whose task ended or whose worktree is gone
            // (for example right after worktree_cleanup). A no-op otherwise.
            if matches!(action.as_str(), "message" | "interrupt") {
                // A queued message must not wait for unrelated provider cleanup.
                // The durable cleanup state is retried on subsequent calls.
                if crate::harness_policy::is_supervisor_from_env()
                    && let Ok(guard) = this.message_sweep_lock.clone().try_lock_owned()
                {
                    let sweep = this.clone();
                    tokio::spawn(async move {
                        let _guard = guard;
                        sweep.db_branch_sweep().await;
                    });
                }
            } else if !action.starts_with("db_branch_") {
                heap_future(|| this.db_branch_sweep()).await;
            }

            if let Err(error) = &result {
                let _ = crate::config::operator_policy::append_factory_session_event(
                    &this.inner.cas_root,
                    "error",
                    &[
                        ("tool", "coordination"),
                        ("action", &action),
                        ("target", &event_target),
                        ("task_id", &event_task_id),
                        ("message", error.message.as_ref()),
                    ],
                );
            }

            // Track with domain-specific tool name for backwards-compatible telemetry
            let domain = if action.starts_with("worktree_") {
                "worktree"
            } else if matches!(
                action.as_str(),
                "spawn_workers"
                    | "shutdown_workers"
                    | "recycle_worker"
                    | "hold_worker"
                    | "release_worker"
                    | "worker_status"
                    | "worker_activity"
                    | "clear_context"
                    | "my_context"
                    | "sync_all_workers"
                    | "gc_report"
                    | "gc_cleanup"
                    | "epic_status"
                    | "focus_epic"
                    | "epic_split"
                    | "remind"
                    | "remind_list"
                    | "remind_cancel"
                    | "server_start"
                    | "server_stop"
                    | "server_list"
                    | "candidate_request"
                    | "restart_spawn_queue"
                    | "restart_supervisor"
                    | "standby"
                    | "record_test_receipt"
                    | "db_branch_create"
                    | "db_branch_show"
                    | "db_branch_delete"
                    | "claim"
                    | "claim_status"
                    | "release_claim"
                    | "transfer_claim"
                    | "accept_claim"
                    | "renew_claim"
                    | "reply_intent"
            ) {
                "factory"
            } else {
                "agent"
            };
            crate::telemetry::track_mcp_tool(domain, &action, result.is_ok());

            result
        }))
        .await
    }

    /// Wrapper for factory operations (used by tests). Takes the internal
    /// `FactoryRequest` directly; the MCP surface is the `factory` tool.
    #[allow(dead_code)]
    pub async fn factory_request(
        &self,
        Parameters(req): Parameters<FactoryRequest>,
    ) -> Result<CallToolResult, McpError> {
        let mut req = req;
        normalize_factory_aliases(&req.action, &mut req.target, &mut req.worker_names);
        let action = req.action.clone();
        let result = match action.as_str() {
            "spawn_workers" => self.factory_spawn_workers(req).await,
            "shutdown_workers" => self.factory_shutdown_workers(req).await,
            "recycle_worker" => self.factory_recycle_worker(req).await,
            "hold_worker" => self.factory_set_worker_hold(req, true).await,
            "release_worker" => self.factory_set_worker_hold(req, false).await,
            "worker_status" => self.factory_worker_status(req).await,
            "worker_queue" => self.factory_worker_queue(req).await,
            "clear_context" => self.factory_clear_context(req).await,
            "my_context" => self.factory_my_context(req).await,
            "worker_activity" => self.factory_worker_activity(req).await,
            "sync_all_workers" => self.factory_sync_all_workers(req).await,
            "gc_report" => self.factory_gc_report(req).await,
            "gc_cleanup" => self.factory_gc_cleanup(req).await,
            "epic_status" => self.factory_epic_status(req).await,
            "focus_epic" => self.factory_focus_epic(req).await,
            "epic_split" => self.factory_epic_split(req).await,
            "remind" => self.factory_remind(req).await,
            "remind_list" => self.factory_remind_list(req).await,
            "standby" => self.factory_standby(req).await,
            "restart_spawn_queue" => self.factory_restart_spawn_queue(req).await,
            "restart_supervisor" => self.factory_restart_supervisor(req).await,
            "remind_cancel" => self.factory_remind_cancel(req).await,
            "server_start" => self.factory_server_start(req).await,
            "server_stop" => self.factory_server_stop(req).await,
            "server_list" => self.factory_server_list(req).await,
            "candidate_request" => self.factory_candidate_request(req).await,
            _ => Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                format!("Unknown factory action: {action}"),
            )),
        };
        crate::telemetry::track_mcp_tool("factory", &action, result.is_ok());
        result
    }
}

// ============================================================================
// Implementation methods - delegate to inner CasService
// ============================================================================

pub mod agent_liveness;
pub mod agent_search_system;
#[cfg(feature = "mcp-proxy")]
mod artifact_post;
pub mod coordination_external_work;
mod candidate_ops;
mod core;
mod db_branch_ops;
mod epic_split_ops;
#[cfg(feature = "mcp-proxy")]
mod external_verification;
pub mod factory_ops;
pub mod factory_remind;
mod fixy_ops;
pub mod harness_observation;
pub mod mutation_receipt;
pub mod opencode_liveness;
pub mod orphan_recovery;
pub mod panic_catch;
#[cfg(test)]
mod panic_regression_test;

#[cfg(test)]
mod memory_lifecycle_tests;
mod memory_versions;
mod pattern_ops;
mod qa_pass_ops;
pub mod server_handler;
pub mod close_continuation;
pub mod merge_response;
pub use server_handler::potentially_mutating_call;
/// cas-7c93 (GH #87): server_start / server_stop / server_list.
pub mod server_ops;
mod spec_ops;
mod theme_ops;
mod tool_schema;
pub mod worker_liveness;
mod worktree_verification_team_ops;

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[cfg(feature = "mcp-proxy")]
    #[test]
    fn proxy_caller_uses_registered_agent_role_factory_session_and_task_leases() {
        let dir = TempDir::new().unwrap();
        let core = CasCore::with_daemon(dir.path().to_path_buf(), None, None);
        core.register_agent(
            "registered-session".to_string(),
            "proxy worker".to_string(),
            None,
        )
        .unwrap();
        let agent_store = core.open_agent_store().unwrap();
        let mut agent = agent_store.get("registered-session").unwrap();
        agent.role = crate::types::AgentRole::Worker;
        agent.factory_session = Some("factory-proxy-test".to_string());
        agent_store.update(&agent).unwrap();
        agent_store
            .try_claim("cas-8750", "registered-session", 600, None)
            .unwrap();

        let service = CasService::new(core, None);
        let caller = service.proxy_caller().unwrap();

        assert_eq!(caller.agent_id, "registered-session");
        assert_eq!(caller.session_id, "registered-session");
        assert_eq!(caller.role, crate::types::AgentRole::Worker);
        assert_eq!(
            caller.factory_session.as_deref(),
            Some("factory-proxy-test")
        );
        assert_eq!(caller.active_task_ids, ["cas-8750"]);
    }

    /// GH #988, end to end through `mcp_execute`, the production policy
    /// installer and a real stdio upstream. A `supervisor:neon.*` entry is
    /// callable by a supervisor (and a plain session) and refused for a
    /// worker. The upstream's schema error reaches the caller verbatim, and
    /// the banner names the callable tools.
    #[cfg(feature = "mcp-proxy")]
    #[tokio::test]
    async fn mcp_execute_scopes_supervisor_entries_and_returns_the_upstream_error_verbatim() {
        use cmcp_core::config::{Config as ProxyConfig, ServerConfig};
        let dir = TempDir::new().unwrap();
        let core = CasCore::with_daemon(dir.path().to_path_buf(), None, None);
        core.register_agent("proxy-caller".to_string(), "proxy caller".to_string(), None)
            .unwrap();
        let agent_store = core.open_agent_store().unwrap();
        let set_role = |role| {
            let mut agent = agent_store.get("proxy-caller").unwrap();
            agent.role = role;
            agent_store.update(&agent).unwrap();
        };
        let fixture =
            crate::test_paths::crate_root().join("tests/fixtures/mock_mcp_neon_server.py");
        let upstream = ServerConfig::Stdio {
            command: "python3".to_string(),
            args: vec![fixture.to_string_lossy().into_owned()],
            env: std::collections::HashMap::new(),
        };
        let config: ProxyConfig = toml::from_str("allowlist = [\"supervisor:neon.*\"]").unwrap();
        let engine = cmcp_core::ProxyEngine::from_configs(std::collections::HashMap::from([(
            "neon".to_string(),
            upstream,
        )]))
        .await
        .unwrap();
        crate::server::install_proxy_policy(&engine, &config).await;
        assert_eq!(
            engine.callable_tools_banner().await,
            "callable tools: [neon.list_projects (supervisors only), neon.run_sql (supervisors only)]; 0 denied by the allowlist"
        );
        let service = CasService::new(core, Some(std::sync::Arc::new(engine)));
        let execute = |tool: &str| {
            let req: ExecuteRequest = serde_json::from_value(serde_json::json!({
                "code": format!("{{\"server\":\"neon\",\"tool\":\"{tool}\",\"args\":{{}}}}")
            }))
            .unwrap();
            service.mcp_execute(Parameters(req))
        };

        set_role(crate::types::AgentRole::Supervisor);
        let listed = execute("list_projects")
            .await
            .expect("supervisor may call neon.*");
        assert!(
            serde_json::to_string(&listed)
                .unwrap()
                .contains("fixture-project"),
            "{listed:?}"
        );
        let schema = execute("run_sql")
            .await
            .expect_err("the upstream refused the SQL");
        assert!(
            schema
                .message
                .contains(r#"column "nme" of relation "users" does not exist"#)
                && schema.message.contains("42703"),
            "the upstream error must reach the caller verbatim: {}",
            schema.message
        );

        set_role(crate::types::AgentRole::Standard);
        execute("list_projects")
            .await
            .expect("a plain non-factory session is the operator's own");

        set_role(crate::types::AgentRole::Worker);
        let refused = execute("list_projects")
            .await
            .expect_err("a worker must not call a supervisor-only route");
    }

    /// Guards `cas serve`'s startup banner and empty-registry guard against
    /// silent registry shrink. If the `#[tool_router]` macro ever stops
    /// emitting a registration (refactor, feature flag, etc.) and the banner /
    /// empty-guard regression sneak in, this test fails immediately without
    /// requiring a full process spawn. See cas-5c05 review T7.
    #[test]
    fn registered_tool_names_includes_canonical_meta_tools() {
        let dir = TempDir::new().unwrap();
        let core = CasCore::with_daemon(dir.path().to_path_buf(), None, None);
        #[cfg(feature = "mcp-proxy")]
        let svc = CasService::new(core, None);
        #[cfg(not(feature = "mcp-proxy"))]
        let svc = CasService::new(core);

        let names = svc.registered_tool_names();

        // Sanity floor: 11 Cassy meta-tools (without proxy) plus 2 proxy tools
        // that compile-in regardless of feature gating. If this drops below
        // 11, the registry shrank and `cas serve`'s empty-registry guard is
        // the next line of defense.
        assert!(
            names.len() >= 11,
            "registry shrank — expected at least 11 tools, got {}: {:?}",
            names.len(),
            names
        );
        for required in [
            "memory",
            "task",
            "rule",
            "skill",
            "search",
            "system",
            "coordination",
            "factory",
            "verification",
            "team",
            "pattern",
            "spec",
            "artifact",
            "theme",
        ] {
            assert!(
                names.iter().any(|n| n == required),
                "missing canonical tool '{required}' in registry: {names:?}"
            );
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn active_system_preflight_is_live_mcp_evidence_without_project_registration() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let dir = TempDir::new().unwrap();
        crate::bounded_process::Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(dir.path())
            .status()
            .unwrap();
        crate::bounded_process::Command::new("git")
            .args([
                "remote",
                "add",
                "origin",
                "git@example.invalid:org/preflight.git",
            ])
            .current_dir(dir.path())
            .status()
            .unwrap();
        std::fs::create_dir(dir.path().join(".cas")).unwrap();
        std::fs::write(
            dir.path().join(".cas/config.toml"),
            "[project]\ncanonical_id = \"mcp-preflight-test\"\n",
        )
        .unwrap();
        assert!(!dir.path().join(".mcp.json").exists());

        let core = CasCore::with_daemon(dir.path().join(".cas"), None, None);
        #[cfg(feature = "mcp-proxy")]
        let svc = CasService::new(core, None);
        #[cfg(not(feature = "mcp-proxy"))]
        let svc = CasService::new(core);
        let req: SystemRequest = serde_json::from_value(serde_json::json!({
            "action": "preflight"
        }))
        .unwrap();
        let started = std::time::Instant::now();
        let result = svc.system(Parameters(req)).await.unwrap();
        assert!(
            started.elapsed() < std::time::Duration::from_secs(7),
            "MCP preflight exceeded its advertised runtime bound: {:?}",
            started.elapsed()
        );
        let text = result
            .content
            .into_iter()
            .filter_map(|content| match content {
                rmcp::model::ContentBlock::Text(text) => Some(text.text),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        let report: crate::factory_preflight::FactoryPreflightReport =
            serde_json::from_str(&text).unwrap();

        assert_eq!(report.schema_version, 2);
        assert!(report.runtime_elapsed_ms < report.runtime_bound_ms);
        assert!(report.cas_mcp.observed_via_mcp);
        assert!(!report.cas_mcp.configured);
        assert_eq!(
            report.cas_mcp.state,
            crate::factory_preflight::ComponentState::Ready
        );
        assert!(
            report
                .findings
                .iter()
                .all(|finding| finding.code != "cas_mcp.registration_missing")
        );
        for forbidden in [
            dir.path().to_string_lossy().as_ref(),
            "git -C",
            "Bearer ",
            "token=",
        ] {
            assert!(!text.contains(forbidden), "{forbidden} leaked: {text}");
        }
    }

    #[test]
    fn tool_dispatch_futures_stay_small_cas_1567() {
        // Unboxed, coordination_dispatch's debug-build future was 101464 bytes
        // (12368 boxed). Every caller frame copied it and the epic_split
        // cas_0795 journey overflowed the 2 MiB test thread on Linux. Keep
        // the same bound on every MCP tool before another action match grows.
        let dir = TempDir::new().unwrap();
        let service = CasService::new(
            CasCore::with_daemon(dir.path().to_path_buf(), None, None),
            None,
        );
        macro_rules! measure {
            ($tool:ident, $request:tt) => {{
                let req = serde_json::from_value(serde_json::json!($request)).unwrap();
                (
                    stringify!($tool),
                    std::mem::size_of_val(&service.$tool(Parameters(req))),
                )
            }};
        }
        let req: CoordinationRequest =
            serde_json::from_value(serde_json::json!({"action": "peers"})).unwrap();
        let sizes = [
            (
                "coordination_dispatch",
                std::mem::size_of_val(&service.coordination_dispatch(req)),
            ),
            measure!(memory, {"action": "list"}),
            measure!(task, {"action": "list"}),
            measure!(rule, {"action": "list"}),
            measure!(skill, {"action": "list"}),
            measure!(coordination, {"action": "peers"}),
            measure!(factory, {"action": "worker_status"}),
            measure!(search, {"action": "search"}),
            measure!(system, {"action": "version"}),
            measure!(verification, {"action": "list"}),
            measure!(artifact, {"action": "list"}),
            measure!(fixy, {"action": "create"}),
            measure!(knowledge, {"action": "list"}),
            measure!(team, {"action": "list"}),
            measure!(pattern, {"action": "list"}),
            measure!(spec, {"action": "list"}),
            measure!(theme, {"action": "read"}),
            measure!(mcp_search, {"code": ""}),
            measure!(mcp_execute, {"code": ""}),
        ];
        let mut measured_tools: Vec<_> = sizes
            .iter()
            .filter(|(name, _)| *name != "coordination_dispatch")
            .map(|(name, _)| (*name).to_owned())
            .collect();
        measured_tools.sort();
        let mut registered_tools = service.registered_tool_names();
        registered_tools.sort();
        assert_eq!(
            measured_tools, registered_tools,
            "update the future-size guard when MCP tools change"
        );
        let oversized: Vec<_> = sizes
            .iter()
            .filter(|(_, size)| *size >= 32 * 1024)
            .collect();
        assert!(
            oversized.is_empty(),
            "oversized tool futures: {oversized:?}; all sizes: {sizes:?}"
        );
    }
}

#[cfg(test)]
mod recovery_guidance_tests;
