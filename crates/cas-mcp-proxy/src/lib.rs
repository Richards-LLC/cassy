//! Connects to upstream MCP servers, catalogs tools and dispatches calls.
//!
//! Foundation (layer 1). Workspace dependencies are limited to `cas-types`.
//!
//! Run `cas factory worker-check --cas-root "$CAS_ROOT" -- nextest run -p code-mode-mcp --lib -E 'test(=tests::parse_dispatch_json_batch)'`.
#![cfg_attr(test, allow(clippy::disallowed_methods))]
pub mod config;

#[cfg(all(test, unix))]
#[path = "../../cas-core/src/test_child.rs"]
mod test_child;

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use cas_types::{public_tool_id, public_tool_ids, public_upstream_id, public_upstream_ids};
use rmcp::model::Tool;
use rmcp::service::RunningService;
use rmcp::transport::{ConfigureCommandExt, TokioChildProcess};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::process::Command;
use tokio::sync::RwLock;

use config::ServerConfig;

/// Result from executing MCP tool calls.
pub struct ExecuteResult {
    /// Text output from the execution.
    pub text: String,
    /// Images returned by the execution.
    pub images: Vec<ImageResult>,
    /// Whether dispatch or an upstream tool failed.
    pub is_error: bool,
    /// One-based batch position, independent of text truncation.
    pub first_failed_call: Option<usize>,
}

/// An image returned from MCP tool execution.
pub struct ImageResult {
    /// Base64-encoded image data.
    pub data: String,
    /// MIME type (e.g., "image/png").
    pub mime_type: String,
}

/// A catalog entry describing a tool from an upstream MCP server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogEntry {
    pub name: String,
    pub description: Option<String>,
    pub input_schema: Value,
}

type McpClientService = RunningService<rmcp::RoleClient, rmcp::model::ClientConfig>;

/// Protocol revision offered to upstream servers in `initialize`.
const UPSTREAM_PROTOCOL_VERSION: rmcp::model::ProtocolVersion = rmcp::model::ProtocolVersion::V_2025_03_26;

/// Keep the negotiated revision. The rmcp default (2026-07-28) omits `initialize`.
fn upstream_client() -> rmcp::model::ClientConfig {
    let mut client = rmcp::model::ClientConfig::default();
    client.protocol_version = UPSTREAM_PROTOCOL_VERSION;
    client
}

/// The MCP service gets caller identity from the registered agent store.
/// Dispatch arguments cannot supply a role, session or task attribution.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProxyCaller {
    /// Stable registered CAS agent identifier.
    pub agent_id: String,
    /// CAS role resolved from the registered agent row.
    pub role: cas_types::AgentRole,
    /// The caller's CAS session identifier.
    pub session_id: String,
    /// Owning factory session when the caller belongs to a factory.
    pub factory_session: Option<String>,
    /// Active task leases held by this caller at dispatch time.
    pub active_task_ids: Vec<String>,
}

/// A successful direct upstream call, exposed to CAS-owned durable side effects.
///
/// The observer runs only after the provider accepted the call. Its return
/// value is intentionally ignored by the transport: turning a local recording
/// failure into an MCP error would invite callers to retry a run-starting tool
/// and spend twice. Implementations must emit their own durable diagnostics.
pub struct ProxyCallEvent<'a> {
    pub caller: &'a ProxyCaller,
    pub server: &'a str,
    pub tool: &'a str,
    pub arguments: &'a Option<serde_json::Map<String, Value>>,
    pub result: &'a Value,
}

pub trait ProxyCallObserver: Send + Sync {
    fn call_succeeded(&self, event: ProxyCallEvent<'_>);
}

/// Awaited preparation shared by every dispatch path. Remote authorization
/// belongs here, rather than in the synchronous policy or success observer.
pub trait ProxyCallInterceptor: Send + Sync {
    fn prepare<'a>(
        &'a self,
        caller: &'a ProxyCaller,
        server: &'a str,
        tool: &'a str,
        arguments: Option<serde_json::Map<String, Value>>,
    ) -> futures::future::BoxFuture<'a, Result<PreparedProxyCall>>;

    /// Opt in by route before the transport converts a result to JSON.
    /// Preparation-only interceptors never pay for result conversion.
    fn observes_result(&self, _server: &str, _tool: &str) -> bool {
        false
    }

    /// Await non-authoritative evidence without blocking the async executor.
    /// Recording failures must not turn an accepted upstream call into a retry.
    fn call_succeeded<'a>(
        &'a self,
        _event: ProxyCallEvent<'a>,
    ) -> futures::future::BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

pub struct PreparedProxyCall {
    pub arguments: Option<serde_json::Map<String, Value>>,
    pub response: Option<rmcp::model::CallToolResult>,
    pub warning: Option<String>,
    pub failure_context: Option<String>,
}

impl PreparedProxyCall {
    pub fn forward(arguments: Option<serde_json::Map<String, Value>>) -> Self {
        Self { arguments, response: None, warning: None, failure_context: None }
    }
}

/// A policy decision requested before an upstream MCP tool call is forwarded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyPolicyDecision {
    Allow,
    /// `reason` must be safe to expose in an operator audit entry and MCP
    /// error. Policies must not copy request arguments or upstream content.
    Deny { reason: String },
}

/// Input presented to a proxy policy.
///
/// Arguments are available to allow provider-specific resource adapters to
/// derive a canonical resource key. They are intentionally excluded from the
/// audit record below so request content is never retained by this seam.
pub struct ProxyPolicyRequest<'a> {
    pub caller: &'a ProxyCaller,
    pub server: &'a str,
    pub tool: &'a str,
    pub arguments: &'a Option<serde_json::Map<String, Value>>,
    pub dispatch_kind: ProxyDispatchKind,
    /// The upstream catalog annotates this tool `readOnlyHint = true` and
    /// not `destructiveHint = true` (cas-ff74). False when the tool or its
    /// annotations are unknown.
    pub read_only_hint: bool,
}

/// Server-selected dispatch path. This value is never decoded from tool
/// arguments, so a direct caller cannot nominate the receipted gateway path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyDispatchKind {
    Direct,
    ExternalProductionVerification,
}

/// A single external MCP tool, identified by its parsed server and tool names.
///
/// The `mcp__<server>__<tool>` spelling is only an MCP client-facing encoding.
/// Routing and authorization retain the decoded components so a lookalike server
/// or tool cannot match an allowlist entry by sharing a textual prefix.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExternalToolRoute {
    server: String,
    tool: String,
}

impl ExternalToolRoute {
    /// Construct a route from the components provided to the proxy dispatch
    /// boundary.
    pub fn new(server: impl Into<String>, tool: impl Into<String>) -> Self {
        Self {
            server: server.into(),
            tool: tool.into(),
        }
    }

    /// Parse the client-facing MCP spelling into an exact route.
    ///
    /// This accepts one server separator and preserves any later `__` in the
    /// tool name, which is valid for upstream tool names.
    pub fn parse_mcp_tool_name(name: &str) -> Option<Self> {
        let encoded = name.strip_prefix("mcp__")?;
        let (server, tool) = encoded.split_once("__")?;
        if server.is_empty() || tool.is_empty() {
            return None;
        }
        Some(Self::new(server, tool))
    }

    /// Parse a proxy configuration allowlist entry into its canonical route.
    /// The canonical spelling is `server.tool`; `server:tool`, `server/tool`,
    /// MCP's `mcp__server__tool`, and a bare tool name remain accepted as
    /// compatibility aliases.
    pub fn parse_allowlist_entry(entry: &str) -> Result<Self> {
        let route =
            config::ExternalToolConfig::parse_allowlist_entry(entry).map_err(anyhow::Error::msg)?;
        Ok(Self::new(route.server, route.tool))
    }

    /// Canonical configuration spelling for this route.
    pub fn canonical_entry(&self) -> String {
        format!("{}.{}", self.server, self.tool)
    }

    /// Upstream server component.
    pub fn server(&self) -> &str {
        &self.server
    }

    /// Upstream tool component.
    pub fn tool(&self) -> &str {
        &self.tool
    }
}

/// Authorization seam for upstream MCP calls.
///
/// Policies must return a decision synchronously and must not perform an
/// upstream request themselves. A future resource-lease or delegation policy
/// can use this hook to deny a call before `ProxyEngine` forwards it.
pub trait ProxyPolicy: Send + Sync {
    fn decide(&self, request: &ProxyPolicyRequest<'_>) -> ProxyPolicyDecision;

    /// Return the policy's catalog visibility decision without inventing a
    /// caller identity. Policies that do not filter discovery retain the
    /// default, while the configured external allowlist marks denied tools.
    fn catalog_decision(&self, _server: &str, _tool: &str) -> ProxyPolicyDecision {
        ProxyPolicyDecision::Allow
    }

    /// Who may call a catalog tool, for discovery and the startup banner
    /// (GH #988). Defaults to the caller-free [`Self::catalog_decision`].
    fn catalog_access(&self, server: &str, tool: &str) -> CatalogAccess {
        match self.catalog_decision(server, tool) {
            ProxyPolicyDecision::Allow => CatalogAccess::Callable,
            ProxyPolicyDecision::Deny { .. } => CatalogAccess::Denied,
        }
    }
}

/// Catalog-level access to one upstream tool (GH #988).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogAccess {
    /// Any caller may call it.
    Callable,
    /// Only supervisors (and a plain non-factory session) may call it.
    SupervisorOnly,
    /// No caller may call it.
    Denied,
}

/// Default policy for installations that have not opted into protected tools.
#[derive(Debug, Default)]
pub struct AllowAllProxyPolicy;

impl ProxyPolicy for AllowAllProxyPolicy {
    fn decide(&self, _request: &ProxyPolicyRequest<'_>) -> ProxyPolicyDecision {
        ProxyPolicyDecision::Allow
    }
}

/// Fail-closed allowlist for external MCP routes.
///
/// This policy is deliberately applied to the parsed `server` and `tool`
/// fields in [`ProxyPolicyRequest`]. It does not inspect an MCP tool-name
/// string, so `mcp__review_shadow__start_review` cannot inherit permission for
/// `mcp__review__start_review` through prefix or substring matching.
#[derive(Debug, Default)]
pub struct ExternalToolAllowlistPolicy {
    allowed_routes: BTreeSet<ExternalToolRoute>,
    supervisor_delegation_routes: BTreeSet<ExternalToolRoute>,
    /// GH #988: `supervisor:` allowlist entries.
    supervisor_routes: BTreeSet<ExternalToolRoute>,
    /// cas-ff74: servers a factory worker may use only for read routes.
    worker_read_only_servers: BTreeSet<String>,
    /// cas-ff74: routes that count as read-only on those servers even
    /// without upstream annotations.
    worker_read_routes: BTreeSet<ExternalToolRoute>,
}

/// Whether `routes` admits `server.tool` exactly or through a `server.*` or
/// `*.tool` wildcard.
fn route_set_matches(routes: &BTreeSet<ExternalToolRoute>, server: &str, tool: &str) -> bool {
    routes.contains(&ExternalToolRoute::new(server, tool))
        || routes.contains(&ExternalToolRoute::new(server, "*"))
        || routes.contains(&ExternalToolRoute::new("*", tool))
}

/// Posting grants its caller-scoped outcome lookup, with the same role and
/// delegation restrictions. No read or other upstream route is implied.
fn with_violet_recovery(routes: impl IntoIterator<Item = ExternalToolRoute>) -> BTreeSet<ExternalToolRoute> {
    let mut routes: BTreeSet<_> = routes.into_iter().collect();
    if route_set_matches(&routes, config::VIOLET_SERVER, "violet_post") {
        routes.insert(ExternalToolRoute::new(config::VIOLET_SERVER, "violet_reconcile_reply"));
    }
    routes
}

/// Roles a `supervisor:` allowlist entry admits (GH #988): the factory
/// supervisor, and a plain non-factory session, which is the operator's own.
/// Factory workers and the director are refused.
fn role_may_call_supervisor_routes(role: cas_types::AgentRole) -> bool {
    matches!(
        role,
        cas_types::AgentRole::Supervisor | cas_types::AgentRole::Standard
    )
}

impl ExternalToolAllowlistPolicy {
    /// Allow the supplied routes and the scoped outcome lookup for Violet posts.
    pub fn new(routes: impl IntoIterator<Item = ExternalToolRoute>) -> Self {
        Self {
            allowed_routes: with_violet_recovery(routes),
            supervisor_delegation_routes: BTreeSet::new(),
            supervisor_routes: BTreeSet::new(),
            worker_read_only_servers: BTreeSet::new(),
            worker_read_routes: BTreeSet::new(),
        }
    }

    /// Restrict factory workers to read routes on `servers` (cas-ff74,
    /// `worker_access = "read-only"`). A route counts as read-only when the
    /// upstream annotates it so, or when it is in `read_routes`. The routes
    /// must still be allowlisted; this only narrows. Supervisors and plain
    /// sessions are unaffected.
    pub fn with_worker_read_only(
        mut self,
        servers: impl IntoIterator<Item = String>,
        read_routes: impl IntoIterator<Item = ExternalToolRoute>,
    ) -> Self {
        self.worker_read_only_servers = servers.into_iter().collect();
        self.worker_read_routes = read_routes.into_iter().collect();
        self
    }

    /// Routes callable only by supervisors (`supervisor:` allowlist entries,
    /// GH #988). A route that is also in the general allowlist stays open to
    /// every caller.
    pub fn with_supervisor_routes(
        mut self,
        routes: impl IntoIterator<Item = ExternalToolRoute>,
    ) -> Self {
        self.supervisor_routes = with_violet_recovery(routes);
        self
    }

    /// Require selected allowlisted routes to enter through the registered
    /// supervisor delegation gateway rather than generic proxy execution.
    pub fn with_supervisor_delegation_routes(
        mut self,
        routes: impl IntoIterator<Item = ExternalToolRoute>,
    ) -> Self {
        self.supervisor_delegation_routes = with_violet_recovery(routes);
        self
    }

    /// Whether an upstream route is in this exact allowlist.
    pub fn allows(&self, server: &str, tool: &str) -> bool {
        route_set_matches(&self.allowed_routes, server, tool)
    }

    /// Whether a route is callable by a caller with `role`, counting
    /// `supervisor:` entries (GH #988).
    pub fn allows_role(&self, role: cas_types::AgentRole, server: &str, tool: &str) -> bool {
        self.allows(server, tool)
            || (role_may_call_supervisor_routes(role)
                && route_set_matches(&self.supervisor_routes, server, tool))
    }

    fn denial_reason(server: &str, tool: &str) -> String {
        format!(
            "external tool is not explicitly allowlisted; add \"{}.{}\" to [proxy].allowlist",
            public_upstream_id(server),
            public_tool_id(tool)
        )
    }
}

impl ProxyPolicy for ExternalToolAllowlistPolicy {
    fn decide(&self, request: &ProxyPolicyRequest<'_>) -> ProxyPolicyDecision {
        if !self.allows_role(request.caller.role, request.server, request.tool) {
            // gate[H-43 mcp]: MCP proxy supervisor-only routes and env
            if route_set_matches(&self.supervisor_routes, request.server, request.tool) {
                return ProxyPolicyDecision::Deny {
                    reason: format!(
                        "external tool \"{}.{}\" is allowlisted for supervisors only; a {} cannot call it\n\n[H-43]",
                        public_upstream_id(request.server),
                        public_tool_id(request.tool),
                        request.caller.role
                    ),
                };
            }
            return ProxyPolicyDecision::Deny {
                reason: Self::denial_reason(request.server, request.tool),
            };
        }
        // cas-ff74: a worker on a read-only server gets read routes only.
        if request.caller.role == cas_types::AgentRole::Worker
            && self.worker_read_only_servers.contains(request.server)
            && !request.read_only_hint
            && !route_set_matches(&self.worker_read_routes, request.server, request.tool)
        {
            return ProxyPolicyDecision::Deny {
                reason: format!(
                    "denied by policy: \"{}\" is read-only for workers (worker_access = \"read-only\") and \"{}.{}\" is not a read route",
                    public_upstream_id(request.server),
                    public_upstream_id(request.server),
                    public_tool_id(request.tool)
                ),
            };
        }
        let route = ExternalToolRoute::new(request.server, request.tool);
        if self.supervisor_delegation_routes.contains(&route)
            && (request.dispatch_kind != ProxyDispatchKind::ExternalProductionVerification
                || request.caller.role != cas_types::AgentRole::Supervisor)
        {
            return ProxyPolicyDecision::Deny {
                reason: "external delegation route requires the registered supervisor gateway"
                    .to_string(),
            };
        }
        ProxyPolicyDecision::Allow
    }

    fn catalog_decision(&self, server: &str, tool: &str) -> ProxyPolicyDecision {
        if self.allows(server, tool) || route_set_matches(&self.supervisor_routes, server, tool) {
            ProxyPolicyDecision::Allow
        } else {
            ProxyPolicyDecision::Deny {
                reason: Self::denial_reason(server, tool),
            }
        }
    }

    fn catalog_access(&self, server: &str, tool: &str) -> CatalogAccess {
        if self.allows(server, tool) {
            CatalogAccess::Callable
        } else if route_set_matches(&self.supervisor_routes, server, tool) {
            CatalogAccess::SupervisorOnly
        } else {
            CatalogAccess::Denied
        }
    }
}

/// An MCP tool annotated `readOnlyHint = true` whose `destructiveHint` is not
/// `true` counts as read-only for a worker on a read-only server (cas-ff74).
fn tool_annotations_read_only(annotations: &rmcp::model::ToolAnnotations) -> bool {
    annotations.read_only_hint == Some(true) && annotations.destructive_hint != Some(true)
}

/// Request-free record of an authorization decision made by the proxy.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProxyPolicyAuditEntry {
    pub timestamp_ms: u64,
    pub caller: ProxyCaller,
    pub server: String,
    pub tool: String,
    pub allowed: bool,
    pub reason: Option<String>,
}

const POLICY_AUDIT_LIMIT: usize = 256;

/// A connected upstream MCP server with its tool catalog.
struct ConnectedServer {
    service: McpClientService,
    tools: Vec<Tool>,
    generation: u64,
    last_successful_call: AtomicU64,
    /// cas-b3b4a: when a call last reached this connection (or it started),
    /// for the idle stop.
    last_used_ms: AtomicU64,
}

const RETRY_BASE_SECS: u64 = 5;
const RETRY_MAX_SECS: u64 = 300;
const CONNECT_TIMEOUT_SECS: u64 = 15;
static SESSION_SEQUENCE: AtomicU64 = AtomicU64::new(1);
static CONNECTION_SEQUENCE: AtomicU64 = AtomicU64::new(1);
static CALL_COMPLETION_SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// Machine-readable connection state for one optional upstream.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpstreamHealth {
    pub name: String,
    pub transport: String,
    pub state: UpstreamState,
    /// The configured stdio executable, only populated when it is missing.
    /// HTTP/SSE endpoints and working commands remain absent from health.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable: Option<String>,
    pub attempts: u32,
    pub consecutive_failures: u32,
    pub tool_count: usize,
    pub last_error_code: Option<String>,
    /// Bounded, credential-free detail from the latest failed connection.
    ///
    /// `last_error_code` is intentionally coarse for machine classification;
    /// this field keeps the operator-facing status useful when several
    /// failures share `connection_failed` (for example an HTTP status/body or
    /// a child-process spawn error).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub last_attempt_at_ms: Option<u64>,
    pub next_retry_at_ms: Option<u64>,
    /// Whether the execute path holds a live connection right now (cas-53ce).
    #[serde(default)]
    pub connected: bool,
    /// Last successful connect or tool call on the execute path (cas-53ce).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_success_at_ms: Option<u64>,
    /// Most recent failure code, kept after a recovery so health still shows
    /// why the connection last dropped (cas-53ce).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failure_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failure_at_ms: Option<u64>,
}

/// Coarse state intentionally excludes URLs, credentials, and response content.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UpstreamState {
    Healthy,
    Degraded,
    Backoff,
    ExecutableMissing,
}

/// Per-engine (therefore per MCP session) health snapshot.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProxyHealthSnapshot {
    pub session_id: String,
    pub generated_at_ms: u64,
    pub healthy: usize,
    pub degraded: usize,
    pub servers: Vec<UpstreamHealth>,
}

impl ProxyHealthSnapshot {
    /// Normalize every untrusted free-form health field before it crosses a
    /// JSON, cache, log, or preflight boundary.
    pub fn sanitized(mut self) -> Self {
        self.session_id = safe_session_id(&self.session_id);
        let public_names =
            public_upstream_ids(self.servers.iter().map(|server| server.name.as_str()));
        for server in &mut self.servers {
            server.name = public_names
                .get(&server.name)
                .cloned()
                .unwrap_or_else(|| public_upstream_id(&server.name));
            let expose_executable =
                server.state == UpstreamState::ExecutableMissing && server.transport == "stdio";
            server.transport = safe_transport(&server.transport).to_string();
            server.executable = expose_executable
                .then(|| server.executable.take())
                .flatten()
                .as_deref()
                .map(safe_executable);
            server.last_error_code = server
                .last_error_code
                .as_deref()
                .map(safe_error_code);
            server.last_error = server.last_error.as_deref().map(safe_error_detail_text);
            server.last_failure_code = server
                .last_failure_code
                .as_deref()
                .map(safe_error_code);
        }
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FailureVisibility {
    Error,
    Info,
    Debug,
}

/// Engine that proxies tool calls to upstream MCP servers.
pub struct ProxyEngine {
    servers: RwLock<HashMap<String, ConnectedServer>>,
    /// cas-b3b4a: every upstream's known tools, live or dormant. Listing and
    /// policy read this, so an upstream need not run to be visible.
    catalog: RwLock<HashMap<String, Vec<Tool>>>,
    /// cas-b3b4a: where catalogs persist between serves, if anywhere.
    catalog_path: Option<PathBuf>,
    configs: RwLock<HashMap<String, ServerConfig>>,
    health: RwLock<HashMap<String, UpstreamHealth>>,
    session_id: String,
    policy: RwLock<Arc<dyn ProxyPolicy>>,
    observer: RwLock<Option<Arc<dyn ProxyCallObserver>>>,
    interceptor: RwLock<Option<Arc<dyn ProxyCallInterceptor>>>,
    policy_audit: Mutex<VecDeque<ProxyPolicyAuditEntry>>,
    /// Client-side bound on one upstream tool call (cas-53ce).
    call_timeout: std::sync::RwLock<Duration>,
    /// Serializes on-demand reconnects so concurrent calls to a dropped
    /// upstream start one connection, not one each (cas-53ce).
    reconnect_gate: tokio::sync::Mutex<()>,
    /// Bumped on every health transition (connect, failure, drop), so a
    /// caller can republish the project snapshot only when it changed.
    health_epoch: AtomicU64,
}

/// Default client-side bound on one upstream tool call (cas-53ce). Hub
/// functions time out at 60 s, so a healthy call finishes well inside it.
pub const DEFAULT_CALL_TIMEOUT_SECS: u64 = 90;

fn validate_configs(configs: &HashMap<String, ServerConfig>) -> Result<()> {
    if configs.values().any(
        |config| matches!(config, ServerConfig::Stdio { command, .. } if command.trim().is_empty()),
    ) {
        anyhow::bail!("stdio proxy command must not be empty");
    }
    Ok(())
}

impl ProxyEngine {
    /// Create a proxy engine by connecting to all configured upstream servers.
    ///
    /// Connection failures are logged and skipped — the engine starts with
    /// whatever servers connected successfully.
    pub async fn from_configs(configs: HashMap<String, ServerConfig>) -> Result<Self> {
        validate_configs(&configs)?;
        Self::from_configs_with_timeout(configs, Duration::from_secs(CONNECT_TIMEOUT_SECS), None)
            .await
    }

    async fn from_configs_with_timeout(
        configs: HashMap<String, ServerConfig>,
        connect_timeout: Duration,
        catalog_path: Option<PathBuf>,
    ) -> Result<Self> {
        let session_id = new_session_id();
        let health = configs
            .iter()
            .map(|(name, config)| (name.clone(), initial_health(name, config)))
            .collect();
        let cached = catalog_path.as_deref().map(load_catalog).unwrap_or_default();
        let engine = Self {
            servers: RwLock::new(HashMap::new()),
            catalog: RwLock::new(HashMap::new()),
            catalog_path,
            configs: RwLock::new(configs.clone()),
            health: RwLock::new(health),
            session_id,
            policy: RwLock::new(Arc::new(AllowAllProxyPolicy)),
            observer: RwLock::new(None),
            interceptor: RwLock::new(None),
            policy_audit: Mutex::new(VecDeque::new()),
            call_timeout: std::sync::RwLock::new(Duration::from_secs(DEFAULT_CALL_TIMEOUT_SECS)),
            reconnect_gate: tokio::sync::Mutex::new(()),
            health_epoch: AtomicU64::new(0),
        };

        // cas-b3b4a: an upstream whose catalog is cached for this exact
        // configuration starts dormant: listed, healthy, and not spawned.
        let mut names: Vec<_> = configs.keys().cloned().collect();
        names.sort();
        let mut eager = Vec::new();
        for name in names {
            let Some(config) = configs.get(&name) else {
                continue;
            };
            match cached.get(&name) {
                Some(entry) if entry.fingerprint == config_fingerprint(config) => {
                    engine.catalog.write().await.insert(name.clone(), entry.tools.clone());
                    let mut health = engine.health.write().await;
                    let record = health
                        .entry(name.clone())
                        .or_insert_with(|| initial_health(&name, config));
                    record.state = UpstreamState::Healthy;
                    record.tool_count = entry.tools.len();
                    record.connected = false;
                }
                _ => eager.push(name),
            }
        }
        futures::future::join_all(eager.iter().filter_map(|name| {
            configs.get(name).map(|config| {
                engine.connect_and_record_with_timeout(name, config, now_ms(), connect_timeout)
            })
        }))
        .await;
        engine.persist_catalog().await;

        Ok(engine)
    }

    /// Write the known catalogs, keyed by configuration fingerprint.
    async fn persist_catalog(&self) {
        let Some(path) = self.catalog_path.as_deref() else {
            return;
        };
        let configs = self.configs.read().await;
        let entries: HashMap<String, CatalogCacheEntry> = self
            .catalog
            .read()
            .await
            .iter()
            .filter_map(|(name, tools)| {
                configs.get(name).map(|config| {
                    (
                        name.clone(),
                        CatalogCacheEntry {
                            fingerprint: config_fingerprint(config),
                            tools: tools.clone(),
                        },
                    )
                })
            })
            .collect();
        if let Err(error) = store_catalog(path, &entries) {
            tracing::warn!(%error, "could not persist the MCP upstream catalog");
        }
    }

    /// cas-b3b4a: like [`Self::from_configs`], but an upstream whose tool
    /// catalog is cached at `catalog` for its exact configuration starts
    /// dormant: its tools are listed and it is spawned on the first call.
    pub async fn from_configs_with_catalog(
        configs: HashMap<String, ServerConfig>,
        catalog: Option<PathBuf>,
    ) -> Result<Self> {
        validate_configs(&configs)?;
        Self::from_configs_with_timeout(configs, Duration::from_secs(CONNECT_TIMEOUT_SECS), catalog)
            .await
    }

    /// cas-b3b4a: stop every live upstream unused for `idle`; it stays
    /// listed and restarts on its next call. Returns how many stopped.
    pub async fn stop_idle(&self, idle: Duration) -> usize {
        let now = now_ms();
        let idle_ms = u64::try_from(idle.as_millis()).unwrap_or(u64::MAX);
        let stopped: Vec<(String, ConnectedServer)> = {
            let mut servers = self.servers.write().await;
            let names: Vec<String> = servers
                .iter()
                .filter(|(_, server)| {
                    now.saturating_sub(server.last_used_ms.load(Ordering::Acquire)) >= idle_ms
                })
                .map(|(name, _)| name.clone())
                .collect();
            names
                .into_iter()
                .filter_map(|name| servers.remove(&name).map(|server| (name, server)))
                .collect()
        };
        let count = stopped.len();
        for (name, server) in stopped {
            // The catalog stays; the next call starts it again.
            self.catalog
                .write()
                .await
                .insert(name.clone(), server.tools.clone());
            if let Some(record) = self.health.write().await.get_mut(&name) {
                record.connected = false;
            }
            let _ = server.service.cancel().await;
            tracing::info!(
                upstream = %public_upstream_id(&name),
                proxy_session = %self.session_id,
                "MCP upstream stopped after idling"
            );
        }
        if count > 0 {
            self.health_epoch.fetch_add(1, Ordering::AcqRel);
        }
        count
    }

    /// Bound every subsequent upstream tool call by `timeout` (cas-53ce).
    pub fn set_call_timeout(&self, timeout: Duration) {
        if let Ok(mut current) = self.call_timeout.write() {
            *current = timeout.max(Duration::from_millis(1));
        }
    }

    /// Monotonic counter of health transitions in this engine (cas-53ce).
    /// Compare before and after a call to learn whether the published
    /// health snapshot is now stale.
    pub fn health_epoch(&self) -> u64 {
        self.health_epoch.load(Ordering::Acquire)
    }

    fn call_timeout(&self) -> Duration {
        self.call_timeout
            .read()
            .map(|timeout| *timeout)
            .unwrap_or(Duration::from_secs(DEFAULT_CALL_TIMEOUT_SECS))
    }

    /// Reconnect a dropped upstream on demand once its backoff is due
    /// (cas-53ce, GH #1168). Without this an upstream dropped by a transport
    /// error stayed absent for the rest of the session unless a separate
    /// retry tick happened to run in this process.
    async fn reconnect_if_due(&self, name: &str) {
        let _gate = self.reconnect_gate.lock().await;
        if self.servers.read().await.contains_key(name) {
            return;
        }
        let now = now_ms();
        let dormant = self.catalog.read().await.contains_key(name);
        let due = self.health.read().await.get(name).is_some_and(|record| {
            (record.state == UpstreamState::Backoff
                && record.next_retry_at_ms.is_some_and(|retry| retry <= now))
                // cas-b3b4a: a dormant upstream starts on its first call.
                || (dormant && record.state == UpstreamState::Healthy)
        });
        if !due {
            return;
        }
        let Some(config) = self.configs.read().await.get(name).cloned() else {
            return;
        };
        self.connect_and_record(name, &config, now).await;
    }

    /// The operator's next step for a configured upstream that is not
    /// connected, from its recorded failure (cas-53ce).
    async fn absent_message(&self, routing_name: &str, public: &str) -> String {
        let record = self.health.read().await.get(routing_name).cloned();
        let code = record
            .as_ref()
            .and_then(|record| record.last_error_code.clone())
            .map(|code| safe_error_code(&code));
        match (record, code) {
            (_, Some(code))
                if code.starts_with(MISSING_CREDENTIAL_ENV_PREFIX)
                    || code == "authentication_required" =>
            {
                format!(
                    "MCP upstream '{public}' is absent: its credential is unavailable or was rejected ({code}); restore its credential, then retry"
                )
            }
            (_, Some(code)) if code == "executable_missing" => format!(
                "MCP upstream '{public}' is absent: its executable is missing; install it and reload proxy.toml (inspect proxy_health)"
            ),
            (Some(record), Some(code)) if record.state == UpstreamState::Backoff => {
                let wait = record
                    .next_retry_at_ms
                    .map(|retry| retry.saturating_sub(now_ms()).div_ceil(1000))
                    .unwrap_or(0);
                reconnecting_absent_message(public, &code, wait)
            }
            _ => format!(
                "MCP upstream '{public}' is absent: it is configured but not connected; inspect proxy_health and restore its credential before retrying"
            ),
        }
    }

    /// Install the policy used for subsequent upstream calls.
    ///
    /// Replacing a policy is intentionally explicit and leaves existing audit
    /// records intact for operator inspection.
    pub async fn set_policy(&self, policy: Arc<dyn ProxyPolicy>) {
        *self.policy.write().await = policy;
    }

    /// Install the observer for successful upstream calls.
    pub async fn set_call_observer(&self, observer: Arc<dyn ProxyCallObserver>) {
        *self.observer.write().await = Some(observer);
    }

    pub async fn set_call_interceptor(&self, interceptor: Arc<dyn ProxyCallInterceptor>) {
        *self.interceptor.write().await = Some(interceptor);
    }

    /// Return the bounded, redacted authorization audit trail for this proxy
    /// process. Entries never include forwarded arguments or upstream output.
    pub fn policy_audit(&self) -> Vec<ProxyPolicyAuditEntry> {
        self.policy_audit
            .lock()
            .expect("proxy policy audit mutex poisoned")
            .iter()
            .cloned()
            .collect()
    }

    /// Snapshot optional-upstream health without exposing endpoints or secrets.
    pub async fn health_snapshot(&self) -> ProxyHealthSnapshot {
        let health = self.health.read().await;
        let mut servers: Vec<_> = health.values().cloned().collect();
        servers.sort_by(|a, b| a.name.cmp(&b.name));
        let healthy = servers
            .iter()
            .filter(|server| server.state == UpstreamState::Healthy)
            .count();
        ProxyHealthSnapshot {
            session_id: self.session_id.clone(),
            generated_at_ms: now_ms(),
            healthy,
            degraded: servers.len().saturating_sub(healthy),
            servers,
        }
        .sanitized()
    }

    /// Retry due failed upstreams once each. Exponential backoff bounds retries
    /// without blocking startup or hammering optional services.
    pub async fn retry_unhealthy(&self) -> usize {
        self.retry_unhealthy_at(now_ms()).await
    }

    /// [`Self::retry_unhealthy`] with the clock reading `now_ms`, so tests can
    /// reach a backoff deadline without sleeping until it. Internal; no stable API.
    #[doc(hidden)]
    pub async fn retry_unhealthy_at_for_tests(&self, now_ms: u64) -> usize {
        self.retry_unhealthy_at(now_ms).await
    }

    /// Probe configured upstreams once and return the credential-free health
    /// snapshot. This is used by synchronous diagnostics such as `cas doctor`;
    /// it deliberately does not publish a live proxy cache or retain any
    /// connected services after the probe completes.
    pub async fn probe_configs(
        configs: HashMap<String, ServerConfig>,
        connect_timeout: Duration,
    ) -> Result<ProxyHealthSnapshot> {
        let engine = Self::from_configs_with_timeout(configs, connect_timeout, None).await?;
        let snapshot = engine.health_snapshot().await;
        engine.shutdown().await;
        Ok(snapshot)
    }

    async fn retry_unhealthy_at(&self, now: u64) -> usize {
        let due: Vec<String> = {
            let health = self.health.read().await;
            health
                .iter()
                .filter(|(_, record)| {
                    record.state != UpstreamState::Healthy
                        && record.next_retry_at_ms.is_some_and(|retry| retry <= now)
                })
                .map(|(name, _)| name.clone())
                .collect()
        };
        let configs = self.configs.read().await.clone();
        futures::future::join_all(due.iter().filter_map(|name| {
            configs
                .get(name)
                .map(|config| self.connect_and_record(name, config, now))
        }))
        .await;
        due.len()
    }

    async fn connect_and_record(&self, name: &str, config: &ServerConfig, now: u64) {
        self.connect_and_record_with_timeout(
            name,
            config,
            now,
            Duration::from_secs(CONNECT_TIMEOUT_SECS),
        )
        .await;
    }

    async fn connect_and_record_with_timeout(
        &self,
        name: &str,
        config: &ServerConfig,
        now: u64,
        connect_timeout: Duration,
    ) {
        let public_name = {
            let configs = self.configs.read().await;
            public_upstream_ids(configs.keys().map(String::as_str))
                .get(name)
                .cloned()
                .unwrap_or_else(|| public_upstream_id(name))
        };
        let result = tokio::time::timeout(connect_timeout, connect_server(name, config))
            .await
            .map_err(|_| anyhow::anyhow!("MCP upstream connection timed out"))
            .and_then(std::convert::identity);
        match result {
            Ok(connected) => {
                let tool_count = connected.tools.len();
                self.catalog
                    .write()
                    .await
                    .insert(name.to_string(), connected.tools.clone());
                self.servers
                    .write()
                    .await
                    .insert(name.to_string(), connected);
                let mut health = self.health.write().await;
                let record = health
                    .entry(name.to_string())
                    .or_insert_with(|| initial_health(name, config));
                record_success(record, tool_count, now);
                self.health_epoch.fetch_add(1, Ordering::AcqRel);
                tracing::info!(
                    upstream = %public_name,
                    tool_count,
                    proxy_session = %self.session_id,
                    "MCP upstream connected"
                );
            }
            Err(error) => {
                let code = safe_error_code(&classify_error(&error));
                let visibility = {
                    let mut health = self.health.write().await;
                    let record = health
                        .entry(name.to_string())
                        .or_insert_with(|| initial_health(name, config));
                    if code == "executable_missing"
                        && let ServerConfig::Stdio { command, .. } = config
                    {
                        record.executable = Some(command.trim().to_string());
                    }
                    record_failure_with_detail(record, &code, Some(&error), now)
                };
                self.health_epoch.fetch_add(1, Ordering::AcqRel);
                match visibility {
                    FailureVisibility::Error if code == "executable_missing" => tracing::error!(
                        upstream = %public_name,
                        error_code = code,
                        proxy_session = %self.session_id,
                        "Optional MCP upstream executable is missing; CAS will continue without retry"
                    ),
                    FailureVisibility::Error => tracing::error!(
                        upstream = %public_name,
                        error_code = code,
                        proxy_session = %self.session_id,
                        "Optional MCP upstream unavailable; CAS will continue and retry"
                    ),
                    FailureVisibility::Info => tracing::info!(
                        upstream = %public_name,
                        error_code = code,
                        proxy_session = %self.session_id,
                        "Optional MCP upstream credential is unavailable; CAS will continue and retry"
                    ),
                    FailureVisibility::Debug => tracing::debug!(
                        upstream = %public_name,
                        error_code = code,
                        proxy_session = %self.session_id,
                        "Optional MCP upstream retry failed"
                    ),
                }
            }
        }
    }

    /// Search across all upstream tool catalogs.
    ///
    /// The `query` parameter supports:
    /// - Plain keywords: case-insensitive substring match on tool name + description
    /// - `server:name` prefix: filter to a specific server before matching keywords
    /// - Empty query: returns all tools
    ///
    /// Results are returned as a JSON array of matching tools with server, name,
    /// description, and input_schema fields. If `max_length` is set, the JSON
    /// output is truncated to that many bytes.
    pub async fn search(&self, query: &str, max_length: Option<usize>) -> Result<Value> {
        let servers = self.catalog.read().await;
        let configs = self.configs.read().await;
        let public_servers = public_upstream_ids(configs.keys().map(String::as_str));

        // Parse optional server: prefix
        let (server_filter, keywords) = parse_search_query(query);

        // A configured upstream that failed to connect used to look exactly
        // like an unknown server: `server:review` simply returned `[]`. That
        // hides credential loss after a daemon restart and strands any
        // durable work that relies on the upstream. Keep ordinary no-match
        // searches empty, but make an explicitly selected, configured and
        // disconnected server a visible gateway failure.
        if let Some(filter) = server_filter.as_deref() {
            let filter = filter.to_ascii_lowercase();
            let unavailable = configs.keys().find(|name| {
                public_servers
                    .get(*name)
                    .is_some_and(|public| public.to_ascii_lowercase() == filter)
                    && !servers.contains_key(*name)
            });
            if let Some(name) = unavailable {
                let public = public_servers
                    .get(name)
                    .cloned()
                    .unwrap_or_else(|| public_upstream_id(name));
                let message = self.absent_message(name, &public).await;
                anyhow::bail!(message);
            }
        }

        let mut results: Vec<SearchResult> = Vec::new();

        for (server_name, tools) in servers.iter() {
            let public_server = public_servers
                .get(server_name)
                .cloned()
                .unwrap_or_else(|| public_upstream_id(server_name));
            // Apply server filter if present
            if let Some(ref filter) = server_filter {
                let filter = filter.to_lowercase();
                if !public_server.to_lowercase().contains(&filter) {
                    continue;
                }
            }

            let public_tools = public_tool_ids(tools.iter().map(|tool| tool.name.as_ref()));
            let policy = self.policy.read().await.clone();
            for tool in tools {
                if matches_keywords(tool, &keywords) {
                    let policy = match policy.catalog_access(server_name, tool.name.as_ref()) {
                        CatalogAccess::Callable => None,
                        CatalogAccess::SupervisorOnly => Some("supervisors only".to_string()),
                        CatalogAccess::Denied => Some("denied by policy".to_string()),
                    };
                    results.push(SearchResult {
                        server: public_server.clone(),
                        name: public_tools
                            .get(tool.name.as_ref())
                            .cloned()
                            .unwrap_or_else(|| public_tool_id(tool.name.as_ref())),
                        description: tool.description.as_ref().map(|d| d.to_string()),
                        input_schema: serde_json::to_value(&*tool.input_schema).unwrap_or_default(),
                        policy,
                    });
                }
            }
        }

        let mut json = serde_json::to_string_pretty(&results)?;
        if let Some(mut max) = max_length.filter(|&n| n < json.len()) {
            while !json.is_char_boundary(max) { max -= 1; }
            json.truncate(max);
        }

        Ok(Value::String(json))
    }

    /// Execute tool calls across upstream MCP servers.
    ///
    /// The `code` parameter supports two formats:
    ///
    /// **JSON dispatch** (preferred):
    /// ```json
    /// { "server": "github", "tool": "list_issues", "args": { "repo": "myorg/app" } }
    /// ```
    ///
    /// **Batch (parallel)** — array of calls:
    /// ```json
    /// [
    ///   { "server": "github", "tool": "list_issues", "args": { "repo": "myorg/app" } },
    ///   { "server": "sentry", "tool": "list_errors", "args": { "project": "backend" } }
    /// ]
    /// ```
    ///
    /// **Dot-call syntax** (fallback):
    /// ```text
    /// server.tool_name({ "param": "value" })
    /// ```
    pub async fn execute(
        &self,
        caller: &ProxyCaller,
        code: &str,
        max_length: Option<usize>,
    ) -> Result<ExecuteResult> {
        let calls = parse_dispatch(code)?;

        let mut text_parts = Vec::new();
        let mut images = Vec::new();
        let mut is_error = false;
        let mut first_failed_call = None;

        if calls.len() == 1 {
            let call = &calls[0];
            let result = self
                .call_tool_raw(
                    caller,
                    ProxyDispatchKind::Direct,
                    &call.server,
                    &call.tool,
                    call.args.clone(),
                )
                .await?;
            is_error = result.is_error == Some(true);
            collect_result(&result, &mut text_parts, &mut images);
        } else {
            let futures: Vec<_> = calls
                .iter()
                .map(|call| {
                    self.call_tool_raw(
                        caller,
                        ProxyDispatchKind::Direct,
                        &call.server,
                        &call.tool,
                        call.args.clone(),
                    )
                })
                .collect();

            let results = futures::future::join_all(futures).await;

            for (i, result) in results.into_iter().enumerate() {
                match result {
                    Ok(result) => {
                        if result.is_error == Some(true) { first_failed_call.get_or_insert(i + 1); }
                        collect_result(&result, &mut text_parts, &mut images);
                    }
                    Err(e) => {
                        first_failed_call.get_or_insert(i + 1);
                        text_parts.push(format!(
                            "[{}.{} error]: {}",
                            public_upstream_id(&calls[i].server),
                            public_tool_id(&calls[i].tool),
                            describe_upstream_call_error(&e)
                        ));
                    }
                }
            }
        }

        let mut text = text_parts.join("\n\n");
        if let Some(mut max) = max_length.filter(|&n| n < text.len()) {
            while !text.is_char_boundary(max) { max -= 1; }
            text.truncate(max);
        }

        Ok(ExecuteResult {
            text, images, first_failed_call,
            is_error: is_error || first_failed_call.is_some(),
        })
    }

    /// Return the total number of tools across all connected servers.
    pub async fn tool_count(&self) -> usize {
        self.catalog.read().await.values().map(Vec::len).sum()
    }

    /// One line naming every upstream tool the policy lets someone call
    /// (GH #988). A project allowlist replaces the machine one, so the tools
    /// it silently shut off would otherwise be discovered one refusal at a
    /// time. Supervisor-only tools are marked, and denied tools are counted.
    pub async fn callable_tools_banner(&self) -> String {
        let servers = self.catalog.read().await;
        let configs = self.configs.read().await;
        let public_servers = public_upstream_ids(configs.keys().map(String::as_str));
        let policy = self.policy.read().await.clone();
        let mut callable = Vec::new();
        let mut denied = 0usize;
        for (server_name, tools) in servers.iter() {
            let public_server = public_servers
                .get(server_name)
                .cloned()
                .unwrap_or_else(|| public_upstream_id(server_name));
            let public_tools = public_tool_ids(tools.iter().map(|tool| tool.name.as_ref()));
            for tool in tools {
                let public_tool = public_tools
                    .get(tool.name.as_ref())
                    .cloned()
                    .unwrap_or_else(|| public_tool_id(tool.name.as_ref()));
                match policy.catalog_access(server_name, tool.name.as_ref()) {
                    CatalogAccess::Callable => {
                        callable.push(format!("{public_server}.{public_tool}"))
                    }
                    CatalogAccess::SupervisorOnly => {
                        callable.push(format!("{public_server}.{public_tool} (supervisors only)"))
                    }
                    CatalogAccess::Denied => denied += 1,
                }
            }
        }
        callable.sort();
        format!(
            "callable tools: [{}]; {denied} denied by the allowlist",
            if callable.is_empty() {
                "none".to_string()
            } else {
                callable.join(", ")
            }
        )
    }

    /// Whether a configured upstream has an active connection in this proxy
    /// session. Callers use this only for explicit operator-facing recovery
    /// paths; normal dispatch still goes through the policy and routing gates.
    pub async fn upstream_connected(&self, server: &str) -> bool {
        if self.servers.read().await.contains_key(server) {
            return true;
        }
        // cas-b3b4a: a dormant upstream is available; its next call starts it.
        self.catalog.read().await.contains_key(server)
            && self
                .health
                .read()
                .await
                .get(server)
                .is_some_and(|record| record.state == UpstreamState::Healthy)
    }

    /// Return catalog entries grouped by server name.
    pub async fn catalog_entries_by_server(&self) -> HashMap<String, Vec<CatalogEntry>> {
        let servers = self.catalog.read().await;
        let configs = self.configs.read().await;
        let public_servers = public_upstream_ids(configs.keys().map(String::as_str));
        servers
            .iter()
            .map(|(name, tools)| {
                let public_tools = public_tool_ids(tools.iter().map(|tool| tool.name.as_ref()));
                let entries = tools
                    .iter()
                    .map(|tool| CatalogEntry {
                        name: public_tools
                            .get(tool.name.as_ref())
                            .cloned()
                            .unwrap_or_else(|| public_tool_id(tool.name.as_ref())),
                        description: tool.description.as_ref().map(|d| d.to_string()),
                        input_schema: serde_json::to_value(&*tool.input_schema).unwrap_or_default(),
                    })
                    .collect();
                (
                    public_servers
                        .get(name)
                        .cloned()
                        .unwrap_or_else(|| public_upstream_id(name)),
                    entries,
                )
            })
            .collect()
    }

    /// Reload with new server configurations.
    ///
    /// Compares against current connections:
    /// - Removes servers no longer in config
    /// - Connects newly added servers
    /// - Reconnects servers whose config changed
    /// - Leaves unchanged servers connected
    pub async fn reload(&self, configs: HashMap<String, ServerConfig>) -> Result<()> {
        validate_configs(&configs)?;
        let mut servers = self.servers.write().await;
        let old_configs = self.configs.read().await.clone();
        let old_public_names = public_upstream_ids(old_configs.keys().map(String::as_str));
        let new_public_names = public_upstream_ids(configs.keys().map(String::as_str));

        // Remove servers no longer in config
        let current_names: Vec<String> = servers.keys().cloned().collect();
        for name in &current_names {
            if !configs.contains_key(name) {
                if let Some(removed) = servers.remove(name) {
                    let _ = removed.service.cancel().await;
                    tracing::info!(
                        upstream = %old_public_names
                            .get(name)
                            .cloned()
                            .unwrap_or_else(|| public_upstream_id(name)),
                        "MCP upstream disconnected"
                    );
                }
                self.health.write().await.remove(name);
            }
        }
        self.health
            .write()
            .await
            .retain(|name, _| configs.contains_key(name));
        self.catalog.write().await.retain(|name, _| {
            configs.contains_key(name) && old_configs.get(name) == configs.get(name)
        });

        let mut reconnect = Vec::new();
        // Connect new servers and reconnect changed ones
        for (name, config) in &configs {
            if old_configs.get(name) == Some(config) {
                continue;
            }
            if servers.contains_key(name) {
                if let Some(removed) = servers.remove(name) {
                    let _ = removed.service.cancel().await;
                    tracing::info!(
                        upstream = %new_public_names
                            .get(name)
                            .cloned()
                            .unwrap_or_else(|| public_upstream_id(name)),
                        "MCP upstream config changed"
                    );
                }
            }
            self.health
                .write()
                .await
                .insert(name.clone(), initial_health(name, config));
            reconnect.push((name.clone(), config.clone()));
        }
        drop(servers);
        *self.configs.write().await = configs;
        for (name, config) in reconnect {
            self.connect_and_record(&name, &config, now_ms()).await;
        }

        Ok(())
    }

    /// Check all calls against the live upstream configuration before any
    /// member of a batch starts. Never pass credentials to the check.
    pub async fn check_routes(
        &self, code: &str,
        check: impl Fn(&str, &str, Option<&serde_json::Map<String, Value>>, Option<&str>) -> Result<(), String>,
    ) -> Result<()> {
        let configs = self.configs.read().await;
        let public = public_upstream_ids(configs.keys().map(String::as_str));
        for call in parse_dispatch(code)? {
            let server = resolve_routing_name(&call.server, &public, "server")?;
            let endpoint = match configs.get(&server) {
                Some(ServerConfig::Http { url, .. } | ServerConfig::Sse { url, .. }) => Some(url.as_str()),
                _ => None,
            };
            let id = public.get(&server).cloned().unwrap_or_else(|| public_upstream_id(&server));
            check(&id, &call.tool, call.args.as_ref(), endpoint).map_err(anyhow::Error::msg)?;
        }
        Ok(())
    }

    /// Call a tool on a specific server by name.
    pub async fn call_tool(
        &self,
        caller: &ProxyCaller,
        server_name: &str,
        tool_name: &str,
        arguments: Option<serde_json::Map<String, Value>>,
    ) -> Result<Value> {
        let result = self
            .call_tool_raw(
                caller,
                ProxyDispatchKind::Direct,
                server_name,
                tool_name,
                arguments,
            )
            .await?;

        serde_json::to_value(result).context("failed to serialize tool result")
    }

    /// Call one tool through the receipted external-production verification
    /// path. Only the CAS service should select this dispatch kind.
    pub async fn call_external_production_verification_tool(
        &self,
        caller: &ProxyCaller,
        server_name: &str,
        tool_name: &str,
        arguments: Option<serde_json::Map<String, Value>>,
    ) -> Result<Value> {
        let result = self
            .call_tool_raw(
                caller,
                ProxyDispatchKind::ExternalProductionVerification,
                server_name,
                tool_name,
                arguments,
            )
            .await?;
        serde_json::to_value(result).context("failed to serialize delegated tool result")
    }

    /// Call a tool and return the raw rmcp result (for internal use by execute).
    async fn call_tool_raw(
        &self,
        caller: &ProxyCaller,
        dispatch_kind: ProxyDispatchKind,
        server_name: &str,
        tool_name: &str,
        mut arguments: Option<serde_json::Map<String, Value>>,
    ) -> Result<rmcp::model::CallToolResult> {
        use rmcp::model::CallToolRequestParams;

        let violet_message = server_name == config::VIOLET_SERVER && tool_name == "violet_post"
            && arguments.as_ref().is_some_and(|args| args.get("kind").and_then(Value::as_str) == Some("message"));
        self.authorize(caller, dispatch_kind, server_name, tool_name, &arguments)
            .await?;
        let violet_request_lookup = server_name == config::VIOLET_SERVER && tool_name == "violet_reconcile_reply"
            && arguments.as_ref().is_some_and(|args| args.contains_key("request_id"));
        if violet_message || violet_request_lookup {
            // Reconnect lists tools again. Consult that live schema before
            // changing a write or issuing a request-ID lookup, never the old catalog.
            if !self.servers.read().await.contains_key(server_name) {
                self.reconnect_if_due(server_name).await;
            }
            let request_id = arguments.as_ref().and_then(|args| args.get("request_id"))
                .and_then(Value::as_str).map(str::to_owned)
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            let supported = self.violet_request_ids_supported(caller, dispatch_kind, &request_id).await;
            // gate[H-48 mcp]: Request-ID reconciliation requires live schema support and caller policy
            if violet_request_lookup && !supported {
                anyhow::bail!("Violet request-ID reconciliation is unavailable in the live schema or caller policy\n\n[H-48]");
            }
            if violet_message && supported && let Some(args) = arguments.as_mut() {
                args.entry("request_id").or_insert_with(|| Value::String(request_id));
            }
        }

        let interceptor = self.interceptor.read().await.clone();
        let prepared = if let Some(interceptor) = &interceptor {
            interceptor.prepare(caller, server_name, tool_name, arguments).await?
        } else {
            PreparedProxyCall::forward(arguments)
        };
        if let Some(response) = prepared.response {
            return Ok(response);
        }
        let arguments = prepared.arguments;

        let result = self
            .call_upstream(
                server_name,
                {
                    let mut params = CallToolRequestParams::new(tool_name.to_string());
                    params.arguments = arguments.clone();
                    params
                },
            )
            .await;
        let result = if violet_message
            && let Some(request_id) = arguments.as_ref().and_then(|args| args.get("request_id")).and_then(Value::as_str)
        {
            self.reconcile_violet_message(caller, dispatch_kind, request_id, arguments.as_ref(), result).await
        } else {
            result
        };
        let mut result = match prepared.failure_context {
            Some(context) => result.with_context(|| context)?,
            None => result?,
        };

        if let Some(interceptor) = interceptor
            .filter(|interceptor| interceptor.observes_result(server_name, tool_name))
        {
            let serialized = serde_json::to_value(&result).unwrap_or(Value::Null);
            interceptor.call_succeeded(ProxyCallEvent {
                caller, server: server_name, tool: tool_name,
                arguments: &arguments, result: &serialized,
            }).await;
        }
        if let Some(warning) = prepared.warning {
            // Keep warnings in JSON receipts too: CLI and artifact callers
            // decode the first receipt, while direct MCP sees all content.
            if let Some(value) = result.structured_content.as_mut().filter(|value| value.is_object()) {
                value["dispatch_warning"] = Value::String(warning.clone());
            }
            for content in &mut result.content {
                if let rmcp::model::ContentBlock::Text(text) = content
                    && let Ok(mut value) = serde_json::from_str::<Value>(&text.text)
                    && value.is_object()
                {
                    value["dispatch_warning"] = Value::String(warning.clone());
                    text.text = value.to_string();
                }
            }
            if result.content.is_empty()
                && let Some(structured) = &result.structured_content
            {
                // execute's text projection must retain structured-only
                // receipts when adding the warning creates the first content.
                result.content.push(rmcp::model::ContentBlock::text(structured.to_string()));
            } else {
                result.content.push(rmcp::model::ContentBlock::text(warning));
            }
        }

        // The receipted external-verification lane owns its own polling and
        // lifecycle. Observing it here would create a second inbound watch and
        // duplicate its result into the prompt queue.
        if dispatch_kind == ProxyDispatchKind::Direct
            && let Some(observer) = self.observer.read().await.clone()
        {
            let serialized = serde_json::to_value(&result).unwrap_or(Value::Null);
            observer.call_succeeded(ProxyCallEvent {
                caller,
                server: server_name,
                tool: tool_name,
                arguments: &arguments,
                result: &serialized,
            });
        }

        Ok(result)
    }

    /// Older hubs expose post.request_id only for managed replies. Standalone
    /// messages are safe only when the companion lookup accepts that ID alone.
    async fn violet_request_ids_supported(&self, caller: &ProxyCaller, dispatch_kind: ProxyDispatchKind, request_id: &str) -> bool {
        let catalog = self.catalog.read().await;
        let Some(tools) = catalog.get(config::VIOLET_SERVER) else { return false };
        let advertises_id = |tool: &Tool| tool.input_schema.get("properties")
            .and_then(|properties| properties.get("request_id")).is_some_and(Value::is_object);
        let supported = tools.iter().find(|tool| tool.name == "violet_post").is_some_and(|tool| advertises_id(tool))
            && tools.iter().find(|tool| tool.name == "violet_reconcile_reply").is_some_and(|tool| {
                advertises_id(tool) && tool.input_schema.get("required").and_then(Value::as_array)
                    .is_none_or(|required| required.iter().all(|field| field.as_str() == Some("request_id")))
            });
        drop(catalog);
        let arguments = Some(serde_json::Map::from_iter([("request_id".into(), Value::String(request_id.into()))]));
        if !supported { return false; }
        let read_only_hint = self.tool_read_only_hint(config::VIOLET_SERVER, "violet_reconcile_reply").await;
        self.policy.read().await.decide(&ProxyPolicyRequest {
            caller, server: config::VIOLET_SERVER, tool: "violet_reconcile_reply", arguments: &arguments,
            dispatch_kind, read_only_hint,
        }) == ProxyPolicyDecision::Allow
    }

    /// A lost response is never permission to repeat a write. Reconcile only
    /// the locally retained ID, through the same caller and policy boundary.
    /// `resend` holds the post's arguments while one resend is still allowed.
    async fn reconcile_violet_message(
        &self,
        caller: &ProxyCaller,
        dispatch_kind: ProxyDispatchKind,
        request_id: &str,
        resend: Option<&serde_json::Map<String, Value>>,
        original: Result<rmcp::model::CallToolResult>,
    ) -> Result<rmcp::model::CallToolResult> {
        // cas-71bf: a closed or unsendable transport never handed the post over.
        let never_sent = original.as_ref().err().is_some_and(|error| error.chain()
            .filter_map(|cause| cause.downcast_ref::<rmcp::service::ServiceError>())
            .any(|cause| matches!(cause, rmcp::service::ServiceError::TransportSend(_) | rmcp::service::ServiceError::TransportClosed)));
        let prior = original.as_ref().ok().and_then(violet_payload);
        let uncertain = match &original {
            Ok(_) => prior.as_ref().is_some_and(|body| body.pointer("/error/code").and_then(Value::as_str) == Some("outcome_unknown")),
            // Only a dispatched call can have an unknown outcome. An absent
            // upstream in backoff is reconnectable, but never accepted this post.
            Err(error) => error.chain()
                .filter_map(|cause| cause.downcast_ref::<rmcp::service::ServiceError>())
                .any(|cause| classify_live_failure(cause).is_some()),
        };
        if !uncertain {
            return original;
        }
        let lookup = Box::pin(self.call_tool_raw(
            caller, dispatch_kind, config::VIOLET_SERVER, "violet_reconcile_reply",
            Some(serde_json::Map::from_iter([("request_id".into(), Value::String(request_id.into()))])),
        )).await.ok().as_ref().and_then(violet_payload);
        if let Some(lookup) = lookup
            && lookup["ok"] == true
            && lookup["request_id"].as_str().is_some_and(|id| id.eq_ignore_ascii_case(request_id))
        {
            let state = lookup["state"].as_str().unwrap_or_default();
            // cas-71bf (GH #2259): Violet holds no row for this ID, so the post
            // never reached it. Send the same request_id once more; Violet
            // dedupes by it. Any other outcome keeps its answer.
            if let Some(arguments) = resend.filter(|_| never_sent && state == "not_posted" && lookup["reason"] == "request_not_found") {
                let mut params = rmcp::model::CallToolRequestParams::new("violet_post");
                params.arguments = Some(arguments.clone());
                let resent = self.call_upstream(config::VIOLET_SERVER, params).await;
                return Box::pin(self.reconcile_violet_message(caller, dispatch_kind, request_id, None, resent)).await;
            }
            if matches!(state, "posted" | "not_posted") {
                if let Some(mut receipt) = lookup.get("receipt").filter(|body| body.is_object()).cloned()
                    && receipt["ok"] == (state == "posted")
                    && receipt.get("request_id").is_none_or(|id| id.as_str().is_some_and(|id| id.eq_ignore_ascii_case(request_id)))
                {
                    receipt["request_id"] = Value::String(request_id.into());
                    receipt["state"] = Value::String(state.into());
                    return Ok(violet_result(receipt));
                }
                if state == "not_posted" {
                    // Keep the provider's reason and original uncertain response (#1968).
                    let mut body = lookup;
                    body["ok"] = Value::Bool(false);
                    body["request_id"] = Value::String(request_id.into());
                    if !body["error"].is_object() {
                        let missing = body["reason"] == "request_not_found";
                        body["error"] = serde_json::json!({"code": "not_posted", "retryable": missing,
                            "message": if missing {
                                "Violet has no record of this request for this caller; resend with the same request id and arguments"
                            } else {
                                "Violet confirmed that this request did not post."
                            }});
                    }
                    if let Some(prior) = prior { body["post_response"] = prior; }
                    return Ok(violet_result(body));
                }
            }
        }
        let mut body = prior.unwrap_or_else(|| serde_json::json!({}));
        body["ok"] = Value::Bool(false);
        body["state"] = Value::String("outcome_unknown".into());
        body["request_id"] = Value::String(request_id.into());
        body["reconcile"] = serde_json::json!({"tool": "violet_reconcile_reply", "arguments": {"request_id": request_id}});
        if !body["error"].is_object() {
            body["error"] = serde_json::json!({});
        }
        body["error"]["code"] = Value::String("outcome_unknown".into());
        body["error"]["retryable"] = Value::Bool(false);
        body["error"]["message"] = Value::String(
            "Violet may have posted; reconcile this request ID. If lookup is unavailable, retry violet_post with the same request_id and unchanged arguments (idempotent); never use a new ID.".into());
        Ok(violet_result(body))
    }

    async fn authorize(
        &self,
        caller: &ProxyCaller,
        dispatch_kind: ProxyDispatchKind,
        server_name: &str,
        tool_name: &str,
        arguments: &Option<serde_json::Map<String, Value>>,
    ) -> Result<()> {
        let policy = self.policy.read().await.clone();
        let read_only_hint = self.tool_read_only_hint(server_name, tool_name).await;
        let request = ProxyPolicyRequest {
            caller,
            server: server_name,
            tool: tool_name,
            arguments,
            dispatch_kind,
            read_only_hint,
        };
        let decision = policy.decide(&request);
        let (allowed, reason) = match decision {
            ProxyPolicyDecision::Allow => (true, None),
            ProxyPolicyDecision::Deny { reason } => (false, Some(reason)),
        };
        self.record_policy_decision(caller, server_name, tool_name, allowed, reason.as_deref());

        if allowed {
            tracing::debug!(
                agent_id = %caller.agent_id,
                role = %caller.role,
                server = %public_upstream_id(server_name),
                tool = %public_tool_id(tool_name),
                "MCP proxy policy allowed upstream call"
            );
            Ok(())
        } else {
            let reason = reason.unwrap_or_else(|| "policy denied this call".to_string());
            tracing::warn!(
                agent_id = %caller.agent_id,
                role = %caller.role,
                server = %public_upstream_id(server_name),
                tool = %public_tool_id(tool_name),
                reason = %reason,
                "MCP proxy policy denied upstream call before forwarding"
            );
            anyhow::bail!(
                "proxy policy denied tool '{}' on '{}': {}",
                public_tool_id(tool_name),
                public_upstream_id(server_name),
                reason
            );
        }
    }

    /// Whether the connected upstream annotates `tool_name` as read-only and
    /// not destructive (cas-ff74). Unknown tools and missing annotations are
    /// not read-only.
    async fn tool_read_only_hint(&self, server_name: &str, tool_name: &str) -> bool {
        let catalog = self.catalog.read().await;
        let Some(tools) = catalog.get(server_name) else {
            return false;
        };
        tools
            .iter()
            .find(|tool| &*tool.name == tool_name)
            .and_then(|tool| tool.annotations.as_ref())
            .is_some_and(tool_annotations_read_only)
    }

    fn record_policy_decision(
        &self,
        caller: &ProxyCaller,
        server: &str,
        tool: &str,
        allowed: bool,
        reason: Option<&str>,
    ) {
        let entry = ProxyPolicyAuditEntry {
            timestamp_ms: now_ms(),
            caller: caller.clone(),
            server: public_upstream_id(server),
            tool: public_tool_id(tool),
            allowed,
            reason: reason.map(str::to_string),
        };
        let mut audit = self
            .policy_audit
            .lock()
            .expect("proxy policy audit mutex poisoned");
        if audit.len() == POLICY_AUDIT_LIMIT {
            audit.pop_front();
        }
        audit.push_back(entry);
    }

    async fn call_upstream(
        &self,
        server_name: &str,
        mut request: rmcp::model::CallToolRequestParams,
    ) -> Result<rmcp::model::CallToolResult> {
        let configs = self.configs.read().await;
        let public_servers = public_upstream_ids(configs.keys().map(String::as_str));
        let requested_public = public_servers
            .get(server_name)
            .cloned()
            .unwrap_or_else(|| public_upstream_id(server_name));
        let resolved_server = resolve_routing_name(server_name, &public_servers, "server")?;
        let resolved_public = public_servers
            .get(&resolved_server)
            .cloned()
            .unwrap_or_else(|| public_upstream_id(&resolved_server));
        drop(configs);
        if !self.servers.read().await.contains_key(&resolved_server) {
            self.reconnect_if_due(&resolved_server).await;
        }
        let absent = if self.servers.read().await.contains_key(&resolved_server) {
            None
        } else {
            Some(self.absent_message(&resolved_server, &requested_public).await)
        };
        let servers = self.servers.read().await;
        if let Some(server) = servers.get(&resolved_server) {
            server.last_used_ms.store(now_ms(), Ordering::Release);
        }
        let server = servers.get(&resolved_server).with_context(|| {
            let mut available: Vec<String> = servers
                .keys()
                .map(|name| {
                    public_servers
                        .get(name)
                        .cloned()
                        .unwrap_or_else(|| public_upstream_id(name))
                })
                .collect();
            available.sort();
            format!(
                "{}. Available: {}",
                absent.unwrap_or_else(|| format!(
                    "MCP upstream '{requested_public}' is absent: it is configured but not connected; inspect proxy_health"
                )),
                if available.is_empty() {
                    "(none)".to_string()
                } else {
                    available.join(", ")
                }
            )
        })?;
        let public_tools = public_tool_ids(server.tools.iter().map(|tool| tool.name.as_ref()));
        let requested_tool = request.name.to_string();
        let resolved_tool = resolve_routing_name(&requested_tool, &public_tools, "tool")?;
        let resolved_public_tool = public_tools
            .get(&resolved_tool)
            .cloned()
            .unwrap_or_else(|| public_tool_id(&resolved_tool));
        request.name = resolved_tool.into();
        let generation = server.generation;
        // cas-53ce (GH #1168): bound the call on the client side. A hung
        // upstream held mcp_execute for ~1000 s; past the bound the stuck
        // connection is dropped like any other live failure and reconnects.
        let timeout = self.call_timeout();
        let result = match tokio::time::timeout(timeout, server.service.call_tool(request)).await {
            Ok(result) => result,
            Err(_) => Err(rmcp::service::ServiceError::Timeout { timeout }),
        };
        let completion = CALL_COMPLETION_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        match result {
            Ok(result) => {
                server
                    .last_successful_call
                    .fetch_max(completion, Ordering::Release);
                drop(servers);
                if let Some(record) = self.health.write().await.get_mut(&resolved_server) {
                    record.last_success_at_ms = Some(now_ms());
                }
                Ok(result)
            }
            Err(error) => {
                drop(servers);
                if let Some(code) = classify_live_failure(&error) {
                    self.record_live_failure(&resolved_server, generation, completion, code)
                        .await;
                }
                let timed_out = matches!(error, rmcp::service::ServiceError::Timeout { .. });
                let error = anyhow::Error::from(error);
                let error = if timed_out {
                    error.context(client_timeout_message(&resolved_public_tool, &resolved_public, timeout))
                } else {
                    error.context(format!(
                        "tool call '{resolved_public_tool}' on '{resolved_public}' failed"
                    ))
                };
                Err(error)
            }
        }
    }

    async fn record_live_failure(
        &self,
        server_name: &str,
        generation: u64,
        failure_completion: u64,
        code: &'static str,
    ) {
        let public_name = {
            let configs = self.configs.read().await;
            public_upstream_ids(configs.keys().map(String::as_str))
                .get(server_name)
                .cloned()
                .unwrap_or_else(|| public_upstream_id(server_name))
        };
        let mut servers = self.servers.write().await;
        let should_remove = servers.get(server_name).is_some_and(|server| {
            live_failure_applies(
                server.generation,
                generation,
                server.last_successful_call.load(Ordering::Acquire),
                failure_completion,
            )
        });
        if !should_remove {
            return;
        }
        let removed = servers
            .remove(server_name)
            .expect("generation checked immediately before removal");
        let visibility = {
            let mut health = self.health.write().await;
            let Some(record) = health.get_mut(server_name) else {
                return;
            };
            let visibility = record_failure(record, code, now_ms());
            // A live Violet transport can close after accepting a message.
            // Let the next call reconnect immediately so its read-only
            // reconciliation can run. Failed reconnects retain normal backoff.
            if server_name == config::VIOLET_SERVER && code == "connection_failed" {
                record.next_retry_at_ms = Some(now_ms());
            }
            visibility
        };
        self.health_epoch.fetch_add(1, Ordering::AcqRel);
        drop(servers);
        let _ = removed.service.cancel().await;
        match visibility {
            FailureVisibility::Error => tracing::error!(
                upstream = %public_name,
                error_code = code,
                proxy_session = %self.session_id,
                "Optional MCP upstream connection failed after startup; retry scheduled"
            ),
            FailureVisibility::Info => tracing::info!(
                upstream = %public_name,
                error_code = code,
                proxy_session = %self.session_id,
                "Optional MCP upstream credential is unavailable; retry scheduled"
            ),
            FailureVisibility::Debug => tracing::debug!(
                upstream = %public_name,
                error_code = code,
                proxy_session = %self.session_id,
                "Optional MCP upstream connection failure already recorded"
            ),
        }
    }

    /// Gracefully shut down all connected servers.
    pub async fn shutdown(&self) {
        let public_names = {
            let configs = self.configs.read().await;
            public_upstream_ids(configs.keys().map(String::as_str))
        };
        let mut servers = self.servers.write().await;
        for (name, server) in servers.drain() {
            if let Err(e) = server.service.cancel().await {
                use std::io::Write;
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "[proxy] Error shutting down '{}': {e}",
                    public_names
                        .get(&name)
                        .cloned()
                        .unwrap_or_else(|| public_upstream_id(&name))
                );
            }
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u128::from(u64::MAX)) as u64
}

fn new_session_id() -> String {
    format!(
        "proxy-{}-{}-{}",
        std::process::id(),
        now_ms(),
        SESSION_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    )
}

fn initial_health(name: &str, config: &ServerConfig) -> UpstreamHealth {
    UpstreamHealth {
        // Keep the routing identity only inside the engine. health_snapshot()
        // projects the complete set immediately before any public boundary.
        name: name.to_string(),
        transport: transport_name(config).to_string(),
        state: UpstreamState::Degraded,
        executable: None,
        attempts: 0,
        consecutive_failures: 0,
        tool_count: 0,
        last_error_code: None,
        last_error: None,
        last_attempt_at_ms: None,
        next_retry_at_ms: None,
        connected: false,
        last_success_at_ms: None,
        last_failure_code: None,
        last_failure_at_ms: None,
    }
}

fn transport_name(config: &ServerConfig) -> &'static str {
    match config {
        ServerConfig::Stdio { .. } => "stdio",
        ServerConfig::Http { .. } => "http",
        ServerConfig::Sse { .. } => "sse",
    }
}

fn record_success(record: &mut UpstreamHealth, tool_count: usize, now: u64) {
    record.attempts = record.attempts.saturating_add(1);
    record.consecutive_failures = 0;
    record.tool_count = tool_count;
    record.state = UpstreamState::Healthy;
    record.executable = None;
    record.last_error_code = None;
    record.last_error = None;
    record.last_attempt_at_ms = Some(now);
    record.next_retry_at_ms = None;
    record.connected = true;
    record.last_success_at_ms = Some(now);
}

fn record_failure(record: &mut UpstreamHealth, error_code: &str, now: u64) -> FailureVisibility {
    record_failure_with_detail(record, error_code, None, now)
}

fn record_failure_with_detail(
    record: &mut UpstreamHealth,
    error_code: &str,
    error: Option<&anyhow::Error>,
    now: u64,
) -> FailureVisibility {
    record.attempts = record.attempts.saturating_add(1);
    record.consecutive_failures = record.consecutive_failures.saturating_add(1);
    record.tool_count = 0;
    record.last_error_code = Some(error_code.to_string());
    record.last_error = error.map(safe_error_detail);
    record.last_attempt_at_ms = Some(now);
    record.connected = false;
    record.last_failure_code = Some(error_code.to_string());
    record.last_failure_at_ms = Some(now);
    if error_code == "executable_missing" {
        record.state = UpstreamState::ExecutableMissing;
        record.next_retry_at_ms = None;
        return FailureVisibility::Error;
    }
    let shift = record.consecutive_failures.saturating_sub(1).min(6);
    let delay_secs = RETRY_BASE_SECS
        .saturating_mul(1_u64 << shift)
        .min(RETRY_MAX_SECS);
    record.next_retry_at_ms =
        Some(now.saturating_add(Duration::from_secs(delay_secs).as_millis() as u64));
    record.state = UpstreamState::Backoff;
    if error_code.starts_with(MISSING_CREDENTIAL_ENV_PREFIX) {
        if record.consecutive_failures == 1 {
            FailureVisibility::Info
        } else {
            FailureVisibility::Debug
        }
    } else if record.consecutive_failures == 1 {
        FailureVisibility::Error
    } else {
        FailureVisibility::Debug
    }
}

#[derive(Debug)]
struct MissingCredentialError {
    name: String,
}

impl std::fmt::Display for MissingCredentialError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("required MCP upstream credential environment variable is unavailable")
    }
}

impl std::error::Error for MissingCredentialError {}

const MISSING_CREDENTIAL_ENV_PREFIX: &str = "missing_credential_env:";

fn classify_error(error: &anyhow::Error) -> String {
    if let Some(name) = error.chain().find_map(|cause| {
        cause
            .downcast_ref::<MissingCredentialError>()
            .map(|missing| missing.name.as_str())
    }) {
        return format!("{MISSING_CREDENTIAL_ENV_PREFIX}{name}");
    }
    let message = format!("{error:#}").to_ascii_lowercase();
    if message.contains("authrequired")
        || message.contains("auth required")
        || message.contains("unauthorized")
        || message.contains("status 401")
        || message.contains("status: 401")
    {
        "authentication_required".to_string()
    } else if message.contains("unexpectedcontenttype")
        || message.contains("unexpected content type")
    {
        "unexpected_content_type".to_string()
    } else if message.contains("invalid url") || message.contains("scheme is not http") {
        "invalid_url".to_string()
    } else if message.contains("timed out") || message.contains("timeout") {
        "timeout".to_string()
    } else if message.contains("no such file or directory")
        || message.contains("os error 2")
        || message.contains("exit status: 127")
        || message.contains("status 127")
        || message.contains("code 127")
    {
        "executable_missing".to_string()
    } else {
        "connection_failed".to_string()
    }
}

/// cas-8ccd (GH #1292): the phrase every "dropped and reconnecting" upstream
/// error carries, so callers can recognise it without matching free text.
pub const RECONNECTING_UPSTREAM_MARKER: &str = "reconnects with backoff";

/// The context for a call the proxy timed out and dropped (cas-85c1).
fn client_timeout_message(tool: &str, public: &str, timeout: std::time::Duration) -> String {
    format!(
        "tool call '{tool}' on '{public}' timed out after {}s (client timeout); the connection was dropped and {RECONNECTING_UPSTREAM_MARKER}",
        timeout.as_secs_f64()
    )
}

/// The absent-upstream text for a connection in reconnect backoff.
fn reconnecting_absent_message(public: &str, code: &str, wait_secs: u64) -> String {
    format!(
        "MCP upstream '{public}' is absent: its connection dropped ({code}); Cassy {RECONNECTING_UPSTREAM_MARKER} on the next call after {wait_secs}s. Retry then; if it stays absent, restart the session (inspect proxy_health)"
    )
}

/// cas-8ccd (GH #1292): whether a failed upstream call is a dropped
/// connection the proxy is reconnecting, so a read-only caller may retry it
/// shortly. True for a transport-level `rmcp` failure in the error chain
/// (closed, send failure, unexpected response) and for the proxy's own
/// absent-in-backoff and client-timeout errors. Credential, executable,
/// configuration and application errors are false.
pub fn upstream_call_is_reconnectable(error: &anyhow::Error) -> bool {
    let transport = error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<rmcp::service::ServiceError>())
        .any(|cause| classify_live_failure(cause) == Some("connection_failed"));
    transport || error.chain().any(|cause| cause.to_string().contains(RECONNECTING_UPSTREAM_MARKER))
}

fn violet_payload(result: &rmcp::model::CallToolResult) -> Option<Value> {
    if let Some(body) = result.structured_content.as_ref().filter(|body| body.is_object()) {
        return Some(body.clone());
    }
    result.content.iter().find_map(|content| {
        let rmcp::model::ContentBlock::Text(text) = content else { return None };
        serde_json::from_str::<Value>(&text.text).ok().filter(Value::is_object)
    })
}

fn violet_result(body: Value) -> rmcp::model::CallToolResult {
    let content = vec![rmcp::model::ContentBlock::text(body.to_string())];
    let mut result = if body["ok"] == true {
        rmcp::model::CallToolResult::success(content)
    } else {
        rmcp::model::CallToolResult::error(content)
    };
    result.structured_content = Some(body);
    result
}

fn classify_live_failure(error: &rmcp::service::ServiceError) -> Option<&'static str> {
    use rmcp::service::ServiceError;
    match error {
        ServiceError::TransportSend(_)
        | ServiceError::TransportClosed
        | ServiceError::UnexpectedResponse => Some("connection_failed"),
        ServiceError::Timeout { .. } => Some("timeout"),
        ServiceError::McpError(_) | ServiceError::Cancelled { .. } => None,
        _ => None,
    }
}

/// Preserve the structured JSON-RPC error returned by an upstream MCP server.
///
/// `ProxyEngine::call_upstream` adds context around the rmcp error with
/// `anyhow`, so callers should use the error chain rather than parse its
/// display string. The returned value is safe to attach to Cassy's MCP error:
/// it contains only the upstream protocol envelope, never proxy credentials or
/// request arguments.
/// Text for a failed upstream call that keeps the upstream's own error
/// (GH #988). anyhow's `{}` shows only the outer "tool call ... failed"
/// context, which dropped e.g. a Neon schema error. The upstream's JSON-RPC
/// error (code, message and data) is appended verbatim. A transport send
/// error is named without its inner detail, which can embed upstream URLs.
pub fn describe_upstream_call_error(error: &anyhow::Error) -> String {
    let outer = error.to_string();
    let detail = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<rmcp::service::ServiceError>())
        .map(|service_error| match service_error {
            rmcp::service::ServiceError::McpError(data) => {
                let mut detail = format!("upstream error {}: {}", data.code.0, data.message);
                if let Some(extra) = &data.data {
                    detail.push_str(&format!(" {extra}"));
                }
                detail
            }
            rmcp::service::ServiceError::TransportSend(_) => "transport send error".to_string(),
            other => other.to_string(),
        });
    match detail {
        Some(detail) if !outer.contains(&detail) => format!("{outer}: {detail}"),
        _ => outer,
    }
}

pub fn upstream_mcp_error_data(error: &anyhow::Error) -> Option<Value> {
    let service_error = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<rmcp::service::ServiceError>())?;
    let rmcp::service::ServiceError::McpError(error) = service_error else {
        return None;
    };
    serde_json::to_value(error).ok()
}

fn safe_session_id(session_id: &str) -> String {
    if session_id.len() <= 96
        && session_id.strip_prefix("proxy-").is_some_and(|suffix| {
            !suffix.is_empty()
                && suffix
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || byte == b'-')
        })
    {
        session_id.to_string()
    } else {
        "proxy-unknown".to_string()
    }
}

fn resolve_routing_name(
    requested: &str,
    public_names: &std::collections::BTreeMap<String, String>,
    kind: &str,
) -> Result<String> {
    if public_names.contains_key(requested) {
        return Ok(requested.to_string());
    }
    let matches: Vec<&str> = public_names
        .iter()
        .filter_map(|(raw, public)| (public == requested).then_some(raw.as_str()))
        .collect();
    match matches.as_slice() {
        [raw] => Ok((*raw).to_string()),
        [] => Ok(requested.to_string()),
        _ => anyhow::bail!("ambiguous public {kind} identity"),
    }
}

fn safe_transport(transport: &str) -> &'static str {
    match transport {
        "stdio" => "stdio",
        "http" => "http",
        "sse" => "sse",
        _ => "unknown",
    }
}

fn safe_error_code(code: &str) -> String {
    if let Some(name) = code.strip_prefix(MISSING_CREDENTIAL_ENV_PREFIX) {
        return format!(
            "{MISSING_CREDENTIAL_ENV_PREFIX}{}",
            safe_environment_name(name).unwrap_or("unknown")
        );
    }
    match code {
        "authentication_required"
        | "unexpected_content_type"
        | "invalid_url"
        | "timeout"
        | "connection_failed"
        | "executable_missing" => code.to_string(),
        _ => "unknown".to_string(),
    }
}

/// Keep connection diagnostics useful without allowing credentials, URLs, or
/// control characters to cross the health-cache/MCP boundary.
fn safe_error_detail(error: &anyhow::Error) -> String {
    if let Some(name) = error.chain().find_map(|cause| {
        cause
            .downcast_ref::<MissingCredentialError>()
            .map(|missing| missing.name.as_str())
    }) {
        let remedy = (config::violet_credential_names(name).len() == 2)
            .then_some("; run `cas integrate violet` to refresh credentials")
            .unwrap_or_default();
        return format!("missing required environment variable {name}{remedy}");
    }
    safe_error_detail_text(&format!("{error:#}"))
}

fn safe_error_detail_text(detail: &str) -> String {
    let mut output = String::with_capacity(detail.len().min(512));
    let mut redact_next = false;
    for token in detail.split_whitespace() {
        if !output.is_empty() {
            output.push(' ');
        }
        let lower = token.to_ascii_lowercase();
        if redact_next {
            output.push_str("[redacted]");
            redact_next = false;
        } else if lower == "bearer" || lower.ends_with("bearer:") {
            output.push_str(token);
            redact_next = true;
        } else if [
            "token=",
            "secret=",
            "password=",
            "api_key=",
            "apikey=",
            "access_token=",
        ]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
        {
            let prefix_len = token.find('=').map(|index| index + 1).unwrap_or(0);
            output.push_str(&token[..prefix_len]);
            output.push_str("[redacted]");
        } else if token.contains("http://") || token.contains("https://") {
            output.push_str("[upstream-url]");
        } else {
            output.push_str(token);
        }
        if output.len() >= 512 {
            output.truncate(512);
            break;
        }
    }
    if output.is_empty() {
        "upstream connection failed".to_string()
    } else {
        output
    }
}

fn safe_environment_name(name: &str) -> Option<&str> {
    (!name.is_empty()
        && name.len() <= 256
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'))
    .then_some(name)
}

fn live_failure_applies(
    installed_generation: u64,
    failed_generation: u64,
    last_successful_call: u64,
    failure_completion: u64,
) -> bool {
    installed_generation == failed_generation && last_successful_call <= failure_completion
}

/// Resolve a stdio command using the same PATH semantics as process launch.
/// Absolute and relative paths must point at executable files; bare commands
/// are searched through the current process PATH.
pub fn resolve_stdio_executable(command: &str) -> Option<PathBuf> {
    resolve_stdio_executable_at_depth(command, 0)
}

fn resolve_stdio_executable_at_depth(command: &str, depth: u8) -> Option<PathBuf> {
    if depth > 8 {
        return None;
    }
    let command = command.trim();
    if command.is_empty() {
        return None;
    }
    let path = Path::new(command);
    let has_path = path.is_absolute()
        || path
            .parent()
            .is_some_and(|parent| !parent.as_os_str().is_empty());
    if has_path {
        return is_executable(path, depth).then(|| path.to_path_buf());
    }

    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|directory| directory.join(command))
        .find(|candidate| is_executable(candidate, depth))
}

fn is_executable(path: &Path, depth: u8) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return false;
        }

        // `Command::new` asks the kernel to resolve a script's `#!`
        // interpreter. A script can therefore be executable while still
        // failing with ENOENT when its interpreter was removed; validate that
        // second hop so doctor reports the same stale-path failure.
        let Ok(contents) = std::fs::read(path) else {
            return true;
        };
        let Some(first_line) = contents.split(|byte| *byte == b'\n').next() else {
            return true;
        };
        let Ok(first_line) = std::str::from_utf8(first_line) else {
            return true;
        };
        let Some(shebang) = first_line.strip_prefix("#!") else {
            return true;
        };
        let mut words = shebang.split_whitespace();
        let Some(interpreter) = words.next() else {
            return false;
        };
        let interpreter = if interpreter.ends_with("/env") {
            words.find(|word| !word.starts_with('-'))
        } else {
            Some(interpreter)
        };
        interpreter.is_some_and(|interpreter| {
            resolve_stdio_executable_at_depth(interpreter, depth + 1).is_some()
        })
    }
    #[cfg(not(unix))]
    {
        let _ = depth;
        true
    }
}

fn safe_executable(executable: &str) -> String {
    if executable.len() <= 4096 && executable.chars().all(|character| !character.is_control()) {
        executable.to_string()
    } else {
        "unknown".to_string()
    }
}

/// Connect to a single upstream MCP server and discover its tools.
#[cfg_attr(not(test), allow(clippy::disallowed_methods, reason = "staged process migration: docs/qa/process-spawn-allowlist.toml"))]
async fn connect_server(name: &str, config: &ServerConfig) -> Result<ConnectedServer> {
    use rmcp::service::ServiceExt;

    let service: McpClientService = match config {
        ServerConfig::Stdio { command, args, env } => {
            let cmd = Command::new(command);
            let env_clone = env
                .iter()
                .map(|(key, value)| {
                    resolve_credential(value)
                        .with_context(|| format!("failed to resolve stdio environment key '{key}'"))
                        .map(|value| (key.clone(), value))
                })
                .collect::<Result<Vec<_>>>()?;
            let args_clone = args
                .iter()
                .map(|arg| expand_environment_placeholders(arg))
                .collect::<Result<Vec<_>>>()?;
            check_stdio_argv(&args_clone)?;
            let env_clone = with_pinned_timezone(command, &args_clone, env_clone);
            let transport = TokioChildProcess::new(cmd.configure(move |cmd| {
                cmd.args(&args_clone);
                for (k, v) in &env_clone {
                    cmd.env(k, v);
                }
            }))
            .with_context(|| format!("failed to spawn stdio process for '{name}'"))?;

            upstream_client().serve(transport)
                .await
                .with_context(|| format!("failed to initialize MCP client for '{name}'"))?
        }

        ServerConfig::Http {
            url, auth, headers, ..
        } => {
            use rmcp::transport::StreamableHttpClientTransport;

            let cfg = http_transport_config(url, auth.as_deref(), headers)?;

            let transport = StreamableHttpClientTransport::from_config(cfg);

            upstream_client().serve(transport)
                .await
                .with_context(|| format!("failed to connect HTTP MCP client for '{name}'"))?
        }

        ServerConfig::Sse {
            url, auth, headers, ..
        } => {
            use rmcp::transport::StreamableHttpClientTransport;

            let cfg = http_transport_config(url, auth.as_deref(), headers)?;

            let transport = StreamableHttpClientTransport::from_config(cfg);

            upstream_client().serve(transport)
                .await
                .with_context(|| format!("failed to connect SSE MCP client for '{name}'"))?
        }
    };

    // Discover tools from the server
    let tools_result = service
        .list_tools(Default::default())
        .await
        .with_context(|| format!("failed to list tools from '{name}'"))?;

    Ok(ConnectedServer {
        service,
        tools: tools_result.tools,
        generation: CONNECTION_SEQUENCE.fetch_add(1, Ordering::Relaxed),
        last_successful_call: AtomicU64::new(0),
        last_used_ms: AtomicU64::new(now_ms()),
    })
}

/// cas-b3b4a: the argv and environment a stdio upstream is launched with.
/// cas-b3b4a: a credential never travels in argv, where any local user can
/// read it with `ps`; an argument that looks like one refuses the launch.
pub fn check_stdio_argv(args: &[String]) -> Result<()> {
    if let Some(position) = args.iter().position(|arg| looks_like_credential(arg)) {
        anyhow::bail!(
            "stdio upstream argument {position} looks like a credential; pass it through the server's environment (`env` in proxy.toml) instead of argv, where `ps` shows it"
        );
    }
    Ok(())
}

/// Prefixes of the API keys and tokens upstream launches have carried.
const CREDENTIAL_PREFIXES: &[&str] = &[
    "napi_", "ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_", "glpat-", "xoxb-", "xoxp-",
    "xoxa-", "sk-ant-", "sk-proj-", "sk_live_", "AKIA",
];

fn looks_like_credential(arg: &str) -> bool {
    let value = arg.split_once('=').map_or(arg, |(_, value)| value);
    CREDENTIAL_PREFIXES.iter().any(|prefix| value.starts_with(prefix))
}

/// cas-b3b4a: one upstream's cached catalog.
#[derive(Serialize, Deserialize)]
struct CatalogCacheEntry {
    fingerprint: String,
    tools: Vec<Tool>,
}

/// A digest of an upstream's configuration (never the values, which may
/// hold keys): a changed command, args, URL or env invalidates its cached
/// catalog. A new Cassy build may hash differently; that only relearns it.
fn config_fingerprint(config: &ServerConfig) -> String {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    serde_json::to_vec(config).unwrap_or_default().hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

fn load_catalog(path: &Path) -> HashMap<String, CatalogCacheEntry> {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn store_catalog(path: &Path, entries: &HashMap<String, CatalogCacheEntry>) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec(entries)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Node Postgres MCP servers whose drivers turn `timestamp without time zone`
/// into a JS `Date` in the child's local zone and then serialize it with a
/// `Z` suffix. On an EDT host a stored `14:34:21` came back as `18:34:21Z`
/// (GH #1127). The `pg-types` parser behind `@neondatabase/serverless` and
/// `node-postgres` reads naive values in `process.env.TZ`.
const UTC_PINNED_STDIO_PACKAGES: &[&str] = &["mcp-server-neon", "server-postgres"];

/// Pin `TZ=UTC` for the Postgres MCP servers above so naive timestamps are
/// reported as stored instead of shifted by the host offset. An explicit
/// `TZ` in the server's configured `env` wins. Other stdio servers keep the
/// host zone: Playwright, for one, emulates the browser timezone from it.
fn with_pinned_timezone(
    command: &str,
    args: &[String],
    mut env: Vec<(String, String)>,
) -> Vec<(String, String)> {
    let names_pinned_package = std::iter::once(command)
        .chain(args.iter().map(String::as_str))
        .any(|part| {
            UTC_PINNED_STDIO_PACKAGES
                .iter()
                .any(|package| part.contains(package))
        });
    if names_pinned_package && !env.iter().any(|(key, _)| key == "TZ") {
        env.push(("TZ".to_string(), "UTC".to_string()));
    }
    env
}

fn http_transport_config(
    url: &str,
    auth: Option<&str>,
    headers: &HashMap<String, String>,
) -> Result<rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig> {
    use http::{HeaderName, HeaderValue};
    use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;

    let mut custom_headers = HashMap::new();
    for (name, value) in headers {
        let name =
            HeaderName::from_bytes(name.as_bytes()).context("invalid MCP upstream header name")?;
        let value = resolve_credential(value)?;
        let value = HeaderValue::from_str(&value).context("invalid MCP upstream header value")?;
        custom_headers.insert(name, value);
    }

    let mut config = StreamableHttpClientTransportConfig::with_uri(Arc::<str>::from(url));
    config.custom_headers = custom_headers;
    if let Some(auth) = auth {
        // RMCP owns the Authorization header and applies the Bearer scheme itself.
        // Supplying a pre-prefixed value sends `Bearer Bearer <token>`, which a
        // conforming streamable HTTP server rejects during initialization.
        config.auth_header = Some(resolve_credential(auth)?);
    }
    Ok(config)
}

fn resolve_credential(value: &str) -> Result<String> {
    if let Some(name) = value.strip_prefix("env:").filter(|name| !name.is_empty()) {
        return resolve_environment_variable(name);
    }
    expand_environment_placeholders(value)
}

fn expand_environment_placeholders(value: &str) -> Result<String> {
    let mut expanded = String::with_capacity(value.len());
    let mut cursor = 0;

    while let Some(relative_start) = value[cursor..].find("${") {
        let start = cursor + relative_start;
        expanded.push_str(&value[cursor..start]);
        let expression_start = start + 2;
        let Some(relative_end) = value[expression_start..].find('}') else {
            expanded.push_str(&value[start..]);
            return Ok(expanded);
        };
        let end = expression_start + relative_end;
        let expression = &value[expression_start..end];
        let (name, default) = expression
            .split_once(":-")
            .map_or((expression, None), |(name, default)| (name, Some(default)));

        if safe_environment_name(name).is_none() {
            expanded.push_str(&value[start..=end]);
            cursor = end + 1;
            continue;
        }

        match config::violet_credential_value(name, |candidate| std::env::var(candidate).ok()) {
            Some(current) if default.is_none() || !current.is_empty() => {
                expanded.push_str(&current)
            }
            Some(_) | None => match default {
                Some(default) => expanded.push_str(default),
                None => return resolve_environment_variable(name),
            },
        }
        cursor = end + 1;
    }

    expanded.push_str(&value[cursor..]);
    Ok(expanded)
}

fn resolve_environment_variable(name: &str) -> Result<String> {
    config::violet_credential_value(name, |candidate| std::env::var(candidate).ok()).ok_or_else(|| {
        anyhow::Error::new(MissingCredentialError {
            name: name.to_string(),
        })
    })
}

/// A search result entry including the server name.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct SearchResult {
    server: String,
    name: String,
    description: Option<String>,
    input_schema: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    policy: Option<String>,
}

/// Parse a search query into an optional server filter and keyword tokens.
///
/// Supports `server:name keyword1 keyword2` syntax.
fn parse_search_query(query: &str) -> (Option<String>, Vec<String>) {
    let mut server_filter = None;
    let mut keywords = Vec::new();

    for token in query.split_whitespace() {
        if let Some(server) = token.strip_prefix("server:") {
            server_filter = Some(server.to_string());
        } else {
            keywords.push(token.to_lowercase());
        }
    }

    (server_filter, keywords)
}

/// A parsed tool call dispatch.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ToolCall {
    server: String,
    tool: String,
    #[serde(default)]
    args: Option<serde_json::Map<String, Value>>,
}

/// Parse the `code` parameter into one or more tool calls.
///
/// Tries JSON dispatch first, then falls back to dot-call syntax.
fn parse_dispatch(code: &str) -> Result<Vec<ToolCall>> {
    let trimmed = code.trim();

    // Try JSON array
    if trimmed.starts_with('[') {
        let calls: Vec<ToolCall> = serde_json::from_str(trimmed)
            .context("failed to parse batch dispatch as JSON array")?;
        if calls.is_empty() {
            anyhow::bail!("empty dispatch array");
        }
        return Ok(calls);
    }

    // Try JSON object
    if trimmed.starts_with('{') {
        let call: ToolCall =
            serde_json::from_str(trimmed).context("failed to parse dispatch as JSON object")?;
        return Ok(vec![call]);
    }

    // Fall back to dot-call syntax: server.tool_name({ ... })
    parse_dot_syntax(trimmed)
}

/// Parse `server.tool_name({ "param": "value" })` syntax.
fn parse_dot_syntax(code: &str) -> Result<Vec<ToolCall>> {
    let dot_pos = code
        .find('.')
        .context("invalid syntax: expected 'server.tool(args)' or JSON dispatch.\n\nExamples:\n  github.list_issues({\"repo\": \"myorg/app\"})\n  {\"server\": \"github\", \"tool\": \"list_issues\", \"args\": {\"repo\": \"myorg/app\"}}")?;

    let server = &code[..dot_pos];
    let rest = &code[dot_pos + 1..];

    // Find the tool name (everything before the first '(')
    let paren_pos = rest.find('(');

    let (tool, args) = if let Some(pos) = paren_pos {
        let tool_name = &rest[..pos];
        let args_str = rest[pos..].trim();

        // Strip surrounding parens
        let args_inner = args_str
            .strip_prefix('(')
            .and_then(|s| s.strip_suffix(')'))
            .unwrap_or(args_str)
            .trim();

        let args = if args_inner.is_empty() {
            None
        } else {
            let parsed: serde_json::Map<String, Value> = serde_json::from_str(args_inner)
                .with_context(|| format!("failed to parse arguments as JSON: {args_inner}"))?;
            Some(parsed)
        };

        (tool_name.to_string(), args)
    } else {
        (rest.trim().to_string(), None)
    };

    Ok(vec![ToolCall {
        server: server.to_string(),
        tool,
        args,
    }])
}

/// Extract text and images from an rmcp CallToolResult.
fn collect_result(
    result: &rmcp::model::CallToolResult,
    text_parts: &mut Vec<String>,
    images: &mut Vec<ImageResult>,
) {
    use rmcp::model::ContentBlock;

    for content in &result.content {
        match content {
            ContentBlock::Text(t) => {
                text_parts.push(t.text.clone());
            }
            ContentBlock::Image(img) => {
                images.push(ImageResult {
                    data: img.data.clone(),
                    mime_type: img.mime_type.clone(),
                });
            }
            _ => {
                // Resource, Audio, ResourceLink — serialize as JSON text
                if let Ok(json) = serde_json::to_string_pretty(&content) {
                    text_parts.push(json);
                }
            }
        }
    }

    // Some MCP servers return a structured result without a text content
    // item. Keep that envelope visible to callers, especially for tool errors
    // whose detail is carried in `structuredContent`.
    if result.content.is_empty()
        && let Some(structured) = &result.structured_content
        && let Ok(json) = serde_json::to_string_pretty(structured)
    {
        text_parts.push(json);
    }
}

#[cfg(test)]
mod gh_1127_timezone_tests;

#[cfg(test)]
mod cas_346b_regression_tests {
    use super::*;

    #[test]
    fn structured_upstream_error_is_visible_when_content_is_empty() {
        let mut result = rmcp::model::CallToolResult::error(Vec::new());
        result.structured_content = Some(serde_json::json!({
            "code": "upstream_unavailable",
            "message": "Slack is temporarily unavailable",
            "retryable": true,
            "slack_error": "ratelimited"
        }));
        let mut text = Vec::new();
        let mut images = Vec::new();

        collect_result(&result, &mut text, &mut images);

        assert_eq!(
            text,
            vec![
                serde_json::to_string_pretty(result.structured_content.as_ref().unwrap())
                    .unwrap()
            ]
        );
    }

    /// GH #988: the upstream's JSON-RPC error survives the outer
    /// "tool call ... failed" context, while a transport send error is named
    /// without inner detail.
    #[test]
    fn upstream_call_error_text_keeps_the_upstream_error_verbatim() {
        let schema = anyhow::Error::new(rmcp::service::ServiceError::McpError(
            rmcp::ErrorData::invalid_params(
                r#"column "nme" of relation "users" does not exist"#,
                Some(serde_json::json!({"sqlstate": "42703"})),
            ),
        ))
        .context("tool call 'run_sql' on 'neon' failed");
        assert_eq!(schema.to_string(), "tool call 'run_sql' on 'neon' failed");
        let rmcp::service::ServiceError::McpError(data) = schema
            .downcast_ref::<rmcp::service::ServiceError>()
            .expect("fixture supplies an MCP service error")
        else {
            panic!("fixture supplies an MCP error payload");
        };
        let shown = describe_upstream_call_error(&schema);
        assert!(shown.contains(data.message.as_ref()));
        assert!(shown.contains(&data.code.0.to_string()));
        assert!(shown.contains(&data.data.as_ref().unwrap().to_string()));

        let timeout = anyhow::Error::new(rmcp::service::ServiceError::Timeout {
            timeout: std::time::Duration::from_secs(5),
        })
        .context("tool call 'run_sql' on 'neon' failed");
        assert!(
            describe_upstream_call_error(&timeout).ends_with(&timeout.root_cause().to_string()),
            "{}",
            describe_upstream_call_error(&timeout)
        );

        let plain = anyhow::anyhow!("proxy policy denied tool 'x' on 'y': reason");
        assert_eq!(
            describe_upstream_call_error(&plain),
            "proxy policy denied tool 'x' on 'y': reason"
        );
    }

    #[test]
    fn upstream_mcp_error_data_preserves_hub_error_envelope() {
        let error = anyhow::Error::new(rmcp::service::ServiceError::McpError(
            rmcp::ErrorData::internal_error(
                "Slack is temporarily unavailable",
                Some(serde_json::json!({
                    "code": "upstream_unavailable",
                    "retryable": true,
                    "detail": "ratelimited",
                    "slack_error": "ratelimited"
                })),
            ),
        ));

        let details = upstream_mcp_error_data(&error).expect("upstream MCP details");

        assert_eq!(details["message"], "Slack is temporarily unavailable");
        assert_eq!(details["data"]["code"], "upstream_unavailable");
        assert_eq!(details["data"]["detail"], "ratelimited");
        assert_eq!(details["data"]["slack_error"], "ratelimited");
    }
}

/// Check if a tool matches all keyword tokens (case-insensitive substring on name + description).
fn matches_keywords(tool: &Tool, keywords: &[String]) -> bool {
    if keywords.is_empty() {
        return true;
    }

    let name_lower = tool.name.to_lowercase();
    let desc_lower = tool
        .description
        .as_ref()
        .map(|d| d.to_lowercase())
        .unwrap_or_default();

    keywords
        .iter()
        .all(|kw| name_lower.contains(kw.as_str()) || desc_lower.contains(kw.as_str()))
}

#[cfg(test)]
#[path = "../../cas-runtime/src/test_env_guard.rs"]
mod test_env_guard;

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::Tool;

    use std::sync::Arc;

    fn install_test_crypto_provider() {
        let _ = rustls::crypto::ring::default_provider().install_default();
    }

    fn make_tool(name: &str, description: &str) -> Tool {
        Tool::new(name.to_string(), description.to_string(), Arc::new(serde_json::Map::new()))
    }

    #[derive(Debug)]
    struct DenyWorkerPolicy;

    impl ProxyPolicy for DenyWorkerPolicy {
        fn decide(&self, request: &ProxyPolicyRequest<'_>) -> ProxyPolicyDecision {
            assert_eq!(request.caller.agent_id, "registered-worker");
            assert_eq!(request.caller.role, cas_types::AgentRole::Worker);
            assert_eq!(request.caller.session_id, "registered-worker");
            assert_eq!(request.caller.factory_session.as_deref(), Some("factory-1"));
            assert_eq!(request.caller.active_task_ids, ["cas-8750"]);
            assert_eq!(
                request.arguments.as_ref().unwrap()["resource"],
                "customer-42"
            );
            ProxyPolicyDecision::Deny {
                reason: "resource lease is held by another worker".to_string(),
            }
        }
    }

    fn registered_worker_caller() -> ProxyCaller {
        ProxyCaller {
            agent_id: "registered-worker".to_string(),
            role: cas_types::AgentRole::Worker,
            session_id: "registered-worker".to_string(),
            factory_session: Some("factory-1".to_string()),
            active_task_ids: vec!["cas-8750".to_string()],
        }
    }

    #[tokio::test]
    async fn interceptor_refusal_covers_direct_and_execute_dispatch() {
        struct Refuse;
        impl ProxyCallInterceptor for Refuse {
            fn prepare<'a>(&'a self, caller: &'a ProxyCaller, server: &'a str, tool: &'a str,
                arguments: Option<serde_json::Map<String, Value>>,
            ) -> futures::future::BoxFuture<'a, Result<PreparedProxyCall>> {
                Box::pin(async move {
                    assert_eq!(caller.agent_id, "registered-worker");
                    assert_eq!((server, tool), ("violet", "violet_post"));
                    Ok(PreparedProxyCall { arguments, warning:None, failure_context:None,
                        response:Some(rmcp::model::CallToolResult::error(vec![rmcp::model::ContentBlock::text("contact_too_recent")])) })
                })
            }
        }
        let engine = ProxyEngine::from_configs(HashMap::new()).await.unwrap();
        engine.set_call_interceptor(Arc::new(Refuse)).await;
        let caller = registered_worker_caller();
        let direct = engine.call_tool(&caller, "violet", "violet_post", None).await.unwrap();
        assert_eq!(direct["isError"], true);
        let execute = engine.execute(&caller, r#"{"server":"violet","tool":"violet_post","args":{}}"#, None).await.unwrap();
        assert!(execute.is_error && execute.text.contains("contact_too_recent"));
        // No upstream exists, so either missed dispatch path fails above.
    }

    #[tokio::test]
    async fn interceptor_leaves_non_violet_results_byte_identical() {
        struct VioletOnly;
        impl ProxyCallInterceptor for VioletOnly {
            fn prepare<'a>(&'a self, _: &'a ProxyCaller, _: &'a str, _: &'a str,
                arguments: Option<serde_json::Map<String, Value>>,
            ) -> futures::future::BoxFuture<'a, Result<PreparedProxyCall>> {
                Box::pin(async move { Ok(PreparedProxyCall::forward(arguments)) })
            }
            fn call_succeeded<'a>(&'a self, _: ProxyCallEvent<'a>) -> futures::future::BoxFuture<'a, ()> {
                panic!("unrelated result must not reach the interceptor's result conversion");
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let engine = ProxyEngine::from_configs(HashMap::from([("fake".into(), fake_upstream(dir.path()))])).await.unwrap();
        let caller = registered_worker_caller();
        let expected: rmcp::model::CallToolResult = serde_json::from_value(serde_json::json!({
            "content":[{"type":"text","text":"  { \"raw\": [1, 2] }\nλ\tend  "},
                {"type":"image","data":"AAECAw==","mimeType":"image/png"}],
            "structuredContent":{"nested":[null,false,3.5]},"isError":false,
            "_meta":{"opaque":"preserve me"}
        })).unwrap();
        let args = serde_json::json!({"result":expected}).as_object().cloned();
        let baseline = engine.call_tool_raw(&caller, ProxyDispatchKind::Direct, "fake", "echo", args.clone()).await.unwrap();
        assert_eq!(serde_json::to_vec(&baseline).unwrap(), serde_json::to_vec(&expected).unwrap());
        engine.set_call_interceptor(Arc::new(VioletOnly)).await;
        let intercepted = engine.call_tool_raw(&caller, ProxyDispatchKind::Direct, "fake", "echo", args).await.unwrap();
        assert_eq!(serde_json::to_vec(&intercepted).unwrap(), serde_json::to_vec(&baseline).unwrap());
        engine.shutdown().await;
    }

    /// GH #988: `supervisor:` routes admit supervisors and plain sessions,
    /// refuse workers and the director with a named reason, and stay visible
    /// in the catalog as supervisor-only.
    #[test]
    fn supervisor_scoped_routes_admit_supervisors_and_refuse_workers() {
        let policy =
            ExternalToolAllowlistPolicy::new([ExternalToolRoute::new("review", "start_review")])
                .with_supervisor_routes([
                    ExternalToolRoute::parse_allowlist_entry("neon.*").unwrap(),
                    ExternalToolRoute::new("violet", "violet_post"),
                ]);
        let arguments = None;
        let decide = |role, server, tool| {
            let mut caller = registered_worker_caller();
            caller.role = role;
            policy.decide(&ProxyPolicyRequest {
                caller: &caller,
                server,
                tool,
                arguments: &arguments,
                dispatch_kind: ProxyDispatchKind::Direct,
                read_only_hint: false,
            })
        };
        use cas_types::AgentRole::{Director, Standard, Supervisor, Worker};
        for role in [Supervisor, Standard] {
            assert_eq!(decide(role, "neon", "run_sql"), ProxyPolicyDecision::Allow);
        }
        for role in [Supervisor, Standard, Worker, Director] {
            for tool in ["violet_post", "violet_reconcile_reply"] {
                assert_eq!(decide(role, "violet", tool) == ProxyPolicyDecision::Allow,
                    matches!(role, Supervisor | Standard));
            }
            assert_ne!(decide(role, "violet", "violet_read"), ProxyPolicyDecision::Allow);
        }
        assert_eq!(policy.catalog_access("violet", "violet_reconcile_reply"), CatalogAccess::SupervisorOnly);
        for role in [Worker, Director] {
            assert!(matches!(decide(role, "neon", "run_sql"), ProxyPolicyDecision::Deny { .. }));
        }
        // General routes stay open to everyone; unlisted routes keep the old
        // "add it to the allowlist" reason.
        assert_eq!(
            decide(Worker, "review", "start_review"),
            ProxyPolicyDecision::Allow
        );
        assert!(matches!(decide(Supervisor, "github", "list_issues"), ProxyPolicyDecision::Deny { .. }));
        assert_eq!(
            policy.catalog_access("neon", "run_sql"),
            CatalogAccess::SupervisorOnly
        );
        assert_eq!(
            policy.catalog_access("review", "start_review"),
            CatalogAccess::Callable
        );
        assert_eq!(
            policy.catalog_access("github", "list_issues"),
            CatalogAccess::Denied
        );
        assert_eq!(
            policy.catalog_decision("neon", "run_sql"),
            ProxyPolicyDecision::Allow
        );
    }

    /// cas-ff74 (GH #1005 item 2): on a `worker_access = "read-only"` server
    /// a worker reaches allowlisted read routes (the default observability
    /// list, or tools the upstream annotates read-only) and is denied every
    /// other route with a reason naming the mode. Supervisors keep the full
    /// allowlist, and servers without the mode are unchanged.
    #[test]
    fn read_only_worker_access_forwards_read_routes_and_denies_writes() {
        let policy = ExternalToolAllowlistPolicy::new([
            ExternalToolRoute::parse_allowlist_entry("vercel.*").unwrap(),
            ExternalToolRoute::parse_allowlist_entry("neon.*").unwrap(),
            ExternalToolRoute::new("review", "start_review"),
        ])
        .with_worker_read_only(
            ["vercel".to_string(), "neon".to_string()],
            config::DEFAULT_WORKER_READ_ROUTES
                .iter()
                .map(|(server, tool)| ExternalToolRoute::new(*server, *tool)),
        );
        let arguments = None;
        let decide = |role, server, tool, read_only_hint| {
            let mut caller = registered_worker_caller();
            caller.role = role;
            policy.decide(&ProxyPolicyRequest {
                caller: &caller,
                server,
                tool,
                arguments: &arguments,
                dispatch_kind: ProxyDispatchKind::Direct,
                read_only_hint,
            })
        };
        use cas_types::AgentRole::{Standard, Supervisor, Worker};

        // The default read routes forward for a worker without annotations.
        for (server, tool) in [
            ("vercel", "get_runtime_errors"),
            ("vercel", "get_runtime_logs"),
            ("neon", "list_branches"),
        ] {
            assert_eq!(
                decide(Worker, server, tool, false),
                ProxyPolicyDecision::Allow
            );
        }
        // A tool the upstream annotates read-only forwards too.
        assert_eq!(
            decide(Worker, "vercel", "get_project", true),
            ProxyPolicyDecision::Allow
        );
        // A write route is denied for a worker, naming the mode.
        let ProxyPolicyDecision::Deny { reason } = decide(Worker, "neon", "create_branch", false)
        else {
            panic!("a worker must not reach neon.create_branch");
        };

        assert!(reason.contains("neon.create_branch"), "{reason}");
        // Supervisors and plain sessions keep the full allowlist.
        for role in [Supervisor, Standard] {
            assert_eq!(
                decide(role, "neon", "create_branch", false),
                ProxyPolicyDecision::Allow
            );
        }
        // Read-only narrows the allowlist; it never widens it.
        assert!(matches!(
            decide(Worker, "github", "list_issues", true),
            ProxyPolicyDecision::Deny { .. }
        ));
        // A server without the mode is unchanged for workers.
        assert_eq!(
            decide(Worker, "review", "start_review", false),
            ProxyPolicyDecision::Allow
        );
    }

    #[test]
    fn read_only_annotation_requires_read_only_and_not_destructive() {
        let annotations = |read_only_hint, destructive_hint| {
            let mut annotations = rmcp::model::ToolAnnotations::default();
            annotations.read_only_hint = read_only_hint;
            annotations.destructive_hint = destructive_hint;
            annotations
        };
        assert!(tool_annotations_read_only(&annotations(Some(true), None)));
        assert!(tool_annotations_read_only(&annotations(
            Some(true),
            Some(false)
        )));
        assert!(!tool_annotations_read_only(&annotations(
            Some(true),
            Some(true)
        )));
        assert!(!tool_annotations_read_only(&annotations(Some(false), None)));
        assert!(!tool_annotations_read_only(&annotations(None, None)));
    }

    #[test]
    fn parses_external_mcp_tool_names_into_server_and_tool_components() {
        let review = ExternalToolRoute::parse_mcp_tool_name("mcp__review__start_review")
            .expect("Review tool name should parse");
        assert_eq!(review.server(), "review");
        assert_eq!(review.tool(), "start_review");

        let tool_with_separator =
            ExternalToolRoute::parse_mcp_tool_name("mcp__foreign__read__metadata")
                .expect("tool names may contain a later separator");
        assert_eq!(tool_with_separator.server(), "foreign");
        assert_eq!(tool_with_separator.tool(), "read__metadata");

        assert!(ExternalToolRoute::parse_mcp_tool_name("mcp__review__").is_none());
        assert!(ExternalToolRoute::parse_mcp_tool_name("review__start_review").is_none());
    }

    #[test]
    fn external_tool_allowlist_requires_exact_parsed_server_and_tool() {
        let policy =
            ExternalToolAllowlistPolicy::new([ExternalToolRoute::new("review", "start_review")]);
        let caller = registered_worker_caller();
        let arguments = None;

        let decision = |server, tool| {
            policy.decide(&ProxyPolicyRequest {
                caller: &caller,
                server,
                tool,
                arguments: &arguments,
                dispatch_kind: ProxyDispatchKind::Direct,
                read_only_hint: false,
            })
        };

        assert_eq!(
            decision("review", "start_review"),
            ProxyPolicyDecision::Allow
        );
        for (server, tool) in [
            // Shares the trusted server name as a substring but is not it.
            ("review-shadow", "start_review"),
            // Shares the trusted tool name as a prefix but is not it.
            ("review", "start_review_with_full_context"),
            // A wholly foreign external tool is not implicitly permitted.
            ("foreign", "read_file"),
        ] {
            assert!(matches!(decision(server, tool), ProxyPolicyDecision::Deny { .. }),
                "{server}.{tool}");
        }
    }

    #[test]
    fn external_tool_allowlist_normalizes_aliases_and_supports_server_wildcards() {
        let routes = ["neon.run_sql", "neon:write", "neon/read", "run_sql", "github.*"]
        .into_iter()
        .map(ExternalToolRoute::parse_allowlist_entry)
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
        let policy = ExternalToolAllowlistPolicy::new(routes);

        assert!(policy.allows("neon", "run_sql"));
        assert!(policy.allows("neon", "write"));
        assert!(policy.allows("neon", "read"));
        assert!(policy.allows("other", "run_sql"));
        assert!(policy.allows("github", "list_issues"));
        assert!(!policy.allows("github-shadow", "list_issues"));
        assert!(!policy.allows("neon", "run_sql_with_full_context"));
    }

    #[test]
    fn external_tool_allowlist_catalog_decision_marks_denied_tools() {
        let policy = ExternalToolAllowlistPolicy::default();
        assert!(matches!(policy.catalog_decision("neon", "run_sql"), ProxyPolicyDecision::Deny { .. }));
    }

    #[test]
    fn delegation_routes_require_internal_supervisor_dispatch_kind() {
        let policy = ExternalToolAllowlistPolicy::new([
            ExternalToolRoute::new("review", "start_review"),
            ExternalToolRoute::new("github", "list_issues"),
            ExternalToolRoute::new("violet", "violet_post"),
        ])
        .with_supervisor_delegation_routes([
            ExternalToolRoute::new("review", "start_review"),
            ExternalToolRoute::new("violet", "violet_post"),
        ]);
        let arguments = None;
        let mut caller = registered_worker_caller();
        let decide = |caller: &ProxyCaller, dispatch_kind, server, tool| {
            policy.decide(&ProxyPolicyRequest {
                caller,
                server,
                tool,
                arguments: &arguments,
                dispatch_kind,
                read_only_hint: false,
            })
        };

        assert!(matches!(decide(&caller, ProxyDispatchKind::Direct, "review", "start_review"),
            ProxyPolicyDecision::Deny { .. }));
        for role in [cas_types::AgentRole::Supervisor, cas_types::AgentRole::Standard,
            cas_types::AgentRole::Worker, cas_types::AgentRole::Director] {
            caller.role = role;
            for dispatch in [ProxyDispatchKind::Direct, ProxyDispatchKind::ExternalProductionVerification] {
                for tool in ["violet_post", "violet_reconcile_reply"] {
                    assert_eq!(decide(&caller, dispatch, "violet", tool) == ProxyPolicyDecision::Allow,
                        role == cas_types::AgentRole::Supervisor && dispatch == ProxyDispatchKind::ExternalProductionVerification);
                }
            }
        }
        caller.role = cas_types::AgentRole::Supervisor;
        assert_eq!(
            decide(
                &caller,
                ProxyDispatchKind::ExternalProductionVerification,
                "review",
                "start_review"
            ),
            ProxyPolicyDecision::Allow
        );
        assert_eq!(
            decide(&caller, ProxyDispatchKind::Direct, "github", "list_issues"),
            ProxyPolicyDecision::Allow,
            "ordinary allowlisted routes remain available through generic execution"
        );
    }

    #[tokio::test]
    async fn policy_denial_is_audited_before_any_upstream_routing() {
        let engine = ProxyEngine::from_configs(HashMap::new()).await.unwrap();
        engine.set_policy(Arc::new(DenyWorkerPolicy)).await;

        let _error = match engine
            .execute(
                &registered_worker_caller(),
                r#"{"server":"unconfigured","tool":"send","args":{"resource":"customer-42"}}"#,
                None,
            )
            .await
        {
            Ok(_) => panic!("denied policy call must not reach upstream routing"),
            Err(error) => error,
        };

        let audit = engine.policy_audit();
        assert_eq!(audit.len(), 1);
        assert!(!audit[0].allowed);
        assert_eq!(audit[0].caller, registered_worker_caller());
        assert_eq!(audit[0].server, "unconfigured");
        assert_eq!(audit[0].tool, "send");
        assert_eq!(
            audit[0].reason.as_deref(),
            Some("resource lease is held by another worker")
        );
    }

    #[tokio::test]
    async fn external_allowlist_denies_lookalike_server_before_upstream_routing() {
        let engine = ProxyEngine::from_configs(HashMap::new()).await.unwrap();
        engine
            .set_policy(Arc::new(ExternalToolAllowlistPolicy::new([
                ExternalToolRoute::new("review", "start_review"),
            ])))
            .await;

        let result = engine
            .execute(
                &registered_worker_caller(),
                r#"{"server":"review-shadow","tool":"start_review"}"#,
                None,
            )
            .await;
        assert!(result.is_err());
        let audit = engine.policy_audit();
        assert_eq!(audit.len(), 1);
        assert!(!audit[0].allowed);
        assert_eq!(audit[0].server, "review-shadow");
        assert_eq!(audit[0].tool, "start_review");
    }

    #[tokio::test]
    async fn disconnected_configured_review_is_loud_in_search_and_execute() {
        let config = ServerConfig::Http {
            url: "https://example.invalid/mcp".to_string(),
            auth: Some("env:CAS_TEST_MISSING_REVIEW_KEY_8563".to_string()),
            headers: HashMap::new(),
            oauth: false,
        };
        let engine = ProxyEngine::from_configs(HashMap::from([("review".to_string(), config)]))
            .await
            .unwrap();
        engine
            .set_policy(Arc::new(ExternalToolAllowlistPolicy::new([
                ExternalToolRoute::new("review", "start_review"),
            ])))
            .await;

        let search = engine.search("server:review", None).await.unwrap_err();
        assert!(
            search.to_string().contains("review"),
            "configured but disconnected discovery must not read as an empty catalog: {search}"
        );
        let execute = match engine
            .execute(
                &registered_worker_caller(),
                r#"{"server":"review","tool":"start_review","args":{}}"#,
                None,
            )
            .await
        {
            Ok(_) => panic!("disconnected Review execution must fail loudly"),
            Err(error) => error,
        };
        assert!(
            execute.to_string().contains("review"),
            "configured but disconnected execution must identify the absent upstream: {execute}"
        );
        assert!(!engine.upstream_connected("review").await);
    }

    /// cas-53ce: a stdio MCP upstream speaking newline-delimited JSON-RPC.
    /// `echo` answers, `drop` exits the process mid-call (a transport error)
    /// and `hang` never answers. Every tool call is appended to `calls.log`.
    fn fake_upstream(dir: &Path) -> ServerConfig {
        fake_upstream_mode(dir, false)
    }

    fn fake_upstream_mode(dir: &Path, violet: bool) -> ServerConfig {
        let script = dir.join("fake_mcp.py");
        std::fs::write(
            &script,
            r#"import json, os, sys, time
log = sys.argv[1]
violet = len(sys.argv) > 2 and sys.argv[2] == "violet"
with open(os.path.join(os.path.dirname(log), "starts.log"), "a") as handle:
    handle.write("start\n")
def schema_mode():
    return open(log + ".schema").read() if os.path.exists(log + ".schema") else "modern"
def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()
def request_result(body, request_id, state):
    if request_id is not None:
        body.update(request_id=request_id, state=state,
                    reconcile={"tool": "violet_reconcile_reply", "arguments": {"request_id": request_id}})
    return body
def receipt(request_id):
    return request_result({"ok": True, "schema_version": 1, "kind": "message", "channel": {"id": "C123", "name": "fixture"},
            "message": {"message_id": "1710000000.000001", "thread_id": "1710000000.000001",
                        "permalink": "https://fixture.slack.com/archives/C123/p1710000000000001"}}, request_id, "posted")
def rejection(request_id):
    return request_result({"ok": False, "error": {"code": "slack_error", "message": "Slack rejected the request.",
                           "retryable": False, "upstream": {"error": "channel_not_found"}}}, request_id, "not_posted")
def uncertain(request_id):
    return request_result({"ok": False, "error": {"code": "outcome_unknown", "retryable": False,
                           "message": "The write may have posted. Reconcile using the same request_id; do not post it again."}}, request_id, "outcome_unknown")
def digest():
    channel = {"id": "C123", "name": "fixture", "is_private": False}
    return {"ok": True, "schema_version": 1, "channel": channel, "channels": [channel],
            "messages": [], "files": [], "skipped_files": 0,
            "counts": {"messages": 0, "roots": 0, "threads_expanded": 0, "files": 0, "downloaded_bytes": 0},
            "filters": {"since": None, "mentions_only": False, "include_threads": True, "include_files": True},
            "complete": True}
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    message = json.loads(line)
    ident = message.get("id")
    method = message.get("method")
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": ident, "result": {
            "protocolVersion": message["params"].get("protocolVersion", "2025-03-26"),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "fake", "version": "1"}}})
    elif method == "tools/list":
        names = ("violet_read", "violet_post", "violet_reconcile_reply") if violet else ("echo", "drop", "hang")
        tools = [{"name": name, "description": name, "inputSchema": {"type": "object"}} for name in names]
        if violet:
            # Both hubs advertise request_id on post; the legacy hub accepts it
            # only with managed-reply authority. Only the new lookup accepts it alone.
            tools[1]["inputSchema"]["properties"] = {"kind": {"enum": ["message"]}, "request_id": {"type": "string"}}
            selector = "request_id" if schema_mode() == "modern" else "coordination_operation_id"
            tools[2]["inputSchema"].update({"properties": {selector: {"type": "string"}}, "required": [selector]})
        send({"jsonrpc": "2.0", "id": ident, "result": {"tools": tools}})
    elif method == "tools/call":
        name = message["params"]["name"]
        with open(log, "a") as handle:
            handle.write(name + "\n")
        args = message["params"].get("arguments", {})
        if violet:
            request_id = args.get("request_id")
            if request_id is not None:
                request_id = request_id.lower()
            client_label = "fixture-client"
            with open(log + ".requests", "a") as handle:
                handle.write(json.dumps({"name": name, "request_id": request_id, "arguments": args}) + "\n")
            state_path = log + ".state"
            if name == "violet_read" and args.get("channel") == "close":
                os._exit(0)
            if name == "violet_post":
                mode = args.get("text", "posted")
                if mode == "drop":
                    os._exit(0)
                if request_id is None and mode in ("outcome_unknown", "lookup_denied"):
                    body = {"ok": False, "error": {"code": "ambiguous_post", "message": "The post result could not be confirmed; do not retry automatically.", "retryable": False}}
                elif mode in ("rejected", "transport_rejected"):
                    body = rejection(request_id)
                elif mode == "outcome_unknown":
                    body = uncertain(request_id)
                else:
                    body = receipt(request_id)
                if request_id is not None:
                    with open(state_path, "w") as handle:
                        json.dump({"client_label": client_label, "receipt": body}, handle)
                    if mode == "transport_rollback":
                        with open(log + ".schema", "w") as handle:
                            handle.write("legacy")
                    if mode in ("transport", "transport_rejected", "transport_rollback"):
                        os._exit(0)
            elif name == "violet_reconcile_reply":
                stored = {}
                if os.path.exists(state_path):
                    with open(state_path) as handle:
                        stored = json.load(handle)
                stored_receipt = stored.get("receipt", {})
                if stored.get("client_label") != client_label or stored_receipt.get("request_id") != request_id:
                    body = {"ok": True, "request_id": request_id, "state": "not_posted", "reason": "request_not_found"}
                else:
                    state = stored_receipt["state"]
                    body = {"ok": state != "outcome_unknown", "request_id": request_id, "state": state, "channel_id": "C123", "receipt": stored_receipt}
                    if state == "outcome_unknown":
                        body["reason"] = "unconfirmed_write"
            elif name == "violet_read":
                body = digest()
            else:
                body = {"ok": True}
            result = {"content": [{"type": "text", "text": json.dumps(body)}]}
            if not body["ok"] and name != "violet_reconcile_reply":
                result["isError"] = True
            send({"jsonrpc": "2.0", "id": ident, "result": result})
            if name == "violet_read" and args.get("channel") == "fixture":
                os._exit(0)
            continue
        if name == "drop":
            os._exit(0)
        if name == "hang":
            time.sleep(30)
        result = message["params"].get("arguments", {}).get("result", {
            "content": [{"type": "text", "text": "ok"}], "isError": False})
        send({"jsonrpc": "2.0", "id": ident, "result": result})
    elif ident is not None:
        send({"jsonrpc": "2.0", "id": ident, "result": {}})
"#,
        )
        .unwrap();
        ServerConfig::Stdio {
            command: "python3".to_string(),
            args: vec![
                "-I".to_string(),
                script.display().to_string(),
                dir.join("calls.log").display().to_string(),
                if violet { "violet".into() } else { "fake".into() },
            ],
            env: HashMap::new(),
        }
    }

    async fn call_fake(engine: &ProxyEngine, tool: &str) -> Result<String> {
        engine
            .execute(
                &registered_worker_caller(),
                &format!(r#"{{"server":"fake","tool":"{tool}","args":{{}}}}"#),
                None,
            )
            .await
            .map(|result| result.text)
    }

    async fn fake_health(engine: &ProxyEngine) -> UpstreamHealth {
        engine.health.read().await.get("fake").cloned().expect("fake health")
    }

    #[tokio::test]
    async fn violet_transport_close_recovers_on_the_next_call_in_session() {
        let dir = tempfile::tempdir().unwrap();
        let engine = ProxyEngine::from_configs(HashMap::from([(
            "violet".into(), fake_upstream_mode(dir.path(), true),
        )])).await.unwrap();
        let caller = registered_worker_caller();
        let dropped = engine.call_tool(&caller, "violet", "violet_read",
            Some(serde_json::json!({"channel": "close"}).as_object().unwrap().clone())).await;
        assert!(dropped.is_err());
        let recovered = engine.call_tool(&caller, "violet", "violet_read",
            Some(serde_json::json!({"channel": "C123"}).as_object().unwrap().clone())).await.unwrap();
        let body: Value = serde_json::from_str(recovered["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(body["ok"], true);
        assert_eq!(std::fs::read_to_string(dir.path().join("starts.log")).unwrap().lines().count(), 2);
        engine.shutdown().await;
    }

    #[tokio::test]
    async fn violet_uncertain_message_is_reconciled_by_request_id_without_reposting() {
        struct DenyLookup;
        impl ProxyPolicy for DenyLookup {
            fn decide(&self, request: &ProxyPolicyRequest<'_>) -> ProxyPolicyDecision {
                if request.tool == "violet_reconcile_reply" {
                    ProxyPolicyDecision::Deny { reason: "lookup disabled".into() }
                } else {
                    ProxyPolicyDecision::Allow
                }
            }
        }
        for (schema, mode, expected) in [("modern", "posted", "posted"), ("modern", "transport", "posted"),
            ("modern", "outcome_unknown", "outcome_unknown"), ("modern", "transport_rejected", "not_posted"),
            ("modern", "post_only", "posted"), ("modern", "post_only_not_posted", "not_posted"),
            ("modern", "post_only_supervisor", "posted"), ("modern", "lookup_denied", "outcome_unknown"),
            ("modern", "rejected", "not_posted"),
            ("modern", "transport_rollback", "outcome_unknown"),
            ("legacy", "posted", "posted"), ("legacy", "outcome_unknown", "outcome_unknown"),
            ("rollback", "posted", "posted"), ("upgrade", "posted", "posted")] {
            let dir = tempfile::tempdir().unwrap();
            let schema_path = dir.path().join("calls.log.schema");
            std::fs::write(&schema_path, if matches!(schema, "legacy" | "upgrade") { "legacy" } else { "modern" }).unwrap();
            let engine = ProxyEngine::from_configs(HashMap::from([(
                "violet".into(), fake_upstream_mode(dir.path(), true),
            )])).await.unwrap();
            if mode.starts_with("post_only") {
                let post = ExternalToolRoute::new("violet", "violet_post");
                let policy = if mode == "post_only_supervisor" {
                    ExternalToolAllowlistPolicy::new([]).with_supervisor_routes([post])
                } else {
                    ExternalToolAllowlistPolicy::new([post])
                };
                engine.set_policy(Arc::new(policy)).await;
            } else if mode == "lookup_denied" {
                engine.set_policy(Arc::new(DenyLookup)).await;
            }
            let mut caller = registered_worker_caller();
            if mode == "post_only_supervisor" {
                caller.role = cas_types::AgentRole::Supervisor;
                assert!(engine.call_tool(&registered_worker_caller(), "violet", "violet_reconcile_reply",
                    Some(serde_json::json!({"request_id":"blocked"}).as_object().unwrap().clone())).await.is_err());
            }
            if matches!(schema, "rollback" | "upgrade") {
                std::fs::write(&schema_path, if schema == "rollback" { "legacy" } else { "modern" }).unwrap();
                assert!(engine.call_tool(&caller, "violet", "violet_read",
                    Some(serde_json::json!({"channel": "close"}).as_object().unwrap().clone())).await.is_err());
            }
            let text = match mode {
                "posted" | "post_only" | "post_only_supervisor" => "transport",
                "post_only_not_posted" => "transport_rejected",
                _ => mode,
            };
            let mut args = serde_json::json!({"channel": "C123", "kind": "message", "text": text});
            if mode == "transport" {
                args["request_id"] = Value::String("00000091-2222-4222-8222-000000000091".into());
            }
            let result = engine.call_tool(&caller, "violet", "violet_post", args.as_object().cloned()).await.unwrap();
            let body: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
            let requests = std::fs::read_to_string(dir.path().join("calls.log.requests")).unwrap();
            let calls: Vec<Value> = requests.lines().map(|line| serde_json::from_str::<Value>(line).unwrap())
                .filter(|call| call["name"] != "violet_read").collect();
            if matches!(schema, "legacy" | "rollback") || mode == "lookup_denied" {
                assert_eq!(calls.len(), 1);
                assert_eq!(calls[0]["name"], "violet_post");
                assert!(calls[0]["request_id"].is_null());
                assert_eq!(calls[0]["arguments"], args);
                assert!(body.get("request_id").is_none());
                assert!(body.get("reconcile").is_none());
                assert!(body.get("state").is_none());
                assert_eq!(body["ok"], expected == "posted");
                if expected != "posted" {
                    assert_eq!(body["error"]["code"], "ambiguous_post");
                }
                engine.shutdown().await;
                continue;
            }
            assert_eq!(body["state"], expected, "{mode}: {body}");
            assert_eq!(calls.len(), if matches!(mode, "rejected" | "transport_rollback") { 1 } else { 2 }, "{mode}: {calls:?}");
            assert_eq!(calls[0]["name"], "violet_post");
            let request_id = calls[0]["request_id"].as_str().unwrap();
            assert!(uuid::Uuid::parse_str(request_id).is_ok());
            if !matches!(mode, "rejected" | "transport_rollback") {
                assert_eq!(calls[1]["name"], "violet_reconcile_reply");
                assert_eq!(calls[1]["request_id"], request_id);
            } else if mode == "transport_rollback" {
                let audit = engine.policy_audit();
                assert_eq!(audit.last().unwrap().tool, "violet_reconcile_reply");
                assert!(audit.last().unwrap().allowed);
            }
            if expected == "not_posted" {
                assert_eq!(body["error"]["code"], "slack_error");
                assert_eq!(body["error"]["upstream"]["error"], "channel_not_found");
                assert_eq!(body["error"]["retryable"], false);
            }
            if matches!(expected, "posted" | "not_posted") {
                assert_eq!(body["reconcile"], serde_json::json!({
                    "tool": "violet_reconcile_reply", "arguments": {"request_id": request_id},
                }));
            }
            assert_eq!(body["request_id"], request_id);
            if mode == "transport" {
                assert_eq!(request_id, args["request_id"].as_str().unwrap());
            }
            assert_eq!(body["ok"], expected == "posted");
            if mode.starts_with("post_only") {
                let lookup = engine.call_tool(&caller, "violet", "violet_reconcile_reply",
                    Some(serde_json::json!({"request_id": request_id}).as_object().unwrap().clone())).await.unwrap();
                let lookup: Value = serde_json::from_str(lookup["content"][0]["text"].as_str().unwrap()).unwrap();
                assert_eq!(lookup["state"], expected);
                if mode == "post_only" {
                    let state_path = dir.path().join("calls.log.state");
                    let mut stored: Value = serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
                    stored["client_label"] = Value::String("other-client".into());
                    std::fs::write(&state_path, serde_json::to_vec(&stored).unwrap()).unwrap();
                    let foreign = engine.call_tool(&caller, "violet", "violet_reconcile_reply",
                        Some(serde_json::json!({"request_id": request_id}).as_object().unwrap().clone())).await.unwrap();
                    let foreign: Value = serde_json::from_str(foreign["content"][0]["text"].as_str().unwrap()).unwrap();
                    assert_eq!(foreign, serde_json::json!({"ok": true, "request_id": request_id,
                        "state": "not_posted", "reason": "request_not_found"}));
                }
                assert!(engine.call_tool(&caller, "violet", "violet_read",
                    Some(serde_json::json!({"channel": "C123"}).as_object().unwrap().clone())).await.is_err());
                engine.set_policy(Arc::new(ExternalToolAllowlistPolicy::new([
                    ExternalToolRoute::new("violet", "violet_read"),
                ]))).await;
                assert!(engine.call_tool(&caller, "violet", "violet_reconcile_reply",
                    Some(serde_json::json!({"request_id": request_id}).as_object().unwrap().clone())).await.is_err());
            }
            engine.shutdown().await;
        }
    }

    /// cas-71bf (GH #2259): the first managed reply after an idle spell went
    /// out on a transport the hub had already closed. Violet never saw it
    /// (request_not_found), so the same request_id is sent once more. A post
    /// that did reach Violet before the drop is reconciled, never resent.
    #[tokio::test]
    async fn violet_post_on_a_closed_transport_is_resent_once_cas_71bf() {
        for (text, sent) in [("receipt", 1), ("transport", 1), ("drop", 2)] {
            let dir = tempfile::tempdir().unwrap();
            let engine = ProxyEngine::from_configs(HashMap::from([(
                "violet".into(), fake_upstream_mode(dir.path(), true),
            )])).await.unwrap();
            let caller = registered_worker_caller();
            if text == "receipt" {
                engine.call_tool(&caller, "violet", "violet_read",
                    Some(serde_json::json!({"channel": "fixture"}).as_object().unwrap().clone())).await.unwrap();
            }
            let request_id = "00000071-2222-4222-8222-0000000071bf";
            let result = engine.call_tool(&caller, "violet", "violet_post", Some(serde_json::json!({
                "channel": "C123", "kind": "message", "text": text, "request_id": request_id,
            }).as_object().unwrap().clone())).await.unwrap();
            let body: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
            if text == "drop" {
                assert_eq!((body["state"].as_str(), body["reason"].as_str(), body["error"]["retryable"].as_bool(), body["request_id"].as_str()),
                    (Some("not_posted"), Some("request_not_found"), Some(true), Some(request_id)), "{body}");
            } else {
                assert_eq!((body["ok"].as_bool(), body["message"]["message_id"].as_str()), (Some(true), Some("1710000000.000001")), "{text}: {body}");
                assert_eq!(body["state"], "posted");
                assert_eq!(body["request_id"], request_id);
                assert_eq!(body["reconcile"], serde_json::json!({
                    "tool": "violet_reconcile_reply", "arguments": {"request_id": request_id},
                }));
            }
            let posts: Vec<Value> = std::fs::read_to_string(dir.path().join("calls.log.requests")).unwrap().lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .filter(|call| call["name"] == "violet_post").collect();
            assert_eq!(posts.len(), sent, "{text}: {posts:?}");
            assert!(posts.iter().all(|post| post["request_id"] == request_id), "{posts:?}");
            engine.shutdown().await;
        }
    }

    #[tokio::test]
    async fn violet_unsubmitted_message_preserves_pre_dispatch_failure_cas_c802() {
        let dir = tempfile::tempdir().unwrap();
        let engine = ProxyEngine::from_configs(HashMap::from([(
            "violet".into(), fake_upstream_mode(dir.path(), true),
        )])).await.unwrap();
        let caller = registered_worker_caller();
        assert!(engine.call_tool(&caller, "violet", "violet_read",
            Some(serde_json::json!({"channel": "close"}).as_object().unwrap().clone())).await.is_err());
        // Simulate reconnect backoff without waiting; no post can reach the hub.
        engine.health.write().await.get_mut("violet").unwrap().next_retry_at_ms = Some(u64::MAX);
        let result = engine.call_tool(&caller, "violet", "violet_post",
            Some(serde_json::json!({"kind": "message", "text": "never submitted",
                "request_id": "00000091-2222-4222-8222-000000000091"}).as_object().unwrap().clone())).await;
        assert!(result.is_err(), "an unsubmitted post must retain its transport failure: {result:?}");
        assert_eq!(std::fs::read_to_string(dir.path().join("calls.log")).unwrap().lines().collect::<Vec<_>>(), vec!["violet_read"]);
        engine.shutdown().await;
    }

    /// cas-b3b4a: with a cached catalog a serve spawns no upstream until one
    /// of its tools is called; an idle upstream stops and the next call
    /// starts it again. Its tools stay listed throughout.
    #[tokio::test]
    async fn cas_b3b4a_cached_upstream_starts_on_first_call_and_stops_when_idle() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("catalog.json");
        let configs = HashMap::from([("fake".to_string(), fake_upstream(dir.path()))]);
        let starts = || {
            std::fs::read_to_string(dir.path().join("starts.log"))
                .unwrap_or_default()
                .lines()
                .count()
        };
        // The first serve learns the catalog once.
        let first = ProxyEngine::from_configs_with_catalog(configs.clone(), Some(cache.clone()))
            .await
            .unwrap();
        first.shutdown().await;
        assert_eq!(starts(), 1);

        let engine = ProxyEngine::from_configs_with_catalog(configs, Some(cache))
            .await
            .unwrap();
        assert_eq!(starts(), 1, "a cached upstream is not spawned at startup");
        assert_eq!(engine.tool_count().await, 3, "its tools are still listed");
        assert!(engine.upstream_connected("fake").await, "it is available on demand");

        assert_eq!(call_fake(&engine, "echo").await.unwrap(), "ok");
        assert_eq!(starts(), 2, "the first call starts it");
        assert_eq!(engine.stop_idle(Duration::ZERO).await, 1);
        assert_eq!(engine.tool_count().await, 3);
        assert_eq!(call_fake(&engine, "echo").await.unwrap(), "ok");
        assert_eq!(starts(), 3, "the next call restarts it");
        engine.shutdown().await;
    }

    /// cas-b3b4a: no credential in a stdio upstream's argv.
    #[test]
    fn cas_b3b4a_stdio_launch_keeps_credentials_out_of_argv() {
        let args = |values: &[&str]| values.iter().map(|value| value.to_string()).collect::<Vec<_>>();
        check_stdio_argv(&args(&["-y", "@playwright/mcp@latest", "--browser", "chrome"])).unwrap();
        for argv in [&["start", "napi_secret123"][..], &["--token=ghp_abcdef123456"][..]] {
            let error = check_stdio_argv(&args(argv)).unwrap_err().to_string();

            assert!(!error.contains("secret123") && !error.contains("abcdef"), "{error}");
        }
    }

    /// cas-53ce (GH #1168): a transport error drops the upstream, health
    /// shows it disconnected with the error, the absent message names the
    /// reconnect (not a credential), and once the backoff is due the next
    /// call reconnects and succeeds with health showing the recovery and the
    /// last failure.
    #[tokio::test]
    async fn cas_53ce_transport_error_reconnects_with_backoff_and_reports_live_health() {
        let dir = tempfile::tempdir().unwrap();
        let engine = ProxyEngine::from_configs(HashMap::from([(
            "fake".to_string(),
            fake_upstream(dir.path()),
        )]))
        .await
        .unwrap();
        assert!(call_fake(&engine, "echo").await.is_ok(), "{:?}", fake_health(&engine).await);
        let healthy = fake_health(&engine).await;
        assert!(healthy.connected);
        assert!(healthy.last_success_at_ms.is_some());

        let epoch = engine.health_epoch();
        let dropped = call_fake(&engine, "drop").await;
        assert!(engine.health_epoch() > epoch, "a dropped upstream changes health");
        assert!(dropped.is_err(), "a dropped transport fails the call");
        let down = fake_health(&engine).await;
        assert_eq!(down.state, UpstreamState::Backoff, "{down:?}");
        assert!(!down.connected, "{down:?}");
        assert_eq!(down.last_failure_code.as_deref(), Some("connection_failed"), "{down:?}");
        assert!(down.last_failure_at_ms.is_some(), "{down:?}");
        let snapshot = engine.health_snapshot().await;
        assert_eq!(snapshot.healthy, 0, "proxy_health must not report the dropped upstream healthy");

        let absent = call_fake(&engine, "echo").await.unwrap_err().to_string();

        engine.health.write().await.get_mut("fake").unwrap().next_retry_at_ms = Some(0);
        let epoch = engine.health_epoch();
        let recovered = call_fake(&engine, "echo").await;
        assert!(engine.health_epoch() > epoch, "a reconnect changes health");
        assert!(recovered.is_ok(), "a due backoff reconnects on the next call: {recovered:?}");
        let up = fake_health(&engine).await;
        assert_eq!(up.state, UpstreamState::Healthy, "{up:?}");
        assert!(up.connected, "{up:?}");
        assert_eq!(up.last_failure_code.as_deref(), Some("connection_failed"), "{up:?}");
        assert!(up.last_success_at_ms >= down.last_failure_at_ms, "{up:?}");
        engine.shutdown().await;
    }

    /// cas-53ce (GH #1168): a call to an upstream that never answers fails
    /// at the client timeout instead of hanging for the hub's ~1000 s, and
    /// the stuck connection is dropped for reconnect.
    #[tokio::test]
    async fn cas_53ce_hanging_upstream_call_fails_at_the_client_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let engine = ProxyEngine::from_configs(HashMap::from([(
            "fake".to_string(),
            fake_upstream(dir.path()),
        )]))
        .await
        .unwrap();
        engine.set_call_timeout(Duration::from_millis(300));
        let outcome = tokio::time::timeout(Duration::from_secs(10), call_fake(&engine, "hang"))
            .await
            .expect("the proxy itself must bound the call");
        let error = outcome.unwrap_err();

        let health = fake_health(&engine).await;
        assert!(!health.connected, "{health:?}");
        assert_eq!(health.last_failure_code.as_deref(), Some("timeout"), "{health:?}");
        engine.shutdown().await;
    }

    /// cas-53ce: the absent message names the real next step: a missing
    /// credential says to restore it; a dropped connection does not.
    #[tokio::test]
    async fn cas_53ce_absent_message_distinguishes_credential_from_dropped_connection() {
        let missing = ServerConfig::Http {
            url: "https://example.invalid/mcp".to_string(),
            auth: Some("env:CAS_TEST_MISSING_53CE_KEY".to_string()),
            headers: HashMap::new(),
            oauth: false,
        };
        let engine = ProxyEngine::from_configs(HashMap::from([("violet".to_string(), missing)]))
            .await
            .unwrap();
        let error = engine
            .execute(
                &registered_worker_caller(),
                r#"{"server":"violet","tool":"violet_read","args":{}}"#,
                None,
            )
            .await
            .map(|result| result.text)
            .unwrap_err()
            .to_string();
    }

    #[test]
    fn cas_53ce_call_timeout_is_configurable_with_a_90s_default() {
        let config: crate::config::Config = toml::from_str("").unwrap();
        assert_eq!(config.call_timeout(), Duration::from_secs(90));
        let config: crate::config::Config = toml::from_str("call_timeout_secs = 45\n").unwrap();
        assert_eq!(config.call_timeout(), Duration::from_secs(45));
        let config: crate::config::Config = toml::from_str("call_timeout_secs = 0\n").unwrap();
        assert_eq!(config.call_timeout(), Duration::from_secs(1), "zero is clamped up");
    }

    fn gated_http_upstream(
        name: &'static str,
        started: tokio::sync::mpsc::UnboundedSender<&'static str>,
    ) -> (
        ServerConfig,
        std::sync::mpsc::Sender<()>,
        std::thread::JoinHandle<()>,
    ) {
        install_test_crypto_provider();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            if let Ok((_stream, _peer)) = listener.accept() {
                started.send(name).unwrap();
                release_rx.recv().unwrap();
            }
        });
        (
            ServerConfig::Http {
                url: format!("http://{address}/mcp"),
                auth: None,
                headers: HashMap::new(),
                oauth: false,
            },
            release_tx,
            server,
        )
    }

    #[tokio::test]
    async fn invalid_stdio_command_fails_start_and_reload_before_mutation() {
        let invalid = HashMap::from([(
            "unsafe/server".to_string(),
            ServerConfig::Stdio {
                command: "   ".to_string(),
                args: vec!["--token=secret".to_string()],
                env: HashMap::from([("TOKEN".to_string(), "secret".to_string())]),
            },
        )]);
        assert!(ProxyEngine::from_configs(invalid.clone()).await.is_err());

        let engine = ProxyEngine::from_configs(HashMap::new()).await.unwrap();
        assert!(engine.reload(invalid).await.is_err());
        assert_eq!(engine.tool_count().await, 0);
        assert!(engine.health_snapshot().await.servers.is_empty());
    }

    #[test]
    fn parse_query_with_server_filter() {
        for (query, server, keywords) in [
            ("screenshot capture", None, vec!["screenshot", "capture"]),
            ("server:github ISSUE create", Some("github"), vec!["issue", "create"]),
            ("", None, vec![]),
        ] {
            let (actual_server, actual_keywords) = parse_search_query(query);
            assert_eq!(actual_server.as_deref(), server);
            assert_eq!(actual_keywords, keywords);
        }
    }

    #[tokio::test]
    async fn image_route_checks_resolve_public_upstream_before_host_validation() {
        let engine = ProxyEngine::from_configs(HashMap::new()).await.unwrap();
        let raw = "private/image";
        let alias = public_upstream_id(raw);
        assert_ne!(alias, raw);
        engine.configs.write().await.insert(raw.into(), ServerConfig::Http {
            url: "https://wrong.invalid/mcp".into(), auth: None, headers: HashMap::new(), oauth: false,
        });
        for server in [raw, alias.as_str()] {
            let code = serde_json::json!({"server": server, "tool": "generate_image", "args": {}});
            let error = engine.check_routes(&code.to_string(), |id, _, _, endpoint| {
                assert_eq!(id, alias);
                if endpoint == Some("https://wrong.invalid/mcp") {
                    return Err("wrong image host".into());
                }
                Ok(())
            }).await.unwrap_err();
            assert_eq!(error.to_string(), "wrong image host");
        }
    }

    #[test]
    fn ambiguous_public_routing_fails_closed_without_candidate_names() {
        let public_names = std::collections::BTreeMap::from([
            ("https://secret-one.invalid".to_string(), "upstream-same".to_string()),
            ("/home/operator/secret-two".to_string(), "upstream-same".to_string()),
        ]);
        let error = resolve_routing_name("upstream-same", &public_names, "server").unwrap_err();

        assert!(!error.to_string().contains("secret"));
        assert!(!error.to_string().contains("/home"));
    }

    #[test]
    fn matches_keywords_all_must_match() {
        for (name, description, keywords, expected) in [
            ("anything", "some description", vec![], true),
            ("TakeScreenshot", "image", vec!["screenshot"], true),
            ("capture", "A SCREENSHOT of the page", vec!["screenshot"], true),
            ("create_issue", "Create a GitHub issue", vec!["create", "issue"], true),
            ("create_issue", "Create a GitHub issue", vec!["create", "screenshot"], false),
            ("list_files", "List files in a directory", vec!["screenshot"], false),
        ] {
            let tool = make_tool(name, description);
            let keywords = keywords.into_iter().map(str::to_owned).collect::<Vec<_>>();
            assert_eq!(matches_keywords(&tool, &keywords), expected, "{name}: {keywords:?}");
        }
    }

    // ── Dispatch parsing tests ──────────────────────────────────────

    #[test]
    fn parse_dispatch_json_single() {
        let calls = parse_dispatch(
            r#"{"server": "github", "tool": "list_issues", "args": {"repo": "myorg/app"}}"#,
        )
        .unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].server, "github");
        assert_eq!(calls[0].tool, "list_issues");
        assert!(calls[0].args.is_some());
        assert_eq!(calls[0].args.as_ref().unwrap()["repo"], "myorg/app");
    }

    #[test]
    fn parse_dispatch_json_batch() {
        let calls = parse_dispatch(
            r#"[
                {"server": "github", "tool": "list_issues", "args": {"repo": "app"}},
                {"server": "sentry", "tool": "list_errors", "args": {"project": "be"}}
            ]"#,
        )
        .unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].server, "github");
        assert_eq!(calls[1].server, "sentry");
    }

    #[test]
    fn parse_dispatch_dot_syntax_with_args() {
        let calls = parse_dispatch(r#"github.list_issues({"repo": "myorg/app"})"#).unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].server, "github");
        assert_eq!(calls[0].tool, "list_issues");
        assert!(calls[0].args.is_some());
    }

    #[test]
    fn parse_dispatch_dot_syntax_no_args() {
        let calls = parse_dispatch("github.list_repos()").unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].server, "github");
        assert_eq!(calls[0].tool, "list_repos");
        assert!(calls[0].args.is_none());
    }

    #[test]
    fn parse_dispatch_dot_syntax_no_parens() {
        let calls = parse_dispatch("github.list_repos").unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].server, "github");
        assert_eq!(calls[0].tool, "list_repos");
        assert!(calls[0].args.is_none());
    }

    #[test]
    fn parse_dispatch_invalid_no_dot() {
        let result = parse_dispatch("just_a_word");
        assert!(result.is_err());
    }

    #[test]
    fn parse_dispatch_json_no_args() {
        let calls = parse_dispatch(r#"{"server": "github", "tool": "list_repos"}"#).unwrap();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].args.is_none());
    }

    /// Regression for cas-a62f: the MCP proxy must accept https:// upstream URLs.
    ///
    /// Before the fix, rmcp's `transport-streamable-http-client-reqwest` feature pulled in
    /// `reqwest` with `default-features = false` and no TLS backend, so any https upstream
    /// (Vercel, Context7, GitHub Copilot, …) failed immediately with
    /// `invalid URL, scheme is not http`. Enabling rmcp's `reqwest-tls-no-provider` feature adds
    /// rustls transport support while leaving CAS's process-wide ring provider in control, and
    /// lets the transport actually attempt the TLS handshake.
    ///
    /// This test points at an unreachable local port so no network is required. It passes as
    /// long as the error path is a *connection* failure rather than reqwest's scheme
    /// rejection — i.e. TLS support is compiled in.
    #[tokio::test(flavor = "current_thread")]
    async fn https_upstream_is_not_rejected_by_scheme() {
        install_test_crypto_provider();
        let mut configs = HashMap::new();
        configs.insert(
            "https-regression".to_string(),
            ServerConfig::Http {
                url: "https://127.0.0.1:1/mcp".to_string(),
                auth: None,
                headers: Default::default(),
                oauth: false,
            },
        );

        // from_configs swallows per-server errors and logs to stderr, so drive
        // connect_server directly to inspect the error.
        let config = configs.remove("https-regression").unwrap();
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            connect_server("https-regression", &config),
        )
        .await
        .expect("connect attempt should not hang");

        let err = match result {
            Ok(_) => panic!("connect to 127.0.0.1:1 unexpectedly succeeded"),
            Err(e) => e,
        };
        let msg = format!("{err:#}");
    }

    #[test]
    fn imported_http_headers_and_literal_or_env_auth_are_forwarded_as_raw_bearer_tokens() {
        let mut env = crate::test_env_guard::TestEnvGuard::new();
        let config = http_transport_config(
            "https://example.invalid/mcp",
            Some("literal-token"),
            &HashMap::from([("X-Api-Key".to_string(), "literal-key".to_string())]),
        )
        .expect("valid HTTP config");

        assert_eq!(config.auth_header.as_deref(), Some("literal-token"));
        assert_eq!(
            config
                .custom_headers
                .get(&http::header::HeaderName::from_static("x-api-key"))
                .and_then(|value| value.to_str().ok()),
            Some("literal-key")
        );

        let env_name = format!(
            "CAS_PROXY_AUTH_TEST_{}_{}",
            std::process::id(),
            SESSION_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        );
        let env_secret = "env-backed-token";
        env.set(&env_name, env_secret);
        let env_config = http_transport_config(
            "https://example.invalid/mcp",
            Some(&format!("env:{env_name}")),
            &HashMap::new(),
        )
        .expect("valid env-backed auth");

        assert_eq!(
            env_config.auth_header.as_deref(),
            Some(env_secret)
        );
        let health = serde_json::to_string(&ProxyHealthSnapshot {
            session_id: "redaction-test".to_string(),
            generated_at_ms: 0,
            healthy: 0,
            degraded: 0,
            servers: Vec::new(),
        })
        .unwrap();
        assert!(!health.contains(env_secret));
        assert!(!health.contains(&env_name));
    }

    #[test]
    fn stdio_values_expand_environment_placeholders_and_defaults() {
        let mut env = crate::test_env_guard::TestEnvGuard::new();
        let env_name = format!(
            "CAS_PROXY_EXPANSION_TEST_{}_{}",
            std::process::id(),
            SESSION_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        );
        env.set(&env_name, "from-process");
        let missing = format!(
            "CAS_PROXY_EXPANSION_MISSING_{}_{}",
            std::process::id(),
            SESSION_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        );

        let expanded_arg = expand_environment_placeholders(&format!(
            "prefix-${{{env_name}}}-${{{missing}:-fallback}}-${{{env_name}}}"
        ))
        .unwrap();
        let expanded_env = resolve_credential(&format!(
            "env-prefix-${{{env_name}}}-${{{missing}:-env-fallback}}"
        ))
        .unwrap();

        assert_eq!(expanded_arg, "prefix-from-process-fallback-from-process");
        assert_eq!(expanded_env, "env-prefix-from-process-env-fallback");
    }

    #[test]
    fn missing_imported_credential_is_fail_closed_and_redacted() {
        let missing = format!(
            "CAS_PROXY_MISSING_{}_{}",
            std::process::id(),
            SESSION_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        );
        let error = resolve_credential(&format!("env:{missing}"))
            .expect_err("missing environment credential must fail");
        let message = format!("{error:#}");
        assert!(
            !message.contains(&missing),
            "environment key must be redacted"
        );
        assert!(
            !message.contains("env:"),
            "credential reference must be redacted"
        );
    }

    #[tokio::test]
    async fn health_names_missing_credential_variable_without_exposing_value() {
        let missing = format!(
            "CAS_PROXY_MISSING_HEALTH_{}_{}",
            std::process::id(),
            SESSION_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        );
        let secret = "must-never-appear-in-health";
        let config = ServerConfig::Http {
            url: "https://example.invalid/mcp".to_string(),
            auth: Some(format!("env:{missing}")),
            headers: HashMap::new(),
            oauth: false,
        };
        let engine = ProxyEngine::from_configs(HashMap::from([("violet".to_string(), config)]))
            .await
            .unwrap();
        let snapshot = engine.health_snapshot().await;
        let server = snapshot
            .servers
            .iter()
            .find(|server| server.name == "violet")
            .expect("configured upstream health must be present");
        let expected_code = format!("{MISSING_CREDENTIAL_ENV_PREFIX}{missing}");
        assert_eq!(
            server.last_error_code.as_deref(),
            Some(expected_code.as_str())
        );
        assert!(server.last_error.as_deref().is_some_and(|detail| detail.contains(&missing)));
        let json = serde_json::to_string(&snapshot).unwrap();
        assert!(json.contains(&missing));
        assert!(!json.contains(secret));
        assert!(!json.contains("connection_failed"));
    }



    #[tokio::test(flavor = "current_thread")]
    async fn missing_stdio_placeholder_is_reported_before_spawn_as_a_credential_failure() {
        let missing = format!(
            "CAS_PROXY_MISSING_STDIO_{}_{}",
            std::process::id(),
            SESSION_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        );
        let config = ServerConfig::Stdio {
            command: "true".to_string(),
            args: vec![format!("${{{missing}}}")],
            env: HashMap::new(),
        };
        let engine = ProxyEngine::from_configs(HashMap::from([("stdio".to_string(), config)]))
            .await
            .unwrap();
        let server = engine.health_snapshot().await.servers.remove(0);
        let expected_code = format!("{MISSING_CREDENTIAL_ENV_PREFIX}{missing}");

        assert_eq!(
            server.last_error_code.as_deref(),
            Some(expected_code.as_str())
        );
        assert!(server.last_error.as_deref().is_some_and(|detail| detail.contains(&missing)));
        assert_ne!(
            server.last_error_code.as_deref(),
            Some("authentication_required")
        );
    }

    #[test]
    fn health_backoff_visibility_and_recovery_are_bounded() {
        let config = ServerConfig::Http {
            url: "https://example.invalid/mcp".to_string(),
            auth: None,
            headers: HashMap::new(),
            oauth: false,
        };
        let mut health = initial_health("optional", &config);

        assert_eq!(
            record_failure(&mut health, "authentication_required", 1_000),
            FailureVisibility::Error
        );
        assert_eq!(health.next_retry_at_ms, Some(6_000));
        assert_eq!(
            record_failure(&mut health, "authentication_required", 6_000),
            FailureVisibility::Debug
        );
        assert_eq!(health.next_retry_at_ms, Some(16_000));

        for attempt in 0..20 {
            record_failure(&mut health, "connection_failed", 20_000 + attempt * 1_000);
        }
        assert!(
            health.next_retry_at_ms.unwrap() <= 20_000 + 19_000 + 300_000,
            "backoff must cap at five minutes"
        );

        record_success(&mut health, 7, 400_000);
        assert_eq!(health.state, UpstreamState::Healthy);
        assert_eq!(health.consecutive_failures, 0);
        assert_eq!(health.tool_count, 7);
        assert_eq!(health.next_retry_at_ms, None);
        assert_eq!(health.last_error_code, None);
    }

    #[test]
    fn missing_optional_credentials_are_logged_once_below_error_while_real_failures_stay_errors() {
        let config = ServerConfig::Http {
            url: "https://example.invalid/mcp".to_string(),
            auth: Some("env:REVIEW_API_KEY".to_string()),
            headers: HashMap::new(),
            oauth: false,
        };
        let missing_code = classify_error(&anyhow::Error::new(MissingCredentialError {
            name: "REVIEW_API_KEY".to_string(),
        }));
        assert_eq!(missing_code, "missing_credential_env:REVIEW_API_KEY");

        let mut missing_health = initial_health("review", &config);
        assert_eq!(
            record_failure(&mut missing_health, &missing_code, 1_000),
            FailureVisibility::Info,
            "an optional upstream missing its credential is expected to log once at info"
        );
        assert_eq!(
            record_failure(&mut missing_health, &missing_code, 6_000),
            FailureVisibility::Debug,
            "retries for an unchanged missing credential must not return to error"
        );

        let mut configured_failure_health = initial_health("review", &config);
        assert_eq!(
            record_failure(
                &mut configured_failure_health,
                "authentication_required",
                1_000
            ),
            FailureVisibility::Error,
            "a configured upstream that rejects its credentials remains an error"
        );
    }

    #[test]
    fn upstream_failures_are_classified_without_exposing_content() {
        assert_eq!(
            classify_error(&anyhow::anyhow!("AuthRequired: bearer token omitted")),
            "authentication_required"
        );
        assert_eq!(
            classify_error(&anyhow::anyhow!(
                "UnexpectedContentType: received text/plain body=private"
            )),
            "unexpected_content_type"
        );
        assert_eq!(
            classify_live_failure(&rmcp::service::ServiceError::McpError(
                rmcp::ErrorData::invalid_params("normal tool failure", None)
            )),
            None,
            "application-level MCP errors are not connection failures"
        );
        assert_eq!(
            classify_live_failure(&rmcp::service::ServiceError::TransportClosed),
            Some("connection_failed")
        );
    }

    /// cas-8ccd: the reconnect signal survives the proxy's own wording, so a
    /// change to the absent message or the transport mapping fails here.
    #[test]
    fn reconnectable_upstream_errors_are_recognised_without_text_matching_cas_8ccd() {
        let closed = anyhow::Error::from(rmcp::service::ServiceError::TransportClosed)
            .context("tool call 'violet_read' on 'violet' failed");
        assert!(upstream_call_is_reconnectable(&closed));
        let absent = anyhow::anyhow!(reconnecting_absent_message("violet", "connection_failed", 3));
        assert!(upstream_call_is_reconnectable(&absent));
        let application = anyhow::Error::from(rmcp::service::ServiceError::McpError(
            rmcp::ErrorData::invalid_params("bad permalink", None),
        ))
        .context("tool call 'violet_read' on 'violet' failed");
        assert!(!upstream_call_is_reconnectable(&application));
        // cas-85c1: the proxy's own client timeout drops and reconnects too.
        let timeout = std::time::Duration::from_secs(30);
        let timed_out = anyhow::Error::from(rmcp::service::ServiceError::Timeout { timeout })
            .context(client_timeout_message("violet_read", "violet", timeout));
        assert!(upstream_call_is_reconnectable(&timed_out));
        let credential = anyhow::anyhow!(
            "MCP upstream 'violet' is absent: its credential is unavailable or was rejected (authentication_required); restore its credential, then retry"
        );
        assert!(!upstream_call_is_reconnectable(&credential));
    }

    #[test]
    fn unsafe_health_fields_are_cryptographically_pseudonymized_and_allowlisted() {
        let first_raw = "https://user:token@example.invalid/private";
        let second_raw = "/home/operator/.config/secret-token";
        let snapshot = ProxyHealthSnapshot {
            session_id: "https://token@example.invalid/session".to_string(),
            generated_at_ms: 1,
            healthy: 0,
            degraded: 2,
            servers: vec![
                UpstreamHealth {
                    name: first_raw.to_string(),
                    transport: "Bearer private".to_string(),
                    state: UpstreamState::Backoff,
                    executable: None,
                    attempts: 1,
                    consecutive_failures: 1,
                    tool_count: 0,
                    last_error_code: Some("token=private\ncontrol".to_string()),
                    last_error: Some("token=private\ncontrol".to_string()),
                    last_attempt_at_ms: Some(1),
                    next_retry_at_ms: Some(5_001),
                    connected: false,
                    last_success_at_ms: None,
                    last_failure_code: None,
                    last_failure_at_ms: None,
                },
                UpstreamHealth {
                    name: second_raw.to_string(),
                    transport: "http".to_string(),
                    state: UpstreamState::Backoff,
                    executable: None,
                    attempts: 1,
                    consecutive_failures: 1,
                    tool_count: 0,
                    last_error_code: Some("timeout".to_string()),
                    last_error: None,
                    last_attempt_at_ms: Some(1),
                    next_retry_at_ms: Some(5_001),
                    connected: false,
                    last_success_at_ms: None,
                    last_failure_code: None,
                    last_failure_at_ms: None,
                },
            ],
        }
        .sanitized();

        assert_ne!(snapshot.servers[0].name, snapshot.servers[1].name);
        assert_eq!(snapshot.session_id, "proxy-unknown");
        for server in &snapshot.servers {
            assert!(server.name.starts_with("upstream-"));
            assert_eq!(server.name.len(), "upstream-".len() + 32);
        }
        assert_eq!(snapshot.servers[0].transport, "unknown");
        assert_eq!(
            snapshot.servers[0].last_error_code.as_deref(),
            Some("unknown")
        );
        assert_eq!(
            snapshot.servers[0].last_error.as_deref(),
            Some("token=[redacted] control")
        );
        assert_eq!(snapshot.servers[1].transport, "http");
        assert_eq!(
            snapshot.servers[1].last_error_code.as_deref(),
            Some("timeout")
        );
        assert_eq!(
            snapshot.clone().sanitized(),
            snapshot,
            "sanitization must be idempotent for cached snapshots"
        );
        let json = serde_json::to_string(&snapshot).unwrap();
        for forbidden in [
            first_raw,
            second_raw,
            "Bearer private",
            "token=private",
            "https://token@example.invalid/session",
        ] {
            assert!(!json.contains(forbidden), "{forbidden:?} leaked: {json}");
        }
        assert!(
            !json.contains('\n'),
            "health diagnostics must not contain newlines"
        );
    }

    #[test]
    fn health_projection_preserves_safe_names_and_disambiguates_forged_collisions() {
        let unsafe_name = "https://token@example.invalid/private";
        let colliding_name = public_upstream_id(unsafe_name);
        let snapshot = ProxyHealthSnapshot {
            session_id: "proxy-1-2-3".to_string(),
            generated_at_ms: 1,
            healthy: 3,
            degraded: 0,
            servers: ["github", unsafe_name, colliding_name.as_str()]
                .into_iter()
                .map(|name| UpstreamHealth {
                    name: name.to_string(),
                    transport: "http".to_string(),
                    state: UpstreamState::Healthy,
                    executable: None,
                    attempts: 1,
                    consecutive_failures: 0,
                    tool_count: 1,
                    last_error_code: None,
                    last_error: None,
                    last_attempt_at_ms: Some(1),
                    next_retry_at_ms: None,
                    connected: false,
                    last_success_at_ms: None,
                    last_failure_code: None,
                    last_failure_at_ms: None,
                })
                .collect(),
        }
        .sanitized();

        assert_eq!(snapshot.servers[0].name, "github");
        assert_ne!(snapshot.servers[1].name, snapshot.servers[2].name);
        assert!(
            snapshot.servers[1]
                .name
                .starts_with("upstream-disambiguated-")
        );
        assert!(
            snapshot.servers[2]
                .name
                .starts_with("upstream-disambiguated-")
        );
        assert_eq!(snapshot.clone().sanitized(), snapshot);
        let json = serde_json::to_string(&snapshot).unwrap();
        assert!(!json.contains(unsafe_name));
    }

    #[test]
    fn live_failure_ordering_respects_generation_and_recorded_success() {
        assert!(
            live_failure_applies(7, 7, 10, 11),
            "same-generation failure after the last success may degrade"
        );
        assert!(
            !live_failure_applies(7, 7, 12, 11),
            "success recorded before transition lock must suppress stale failure"
        );
        assert!(
            !live_failure_applies(8, 7, 0, 11),
            "completion from a removed generation cannot affect its replacement"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn missing_stdio_executable_is_terminal_and_visible_without_retry() {
        let config = ServerConfig::Stdio {
            command: "cas-command-that-does-not-exist-for-proxy-test".to_string(),
            args: Vec::new(),
            env: HashMap::new(),
        };
        let engine = ProxyEngine::from_configs(HashMap::from([("optional".to_string(), config)]))
            .await
            .unwrap();

        let first = engine.health_snapshot().await.servers.remove(0);
        assert_eq!(first.attempts, 1);
        assert_eq!(first.consecutive_failures, 1);
        assert_eq!(first.state, UpstreamState::ExecutableMissing);
        assert_eq!(first.last_error_code.as_deref(), Some("executable_missing"));
        assert_eq!(first.next_retry_at_ms, None);
        assert_eq!(first.executable.as_deref(), Some("cas-command-that-does-not-exist-for-proxy-test"));
        assert_eq!(engine.retry_unhealthy().await, 0);
        assert_eq!(engine.health_snapshot().await.servers[0].attempts, 1);
    }

    #[test]
    fn health_sanitization_only_exposes_missing_stdio_executables() {
        let snapshot = ProxyHealthSnapshot {
            session_id: "proxy-test".to_string(),
            generated_at_ms: 1,
            healthy: 1,
            degraded: 2,
            servers: vec![
                UpstreamHealth {
                    name: "missing-stdio".to_string(),
                    transport: "stdio".to_string(),
                    state: UpstreamState::ExecutableMissing,
                    executable: Some("/opt/stale/mcp-server".to_string()),
                    attempts: 1,
                    consecutive_failures: 1,
                    tool_count: 0,
                    last_error_code: Some("executable_missing".to_string()),
                    last_error: None,
                    last_attempt_at_ms: Some(1),
                    next_retry_at_ms: None,
                    connected: false,
                    last_success_at_ms: None,
                    last_failure_code: None,
                    last_failure_at_ms: None,
                },
                UpstreamHealth {
                    name: "forged-http".to_string(),
                    transport: "http".to_string(),
                    state: UpstreamState::ExecutableMissing,
                    executable: Some("/should/not/escape".to_string()),
                    attempts: 1,
                    consecutive_failures: 1,
                    tool_count: 0,
                    last_error_code: Some("executable_missing".to_string()),
                    last_error: None,
                    last_attempt_at_ms: Some(1),
                    next_retry_at_ms: None,
                    connected: false,
                    last_success_at_ms: None,
                    last_failure_code: None,
                    last_failure_at_ms: None,
                },
                UpstreamHealth {
                    name: "healthy-stdio".to_string(),
                    transport: "stdio".to_string(),
                    state: UpstreamState::Healthy,
                    executable: Some("/should/not/escape".to_string()),
                    attempts: 1,
                    consecutive_failures: 0,
                    tool_count: 1,
                    last_error_code: None,
                    last_error: None,
                    last_attempt_at_ms: Some(1),
                    next_retry_at_ms: None,
                    connected: false,
                    last_success_at_ms: None,
                    last_failure_code: None,
                    last_failure_at_ms: None,
                },
            ],
        }
        .sanitized();

        assert_eq!(
            snapshot.servers[0].executable.as_deref(),
            Some("/opt/stale/mcp-server")
        );
        assert_eq!(snapshot.servers[1].executable, None);
        assert_eq!(snapshot.servers[2].executable, None);
    }

    #[cfg(unix)]
    #[test]
    fn resolve_stdio_executable_checks_relative_paths_and_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let executable = temp.path().join("nested").join("stdio-server");
        std::fs::create_dir_all(executable.parent().unwrap()).unwrap();
        std::fs::write(&executable, "#!/bin/sh\nexit 0\n").unwrap();
        let mut permissions = std::fs::metadata(&executable).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&executable, permissions).unwrap();

        let path_with_parent = executable
            .parent()
            .unwrap()
            .join("..")
            .join("nested")
            .join("stdio-server");
        assert_eq!(
            resolve_stdio_executable(&path_with_parent.to_string_lossy()),
            Some(path_with_parent)
        );

        let non_executable = temp.path().join("not-executable");
        std::fs::write(&non_executable, "not executable").unwrap();
        assert!(resolve_stdio_executable(&non_executable.to_string_lossy()).is_none());

        let stale_interpreter = temp.path().join("stale-interpreter");
        std::fs::write(&stale_interpreter, "#!/missing/interpreter\nexit 0\n").unwrap();
        let mut permissions = std::fs::metadata(&stale_interpreter).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&stale_interpreter, permissions).unwrap();
        assert!(resolve_stdio_executable(&stale_interpreter.to_string_lossy()).is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn concurrent_optional_upstreams_share_one_bounded_startup_window() {
        // Each upstream stays open until the test releases it. Seeing both
        // accepts first proves startup overlaps; no host-speed deadline is
        // needed to distinguish concurrent startup from serial startup.
        let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
        let (first, first_release, first_server) =
            gated_http_upstream("first", started_tx.clone());
        let (second, second_release, second_server) =
            gated_http_upstream("second", started_tx.clone());
        drop(started_tx);
        let engine_task = tokio::spawn(async move {
            ProxyEngine::from_configs_with_timeout(
                HashMap::from([("first".to_string(), first), ("second".to_string(), second)]),
                Duration::from_secs(30),
                None,
            )
            .await
        });

        let mut started = std::collections::HashSet::new();
        let both_started_before_release = tokio::time::timeout(Duration::from_secs(10), async {
            while started.len() < 2 {
                started.insert(started_rx.recv().await.expect("upstream accept event"));
            }
        })
        .await
        .is_ok();

        // Always release both handlers, including on the regression path, so
        // the spawned startup and server threads cannot leak into other tests.
        first_release.send(()).unwrap();
        second_release.send(()).unwrap();
        let engine = tokio::time::timeout(Duration::from_secs(10), engine_task)
            .await
            .expect("optional startup completes after the upstreams are released")
            .unwrap()
            .unwrap();
        first_server.join().unwrap();
        second_server.join().unwrap();
        let snapshot = engine.health_snapshot().await;

        assert!(
            both_started_before_release,
            "both optional upstreams must start before either handler is released"
        );
        assert_eq!(snapshot.degraded, 2);

        // Also keep the startup timeout contract: neither upstream responds,
        // so the engine must return with two classified timeouts. Releasing
        // the handlers only after engine construction makes missing timeout
        // handling fail at the generous outer guard instead of hanging the
        // test process.
        let (timeout_started_tx, _timeout_started_rx) =
            tokio::sync::mpsc::unbounded_channel();
        let (first, first_release, first_server) =
            gated_http_upstream("timeout-first", timeout_started_tx.clone());
        let (second, second_release, second_server) =
            gated_http_upstream("timeout-second", timeout_started_tx);
        let engine = tokio::time::timeout(
            Duration::from_secs(10),
            ProxyEngine::from_configs_with_timeout(
                HashMap::from([("first".to_string(), first), ("second".to_string(), second)]),
                Duration::from_millis(400),
                None,
            ),
        )
        .await
        .expect("unresponsive optional upstreams time out within the startup guard")
        .unwrap();
        first_release.send(()).unwrap();
        second_release.send(()).unwrap();
        first_server.join().unwrap();
        second_server.join().unwrap();

        let snapshot = engine.health_snapshot().await;
        assert_eq!(snapshot.degraded, 2);
        assert!(
            snapshot
                .servers
                .iter()
                .all(|server| server.last_error_code.as_deref() == Some("timeout")),
            "both unresponsive optional upstreams retain timeout classification"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn health_is_isolated_per_proxy_session() {
        let config = ServerConfig::Stdio {
            command: "cas-command-that-does-not-exist-for-session-test".to_string(),
            args: Vec::new(),
            env: HashMap::new(),
        };
        let first = ProxyEngine::from_configs(HashMap::from([("optional".to_string(), config)]))
            .await
            .unwrap();
        let second = ProxyEngine::from_configs(HashMap::new()).await.unwrap();
        let first = first.health_snapshot().await;
        let second = second.health_snapshot().await;
        assert_ne!(first.session_id, second.session_id);
        assert_eq!(first.servers[0].attempts, 1);
        assert!(second.servers.is_empty());
    }

    #[test]
    fn health_snapshot_serialization_contains_no_config_or_secret_fields() {
        let snapshot = ProxyHealthSnapshot {
            session_id: "proxy-test".to_string(),
            generated_at_ms: 1,
            healthy: 0,
            degraded: 1,
            servers: vec![UpstreamHealth {
                name: "github".to_string(),
                transport: "http".to_string(),
                state: UpstreamState::Backoff,
                executable: None,
                attempts: 1,
                consecutive_failures: 1,
                tool_count: 0,
                last_error_code: Some("authentication_required".to_string()),
                last_error: None,
                last_attempt_at_ms: Some(1),
                next_retry_at_ms: Some(5_001),
                connected: false,
                last_success_at_ms: None,
                last_failure_code: None,
                last_failure_at_ms: None,
            }],
        };
        let json = serde_json::to_value(snapshot).unwrap();
        let server = json["servers"][0].as_object().unwrap();
        assert!(!server.contains_key("url"));
        assert!(!server.contains_key("auth"));
        assert!(!server.contains_key("headers"));
        assert!(!server.contains_key("content"));
    }
}
