//! MCP Server implementation for Cassy

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use rmcp::ErrorData as McpError;
use rmcp::model::{CallToolResult, ContentBlock, ErrorCode};
use rmcp::service::Peer;
use rmcp::service::RoleServer;

use crate::config::Config;
use crate::tools::core::task::repeat_review::open_agent_store_with_review;
use crate::store::{
    AgentStore, EntityStore, RuleStore, SkillStore, Store, TaskStore, VerificationStore,
    WorktreeStore, open_entity_store, open_rule_store, open_skill_store, open_store,
    open_task_store, open_verification_store, open_worktree_store,
};
use crate::sync::Syncer;
use cas_core::SkillSyncer;
use tracing::{debug, info, warn};

use crate::hybrid_search::SearchIndex;

use crate::daemon::{ActivityTracker, EmbeddedDaemon, EmbeddedDaemonStatus};

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub static BEFORE_MCP_WRITE: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::Cell::new(None) };
}

/// Provenance of the current in-process agent identity.
///
/// This is deliberately not deserializable and never derived from request or
/// environment fields. Privileged workflow authority may rely on
/// `ServerInternal`, but never on an identity first established by a public
/// registration tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentIdentitySource {
    ServerInternal,
    PublicRegistration,
}

/// Core Cassy service - provides store access and helper methods
///
/// Supports two-tier storage architecture:
/// - Global store (~/.config/cas/) - user preferences, general learnings
///
/// Cassy requires a project-scoped `.cas/` directory (created via `cas init`).
///
/// Store instances are cached in `OnceLock` fields so each store type is
/// opened exactly once per MCP server lifetime, eliminating repeated
/// connection opens on every tool call.
#[derive(Clone)]
pub struct CasCore {
    /// Project Cassy directory (./.cas/)
    pub cas_root: PathBuf,
    /// Activity tracker for idle detection
    pub(crate) activity: Option<Arc<ActivityTracker>>,
    /// Reference to the embedded daemon (if running)
    pub daemon: Option<Arc<EmbeddedDaemon>>,
    /// Agent ID for multi-agent coordination (lazily initialized on first tool call)
    pub(crate) agent_id: OnceLock<Option<String>>,
    /// Server-side provenance for `agent_id`; absent is always non-authoritative.
    pub(crate) agent_identity_source: OnceLock<AgentIdentitySource>,
    /// OS-derived nearest harness for a CLI core; never request/env authority.
    /// MCP cores retain their private front-harness binding instead.
    pub(crate) cli_harness: Option<u32>,
    /// Set only on the daemon's own core while it records a reviewer whose
    /// prompt never asked for `coverage` (cas-416f).
    pub(crate) coverage_unasked: bool,
    /// One immutable caller per core; clones share its activity rate limit.
    pub(crate) worker_mcp_activity: Arc<Mutex<WorkerMcpActivityState>>,
    /// The registration this core committed or first resolved its ID to.
    /// A cached ID alone can name a successor; clones act for one caller.
    pub(crate) committed: Arc<Mutex<Option<crate::types::Agent>>>,
    /// Peer reference for sending MCP notifications (Claude Code 2.1.0+)
    /// Captured on first request, used to notify client of resource changes
    pub(crate) peer: Arc<RwLock<Option<Peer<RoleServer>>>>,
    // Cached store instances (lazily initialized, one per store type)
    pub cached_store: OnceLock<Arc<dyn Store>>,
    pub(crate) cached_rule_store: OnceLock<Arc<dyn RuleStore>>,
    pub(crate) cached_task_store: OnceLock<Arc<dyn TaskStore>>,
    pub(crate) cached_skill_store: OnceLock<Arc<dyn SkillStore>>,
    pub(crate) cached_entity_store: OnceLock<Arc<dyn EntityStore>>,
    pub(crate) cached_agent_store: OnceLock<Arc<dyn AgentStore>>,
    pub(crate) cached_verification_store: OnceLock<Arc<dyn VerificationStore>>,
    pub(crate) cached_worktree_store: OnceLock<Arc<dyn WorktreeStore>>,
    /// Distilled project-knowledge pages (EPIC cas-7d31). Separate from the
    /// entry store: bodies live on disk under `.cas/knowledge/`, only the index
    /// is in SQLite.
    pub(crate) cached_knowledge_store: OnceLock<Arc<dyn cas_store::KnowledgeStore>>,
    /// Cached search index (lazily initialized, opened once per server lifetime)
    pub(crate) cached_search_index: OnceLock<SearchIndex>,
    /// Cached config (lazily initialized, loaded once per server lifetime)
    pub cached_config: OnceLock<Config>,
}

#[derive(Default)]
pub(crate) struct WorkerMcpActivityState {
    pub(crate) last_recorded_at: Option<std::time::Instant>,
    pub(crate) recording: bool,
    /// A registered, server-authenticated Supervisor or Director.
    /// Standard can reconcile to Worker; misses and inactive workers aren't cached.
    pub(crate) not_worker: bool,
    /// Last time a call from this caller refreshed its own heartbeat.
    pub(crate) last_heartbeat_at: Option<std::time::Instant>,
}

impl CasCore {
    pub fn for_cli(cas_root: PathBuf) -> Self {
        let mut core = Self::with_daemon(cas_root, None, None);
        core.cli_harness = Some(crate::agent_id::get_harness_pid_for_cli());
        core
    }

    pub fn bind_agent_identity(
        &self,
        agent_id: String,
        source: AgentIdentitySource,
    ) -> Result<(), McpError> {
        if let Some(Some(existing)) = self.agent_id.get()
            && existing != &agent_id
        {
            // Registration is also used to announce another agent to an
            // already-authenticated server. Preserve that compatible durable
            // registration path, but never let it replace the server's own
            // immutable identity or provenance.
            return Ok(());
        }
        let _ = self.agent_id.set(Some(agent_id));
        let _ = self.agent_identity_source.set(source);
        Ok(())
    }

    /// The registration this core acts as, for writes that must land on it
    /// and on no successor that reuses the ID. `get_agent_id` has just
    /// checked the stored row against the pin; it is never reloaded by ID.
    pub(crate) fn registration(&self) -> Option<crate::types::Agent> {
        let id = self.get_agent_id().ok()?;
        self.pinned(&id)
    }

    /// [`Self::registration`] for a caller that must not register or revive:
    /// the stored row, while it is still the one this core pinned.
    pub(crate) fn current_registration(&self, id: &str) -> Option<crate::types::Agent> {
        let row = self.open_agent_store().ok()?.get(id).ok()?;
        let pinned = self.pinned(id);
        if Self::pin_guards(pinned.as_ref(), &row)
            && !self.still_acts_for(pinned.as_ref(), &row, false)
        {
            return None;
        }
        self.pin(&row);
        Some(row)
    }

    fn pinned(&self, id: &str) -> Option<crate::types::Agent> {
        self.committed.lock().ok()?.clone().filter(|agent| agent.id == id)
    }

    /// Only this core's own row: registration also announces other agents.
    fn pin(&self, agent: &crate::types::Agent) {
        if self.agent_id.get().and_then(Option::as_deref) == Some(agent.id.as_str())
            && let Ok(mut pinned) = self.committed.lock()
        {
            *pinned = Some(agent.clone());
        }
    }

    /// Workers are rehomed and restamped in place; a supervisor row is not.
    fn pin_guards(pinned: Option<&crate::types::Agent>, row: &crate::types::Agent) -> bool {
        use crate::types::AgentRole::Supervisor;
        row.role == Supervisor || pinned.is_some_and(|pinned| pinned.role == Supervisor)
    }

    /// Whether a supervisor row is still the one this core pinned. A dead row
    /// may be repaired within its epoch on this machine. A live row must name
    /// the same process or a live sibling transport of this harness, unless
    /// an explicit start under this harness rewrote it: the proof a daemon
    /// needs before it adopts a heartbeat.
    fn still_acts_for(
        &self,
        pinned: Option<&crate::types::Agent>,
        row: &crate::types::Agent,
        repair: bool,
    ) -> bool {
        let local = row.machine_id.as_deref()
            .is_none_or(|machine| machine == crate::types::Agent::get_or_generate_machine_id());
        let Some(pinned) = pinned else { return !repair || local };
        let same_epoch = pinned.registered_at == row.registered_at
            && pinned.factory_session == row.factory_session
            && pinned.machine_id == row.machine_id;
        let same_process = pinned.pid == row.pid
            && pinned.pid_starttime == row.pid_starttime
            && pinned.ppid == row.ppid;
        // A pinned sibling row still names the sibling: re-prove it each time.
        let sibling = row.pid.is_some_and(|pid| pid != std::process::id())
            && row.ppid == Some(crate::agent_id::get_cc_pid_for_mcp());
        (same_epoch && if repair {
            // A sibling that exited leaves a dead row; an end recorded on it still holds.
            local && !(sibling
                && crate::daemon::supervisor_session_ended(&self.cas_root, row).unwrap_or(true))
        } else if sibling {
            self.sibling_transport(pinned, row)
        } else {
            same_process
        }) || (row.is_alive() && EmbeddedDaemon::owns_current_supervisor(&self.cas_root, row))
    }

    /// A Codex native child's first tool call starts another MCP transport
    /// under the same harness, which re-registers the inherited session
    /// (cas-df56). Its live backend is a sibling of this core, not a
    /// successor: same harness incarnation and conversation, no recorded end.
    fn sibling_transport(&self, pinned: &crate::types::Agent, row: &crate::types::Agent) -> bool {
        use crate::daemon::{LivenessOutcome, PPID_STARTTIME_KEY};
        // cas-0c805: a row the SessionStart hook committed names the harness
        // itself, with no parent. A Codex core pins that row.
        let harness = |agent: &crate::types::Agent| match agent.ppid {
            Some(parent) => (Some(parent), agent.metadata.get(PPID_STARTTIME_KEY)
                .and_then(|start| start.parse::<u64>().ok())),
            None => (agent.pid, agent.pid_starttime),
        };
        harness(pinned) == harness(row)
            && pinned.cc_session_id == row.cc_session_id
            && matches!(
                crate::daemon::evaluate_liveness(
                    row,
                    crate::daemon::pid_alive,
                    crate::daemon::pid_matches_fingerprint,
                ),
                LivenessOutcome::Alive { fingerprint_checked: true, .. }
            )
            && cas_store::SqliteAgentStore::open(&self.cas_root)
                .and_then(|store| store.current_supervisor_registration(row))
                .unwrap_or(false)
    }

    pub fn has_server_internal_identity(&self, agent_id: &str) -> bool {
        self.agent_id
            .get()
            .and_then(Option::as_deref)
            .is_some_and(|bound| bound == agent_id)
            && self.agent_identity_source.get() == Some(&AgentIdentitySource::ServerInternal)
    }

    pub(crate) fn ensure_public_registration_target(&self, agent_id: &str) -> Result<(), McpError> {
        let agent_store = self.open_agent_store()?;
        if agent_store.get(agent_id).ok().is_some_and(|agent| {
            matches!(
                agent.role,
                crate::types::AgentRole::Supervisor | crate::types::AgentRole::Director
            ) && crate::daemon::parse_agent_role_hint(
                std::env::var("CAS_AGENT_ROLE").ok().as_deref(),
            ) != Some(agent.role)
        }) && !self.has_server_internal_identity(agent_id)
        {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(
                    "Public registration cannot attach to an existing supervisor or director identity.",
                ),
                data: None,
            });
        }
        Ok(())
    }

    /// Native children can share their parent's MCP connection. Announcing a
    /// child row there cannot change its immutable caller or authenticate a review.
    pub(crate) fn ensure_public_child_identity(
        &self,
        session_id: &str,
        parent_id: Option<&str>,
        agent_type: Option<crate::types::AgentType>,
    ) -> Result<(), McpError> {
        if parent_id.is_none() && agent_type != Some(crate::types::AgentType::SubAgent) {
            return Ok(());
        }
        if self.agent_id.get().is_none()
            && std::env::var("CAS_SESSION_ID").is_ok_and(|id| !id.trim().is_empty())
        {
            // Registration can be the first native-child tool call. Establish
            // the launch identity before considering its requested child row.
            self.get_agent_id()?;
        }
        let Some(Some(bound_id)) = self.agent_id.get() else {
            return Ok(());
        };
        let current = self.open_agent_store()?.get(bound_id).ok();
        if session_id == bound_id && current.is_some_and(|agent| {
            agent.agent_type == crate::types::AgentType::SubAgent
                && agent.role == crate::types::AgentRole::Standard
                && agent.parent_id.as_deref() == parent_id
                && parent_id.is_some_and(|parent| parent != bound_id)
        }) {
            return Ok(()); // A separately authenticated child can refresh itself.
        }
        Err(McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(
                "Child registration rejected: this MCP connection already belongs to another caller. Native Task/Agent subagents and Codex children share the parent's caller and cannot authenticate an independent review by registering. Cassy's daemon-owned verifier reviews close and candidate dispatches; retry the close or merge that opened the dispatch to start it. The existing caller is unchanged.",
            ),
            data: Some(serde_json::json!({
                "rule_id": "shared_mcp_child_identity",
                "caller_id": bound_id,
            })),
        })
    }

    /// Helper: get cached store or initialize it.
    /// Safe for concurrent access — if two threads race, one wins and the other
    /// gets the canonical instance from `get()`.
    fn cached_or_init<T: Clone>(
        cell: &OnceLock<T>,
        init: impl FnOnce() -> Result<T, McpError>,
    ) -> Result<T, McpError> {
        if let Some(val) = cell.get() {
            return Ok(val.clone());
        }
        let val = init()?;
        let _ = cell.set(val);
        Ok(cell.get().unwrap().clone())
    }

    /// Get store (cached — opened once per server lifetime)
    pub fn open_store(&self) -> Result<Arc<dyn Store>, McpError> {
        Self::cached_or_init(&self.cached_store, || {
            open_store(&self.cas_root).map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to open store: {e}")),
                data: None,
            })
        })
    }

    /// Get rule store (cached)
    pub fn open_rule_store(&self) -> Result<Arc<dyn RuleStore>, McpError> {
        Self::cached_or_init(&self.cached_rule_store, || {
            open_rule_store(&self.cas_root).map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to open rule store: {e}")),
                data: None,
            })
        })
    }

    /// Get task store (cached)
    pub fn open_task_store(&self) -> Result<Arc<dyn TaskStore>, McpError> {
        Self::cached_or_init(&self.cached_task_store, || {
            open_task_store(&self.cas_root).map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to open task store: {e}")),
                data: None,
            })
        })
    }

    /// Get skill store (cached)
    pub(crate) fn open_skill_store(&self) -> Result<Arc<dyn SkillStore>, McpError> {
        Self::cached_or_init(&self.cached_skill_store, || {
            open_skill_store(&self.cas_root).map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to open skill store: {e}")),
                data: None,
            })
        })
    }

    /// Get entity store (cached)
    pub(crate) fn open_entity_store(&self) -> Result<Arc<dyn EntityStore>, McpError> {
        Self::cached_or_init(&self.cached_entity_store, || {
            open_entity_store(&self.cas_root).map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to open entity store: {e}")),
                data: None,
            })
        })
    }

    /// Get agent store (cached)
    pub fn open_agent_store(&self) -> Result<Arc<dyn AgentStore>, McpError> {
        Self::cached_or_init(&self.cached_agent_store, || {
            open_agent_store_with_review(&self.cas_root).map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to open agent store: {e}")),
                data: None,
            })
        })
    }

    /// Get verification store (cached)
    pub fn open_verification_store(&self) -> Result<Arc<dyn VerificationStore>, McpError> {
        Self::cached_or_init(&self.cached_verification_store, || {
            open_verification_store(&self.cas_root).map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to open verification store: {e}")),
                data: None,
            })
        })
    }

    /// Get worktree store (cached)
    pub fn open_worktree_store(&self) -> Result<Arc<dyn WorktreeStore>, McpError> {
        Self::cached_or_init(&self.cached_worktree_store, || {
            open_worktree_store(&self.cas_root).map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to open worktree store: {e}")),
                data: None,
            })
        })
    }

    /// Get the distilled-knowledge store (cached).
    ///
    /// `SqliteKnowledgeStore::open` also runs `init()`, so a project that has
    /// never run `cas knowledge build` still answers `search`/`list` with an
    /// empty result instead of an error.
    pub(crate) fn open_knowledge_store(
        &self,
    ) -> Result<Arc<dyn cas_store::KnowledgeStore>, McpError> {
        Self::cached_or_init(&self.cached_knowledge_store, || {
            cas_store::SqliteKnowledgeStore::open(&self.cas_root)
                .map(|store| Arc::new(store) as Arc<dyn cas_store::KnowledgeStore>)
                .map_err(|e| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!("Failed to open knowledge store: {e}")),
                    data: None,
                })
        })
    }

    /// Get worktree manager (for workspace lifecycle operations)
    pub fn worktree_manager(&self) -> Option<crate::worktree::WorktreeManager> {
        use crate::worktree::{WorktreeConfig, WorktreeManager};

        let config = self.load_config();
        let worktrees_config = config.worktrees();

        // Only create manager if worktrees are enabled
        if !worktrees_config.enabled {
            return None;
        }

        let wt_config = WorktreeConfig {
            enabled: worktrees_config.enabled,
            base_path: worktrees_config.base_path,
            branch_prefix: worktrees_config.branch_prefix,
            auto_merge: worktrees_config.auto_merge,
            cleanup_on_close: worktrees_config.cleanup_on_close,
            promote_entries_on_merge: worktrees_config.promote_entries_on_merge,
        };

        // Try to create the manager (will fail if not in a git repo)
        // Note: cas_root is .cas directory, but WorktreeManager needs the project root
        let project_root = self.cas_root.parent().unwrap_or(&self.cas_root);
        WorktreeManager::new(project_root, wt_config).ok()
    }

    /// Detect current worktree branch for scoping entries
    ///
    /// Returns Some(branch) if:
    /// 1. Worktrees are enabled in config
    /// 2. We're currently in a Cassy-managed git worktree
    ///
    /// This is used to auto-set the branch field on new entries for virtual isolation.
    pub(crate) fn current_worktree_branch(&self) -> Option<String> {
        use crate::worktree::GitOperations;

        let config = self.load_config();
        let worktrees_config = config.worktrees();

        // Only scope entries if worktrees are enabled
        if !worktrees_config.enabled {
            return None;
        }

        // Get git context from current working directory
        let cwd = std::env::current_dir().ok()?;
        let git_context = GitOperations::get_context(&cwd).ok()?;

        // Only scope if we're in a worktree (not the main checkout)
        if !git_context.is_worktree {
            return None;
        }

        // Return the branch name
        git_context.branch
    }

    /// Get search index (cached — opened once per server lifetime)
    pub fn open_search_index(&self) -> Result<SearchIndex, McpError> {
        if let Some(idx) = self.cached_search_index.get() {
            return Ok(idx.clone());
        }
        let index_dir = crate::hybrid_search::tantivy_index_dir(&self.cas_root);
        let idx = SearchIndex::open(&index_dir).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to open search index: {e}")),
            data: None,
        })?;
        let _ = self.cached_search_index.set(idx);
        Ok(self.cached_search_index.get().unwrap().clone())
    }

    /// Create success result with text content
    pub fn success(text: impl Into<String>) -> CallToolResult {
        CallToolResult::success(vec![ContentBlock::text(text.into())])
    }

    /// Create tool error result (tool succeeded but operation failed)
    /// This sets is_error: true so Claude knows to handle the failure
    pub fn tool_error(text: impl Into<String>) -> CallToolResult {
        CallToolResult::error(vec![ContentBlock::text(text.into())])
    }

    /// Create error result
    pub(crate) fn error(code: ErrorCode, message: impl Into<String>) -> McpError {
        McpError {
            code,
            message: Cow::from(message.into()),
            data: None,
        }
    }

    /// Record activity (for idle detection)
    pub(crate) fn touch(&self) {
        if let Some(activity) = &self.activity {
            activity.touch();
        }
    }

    /// Notify client that resource list has changed (Claude Code 2.1.0+)
    ///
    /// Call this after any state-modifying operation (create, update, delete)
    /// so Claude Code can refresh its resource list.
    pub(crate) async fn notify_resources_changed(&self) {
        // Clone peer outside of lock to avoid holding guard across await
        let peer = {
            if let Ok(peer_guard) = self.peer.read() {
                peer_guard.clone()
            } else {
                None
            }
        };

        if let Some(peer) = peer {
            // Fire-and-forget - don't block on notification result
            let _ = tokio::time::timeout(
                std::time::Duration::from_millis(500),
                peer.notify_resource_list_changed(),
            ).await;
        }
    }

    /// Get daemon status
    pub(crate) async fn daemon_status(&self) -> Option<EmbeddedDaemonStatus> {
        if let Some(daemon) = &self.daemon {
            Some(daemon.status().await)
        } else {
            None
        }
    }

    /// Trigger immediate maintenance
    pub(crate) async fn trigger_maintenance(&self) -> Result<String, McpError> {
        if let Some(daemon) = &self.daemon {
            let result = daemon.trigger_maintenance().await.map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Maintenance failed: {e}")),
                data: None,
            })?;
            Ok(format!(
                "Maintenance completed in {:.2}s:\n- Observations: {}\n- Decay applied: {}\n- Trace archives evicted: {}",
                result.duration_secs,
                result.observations_processed,
                result.decay_applied,
                result.trace_archives_evicted
            ))
        } else {
            Err(McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from("Daemon not running"),
                data: None,
            })
        }
    }

    /// Load and return config (cached — loaded once per server lifetime)
    pub fn load_config(&self) -> Config {
        if let Some(cfg) = self.cached_config.get() {
            return cfg.clone();
        }
        let cfg = Config::load(&self.cas_root).unwrap_or_default();
        let _ = self.cached_config.set(cfg);
        self.cached_config.get().unwrap().clone()
    }

    /// Get the registered agent ID, auto-registering if a session file exists
    ///
    /// This method implements lazy auto-registration with auto-revival:
    /// 1. If already registered, check if agent is active and revive if needed
    /// 2. If not registered, try to read session_id from PPID-keyed file (written by SessionStart hook)
    /// 3. If session file missing, try PPID fallback to find existing agent
    /// 4. Auto-register with that session_id
    ///
    /// This ensures agents are always registered and active without requiring explicit registration calls.
    pub fn get_agent_id(&self) -> Result<String, McpError> {
        // Fast path: already registered - check status and revive if needed
        if let Some(Some(id)) = self.agent_id.get() {
            debug!(agent_id = %id, "Using cached agent id");
            self.ensure_agent_active(id)?;
            return Ok(id.clone());
        }

        // Prefer explicit session id override when present (used by native extensions).
        if let Ok(session_id) = std::env::var("CAS_SESSION_ID") {
            let session_id = session_id.trim().to_string();
            if !session_id.is_empty() {
                let agent_name =
                    std::env::var("CAS_AGENT_NAME").unwrap_or_else(|_| "Primary (env)".to_string());
                info!(
                    session_id = %session_id,
                    agent_name = %agent_name,
                    "Auto-registering agent from CAS_SESSION_ID"
                );
                let canonical_id = self.register_agent(session_id, agent_name, None)?;
                return Ok(canonical_id);
            }
        }

        // Try to auto-register from PPID-keyed session file
        match crate::agent_id::read_session_for_mcp(&self.cas_root) {
            Ok(session_id) if !session_id.is_empty() => {
                // Auto-register with discovered session_id
                // Use CAS_AGENT_NAME env var if set (from cas start), otherwise default
                let agent_name = std::env::var("CAS_AGENT_NAME")
                    .unwrap_or_else(|_| "Primary (auto)".to_string());
                info!(
                    session_id = %session_id,
                    agent_name = %agent_name,
                    "Auto-registering agent from session mapping"
                );
                self.register_agent(session_id, agent_name, None)
            }
            Ok(_) => Err(McpError {
                code: ErrorCode::INVALID_REQUEST,
                message: Cow::from(
                    "Session file is empty. SessionStart hook may not have run correctly.",
                ),
                data: None,
            }),
            Err(e) => {
                // Session file missing - try PPID fallback to find existing agent
                let cc_pid = crate::agent_id::get_cc_pid_for_mcp();
                warn!(
                    cc_pid = cc_pid,
                    error = %e,
                    "Session mapping missing for MCP; trying PPID fallback"
                );
                let agent_store = self.open_agent_store()?;

                if let Ok(Some(agent)) = agent_store.get_by_cc_pid(cc_pid) {
                    info!(
                        cc_pid = cc_pid,
                        agent_id = %agent.id,
                        "Found agent by PPID fallback"
                    );
                    // A PPID lookup can return a stale or recycled supervisor.
                    // Authenticate before granting cached-owner repair rights.
                    if agent.role == crate::types::AgentRole::Supervisor {
                        return self.register_agent(agent.id, agent.name, None);
                    }
                    self.bind_agent_identity(
                        agent.id.clone(),
                        AgentIdentitySource::ServerInternal,
                    )?;
                    self.ensure_agent_active(&agent.id)?;
                    return Ok(agent.id);
                }

                Err(McpError {
                    code: ErrorCode::INVALID_REQUEST,
                    message: Cow::from(format!(
                        "Agent not registered. The SessionStart hook may not have run yet. \
                         Register manually with: `mcp__cas__agent` action: session_start, session_id: <your-session-id>. \
                         Original error: {e}"
                    )),
                    data: None,
                })
            }
        }
    }

    /// Resolve the authenticated Cassy session without registering or reviving
    /// it. Security-sensitive proof submission uses this read-only variant so
    /// a dead or unknown caller can be rejected before any durable mutation.
    pub fn get_registered_agent_id_read_only(&self) -> Result<String, McpError> {
        let id = self.resolve_registered_agent_id_read_only()?;
        let _ = self.agent_id.set(Some(id.clone()));
        if self.pinned(&id).is_none()
            && let Ok(row) = self.open_agent_store()?.get(&id)
        {
            self.pin(&row);
        }
        Ok(id)
    }

    /// The uncached half of [`Self::get_registered_agent_id_read_only`].
    fn resolve_registered_agent_id_read_only(&self) -> Result<String, McpError> {
        let harness = self.cli_harness.unwrap_or_else(crate::agent_id::get_cc_pid_for_mcp);
        let candidate = self.agent_id.get().and_then(Clone::clone).or_else(|| {
            std::env::var("CAS_SESSION_ID").ok()
                .map(|id| id.trim().to_string())
                .filter(|id| !id.is_empty())
        })
            .or_else(|| {
                crate::agent_id::read_session_for_mcp(&self.cas_root)
                    .ok()
                    .filter(|id| !id.is_empty())
            });
        let agent_store = self.open_agent_store()?;
        let id = if let Some(id) = candidate {
            agent_store.get(&id).map_err(|error| {
                store_busy_error(&error).unwrap_or_else(|| McpError {
                    code: ErrorCode::INVALID_REQUEST,
                    message: Cow::from(
                        "Authenticated Cassy session is not registered; receipt submission cannot auto-register it.",
                    ),
                    data: None,
                })
            })?;
            id
        } else {
            agent_store
                .get_by_cc_pid(harness)
                .map_err(|error| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!(
                        "Failed to resolve registered Cassy session read-only: {error}"
                    )),
                    data: None,
                })?
                .map(|agent| agent.id)
                .ok_or_else(|| McpError {
                    code: ErrorCode::INVALID_REQUEST,
                    message: Cow::from(
                        "Receipt submission requires an already registered authenticated Cassy session.",
                    ),
                    data: None,
                })?
        };
        // Existence alone is not authentication: nested harnesses inherit
        // CAS_SESSION_ID. Validate before caching, without registering/reviving.
        // cas-d824: an identity this server bound itself (ServerInternal) did
        // not come from the environment. The factory daemon launches a review
        // for a supervisor whose own process is another live harness, so the
        // process-ownership check would refuse exactly the live supervisor.
        if !self.has_server_internal_identity(&id) {
            crate::daemon::ensure_factory_process_owner(
                agent_store.as_ref(), &id, Some(std::process::id()),
                Some(harness),
            ).map_err(|error| store_busy_error(&error).unwrap_or_else(|| McpError {
                code: ErrorCode::INVALID_REQUEST,
                message: Cow::from(error.to_string()),
                data: None,
            }))?;
        }
        Ok(id)
    }

    fn retired_supervisor(
        &self,
        agent: &mut crate::types::Agent,
        cached: bool,
    ) -> Result<Option<cas_store::SupervisorLaneSnapshot>, McpError> {
        let retired = cas_store::SqliteAgentStore::open(&self.cas_root)
            .and_then(|store| store.last_supervisor_end(&agent.id))
            .map_err(Self::registration_error)?;
        let Some((machine, end)) = retired else { return Ok(None) };
        let plain = end.direct_unregister && end.reason == "unknown"
            && !crate::cloud::shutdown::is_ended(&self.cas_root, agent).unwrap_or(true);
        if !plain && !cas_store::SupervisorLaneSnapshot::is_transport_reason(&end.reason) {
            if !cached || !matches!(end.reason.as_str(), "session_end" | "unknown") {
                return Err(Self::ended_supervisor_error());
            }
            let epoch = end.registered_at.parse().map_err(|_| Self::ended_supervisor_error())?;
            agent.registered_at = epoch;
            agent.last_heartbeat = epoch;
            agent.status = crate::types::AgentStatus::Shutdown;
            agent.role = crate::types::AgentRole::Supervisor;
            return Ok(Some(end));
        }
        if !end.was_live || !crate::daemon::same_factory_session(end.factory_session.as_deref()) {
            return Err(Self::ended_supervisor_error());
        }
        // The transport queued Cloud shutdown for the old epoch. A new
        // epoch supersedes it only with the actual post-/clear transcript.
        agent.cc_session_id = end.cc_session_id.clone().or_else(|| Some(agent.id.clone()));
        agent.role = crate::types::AgentRole::Supervisor;
        if cached && !plain {
            agent.name.clone_from(&end.name);
        }
        // Plain unregister also permits the same cached MCP or the first
        // binding of an unowned /clear row. Transport loss requires the harness.
        if plain {
            let unbound = end.pid.is_none() && end.ppid.is_none() && machine.is_none();
            let pid = std::process::id();
            let same_backend = end.pid == Some(pid)
                && end.pid_starttime.is_some_and(|start| crate::daemon::pid_matches_fingerprint(pid, start));
            if unbound || same_backend {
                return Ok(Some(end));
            }
        }
        let harness = crate::agent_id::get_cc_pid_for_mcp();
        if crate::supervisor_continuity::owns_retired_session(&end, harness) {
            Ok(Some(end))
        } else {
            Err(Self::ended_supervisor_error())
        }
    }

    fn register_mcp(
        store: &dyn AgentStore,
        agent: &crate::types::Agent,
        prior: Option<&crate::types::Agent>,
        retired: Option<&cas_store::SupervisorLaneSnapshot>,
        role: Option<crate::types::AgentRole>,
        public: bool,
    ) -> Result<crate::types::Agent, McpError> {
        let mut agent = crate::daemon::prepare_registration(store, agent)
            .map_err(Self::registration_error)?;
        if agent.is_alive()
            && let Some(receipt) = retired.map(|end| &end.id)
                .or_else(|| prior?.metadata.get("recovered_session_end"))
        {
            agent.metadata.insert("recovered_session_end".into(), receipt.clone());
        }
        #[cfg(any(test, feature = "test-support"))]
        if let Some(before) = BEFORE_MCP_WRITE.take() {
            before();
        }
        store.register_mcp(&agent, prior, retired, role, public).map_err(Self::registration_error)
    }

    fn registration_error(error: crate::store::StoreError) -> McpError {
        Self::error(
            ErrorCode::INTERNAL_ERROR,
            format!("Could not inspect existing registration: {error}"),
        )
    }

    fn ended_supervisor_error() -> McpError {
        Self::error(ErrorCode::INVALID_REQUEST, "Ended supervisor requires a new SessionStart.")
    }

    /// Ensure agent is active, reviving if necessary
    ///
    /// Called from get_agent_id() to auto-revive stale/shutdown agents on MCP tool use.
    pub fn ensure_agent_active(&self, agent_id: &str) -> Result<(), McpError> {
        let agent_store = self.open_agent_store()?;

        match agent_store.get(agent_id) {
            Ok(mut agent) => {
                // Repair rows corrupted by older nested-harness registration.
                // A cached server-authenticated owner proves its own process;
                // reviving status alone leaves the daemon reaping the exited
                // child's PID on every heartbeat tick (cas-b815).
                let repair = self.has_server_internal_identity(agent_id)
                    && matches!(
                        crate::daemon::evaluate_liveness(
                            &agent,
                            crate::daemon::pid_alive,
                            crate::daemon::pid_matches_fingerprint,
                        ),
                        crate::daemon::LivenessOutcome::Dead { .. }
                    );
                // A cached ID does not prove this core still acts for the row:
                // a successor may have reused it, here or on another machine.
                let pinned = self.pinned(agent_id);
                if Self::pin_guards(pinned.as_ref(), &agent)
                    && !self.still_acts_for(pinned.as_ref(), &agent, repair)
                {
                    return Err(Self::ended_supervisor_error());
                }
                if !repair && agent.is_alive() {
                    self.pin(&agent);
                    return Ok(());
                }
                if crate::daemon::supervisor_session_ended(&self.cas_root, &agent)
                    .map_err(Self::registration_error)?
                {
                    return Ok(());
                }
                let supervisor = agent.role == crate::types::AgentRole::Supervisor;
                // A cached ID does not prove this core still owns the row: a
                // successor under another live harness may have reused it.
                let foreign = agent.ppid
                    .filter(|&parent| parent > 1 && parent != crate::agent_id::get_cc_pid_for_mcp())
                    .is_some_and(|parent| crate::daemon::pid_alive(parent)
                        && agent.metadata.get(crate::daemon::PPID_STARTTIME_KEY)
                            .and_then(|start| start.parse::<u64>().ok())
                            .is_none_or(|start| crate::daemon::pid_matches_fingerprint(parent, start)));
                if supervisor && (!repair || foreign
                    || !crate::daemon::same_factory_session(agent.factory_session.as_deref()))
                {
                    return Err(Self::ended_supervisor_error());
                }
                let read = agent.clone();
                if repair {
                    let pid = std::process::id();
                    agent.pid = Some(pid);
                    crate::daemon::stamp_pid_fingerprint(&mut agent, pid);
                    #[cfg(unix)]
                    {
                        let ppid = crate::agent_id::get_cc_pid_for_mcp();
                        agent.ppid = Some(ppid);
                        crate::daemon::stamp_harness_parent_fingerprint(&mut agent, ppid);
                    }
                }
                if supervisor {
                    if !agent.is_alive() {
                        agent.status = crate::types::AgentStatus::Active;
                        agent.last_heartbeat = chrono::Utc::now();
                    }
                    agent = agent_store.register_mcp(&agent, Some(&read), None, None, false)
                        .map_err(Self::registration_error)?;
                } else {
                    if repair {
                        agent_store.update_if_current(&read, &agent).map_err(Self::registration_error)?;
                    }
                    if agent.is_alive() {
                        self.pin(&agent);
                        return Ok(());
                    }
                    agent_store.revive(agent_id).map_err(Self::registration_error)?;
                    agent = agent_store.get(agent_id).map_err(Self::registration_error)?;
                }
                self.pin(&agent);

                // Resume heartbeats
                if let Some(ref daemon) = self.daemon {
                    daemon.bind_heartbeat(agent);
                }

                Ok(())
            }
            Err(crate::store::StoreError::NotFound(_)) => {
                warn!(agent_id = %agent_id, "Re-registering missing agent");
                let mut agent = crate::types::Agent::new(
                    agent_id.to_string(),
                    "Primary (re-registered)".to_string(),
                );
                let our_pid = std::process::id();
                agent.pid = Some(our_pid);
                // PID-reuse fingerprint (cas-ea46): see daemon::stamp_pid_fingerprint.
                crate::daemon::stamp_pid_fingerprint(&mut agent, our_pid);
                #[cfg(unix)]
                {
                    let ppid = crate::agent_id::get_cc_pid_for_mcp();
                    agent.ppid = Some(ppid);
                    crate::daemon::stamp_harness_parent_fingerprint(&mut agent, ppid);
                }
                agent.machine_id = Some(crate::types::Agent::get_or_generate_machine_id());

                let configured_role = crate::daemon::parse_agent_role_hint(
                    std::env::var("CAS_AGENT_ROLE").ok().as_deref(),
                );
                if let Some(role) = configured_role {
                    agent.role = role;
                    agent.agent_type = match role {
                        crate::types::AgentRole::Worker => crate::types::AgentType::Worker,
                        crate::types::AgentRole::Supervisor | crate::types::AgentRole::Director => {
                            crate::types::AgentType::Primary
                        }
                        crate::types::AgentRole::Standard => agent.agent_type,
                    };
                }

                let retired = self.retired_supervisor(&mut agent, true)?;
                crate::daemon::apply_factory_worker_metadata(&mut agent, None);
                let agent = Self::register_mcp(
                    agent_store.as_ref(), &agent, None, retired.as_ref(), configured_role, false,
                )?;
                self.pin(&agent);

                // Start heartbeats
                if let Some(ref daemon) = self.daemon {
                    daemon.bind_heartbeat(agent);
                }

                Ok(())
            }
            Err(error) => Err(Self::registration_error(error)),
        }
    }

    /// Register an agent with session_id as the canonical identifier
    ///
    /// This must be called before other Cassy tools can be used.
    /// The session_id becomes the agent's unique identifier.
    ///
    /// This server-internal path may bind an already server-created identity.
    /// Environment is accepted only as a non-privileged Worker bootstrap hint.
    pub fn register_agent(
        &self,
        session_id: String,
        name: String,
        parent_id: Option<String>,
    ) -> Result<String, McpError> {
        self.register_agent_with_hints(
            session_id,
            name,
            parent_id,
            None,
            None,
            AgentIdentitySource::ServerInternal,
        )
    }

    pub(crate) fn register_agent_with_hints(
        &self,
        session_id: String,
        name: String,
        parent_id: Option<String>,
        agent_type_hint: Option<crate::types::AgentType>,
        role_hint: Option<crate::types::AgentRole>,
        source: AgentIdentitySource,
    ) -> Result<String, McpError> {
        let pid = std::process::id();
        let agent_store = self.open_agent_store()?;
        if source == AgentIdentitySource::PublicRegistration {
            self.ensure_public_registration_target(&session_id)?;
            self.ensure_public_child_identity(&session_id, parent_id.as_deref(), agent_type_hint)?;
        }

        let environment_role = crate::daemon::parse_agent_role_hint(
            std::env::var("CAS_AGENT_ROLE").ok().as_deref(),
        );
        let configured_role = match source {
            AgentIdentitySource::ServerInternal => role_hint.or(environment_role),
            // A typed registration request is explicit caller input. Ambient
            // role is only a bootstrap fallback when no role was requested.
            AgentIdentitySource::PublicRegistration => role_hint.or(environment_role),
        };

        // A new transcript does not create a new supervisor in the same pane.
        // Only the authenticated caller's live, same-name process can rebind;
        // unrelated registrations and retired predecessors keep their identity.
        let rebound_supervisor = if source == AgentIdentitySource::PublicRegistration
            && configured_role == Some(crate::types::AgentRole::Supervisor)
            && parent_id.is_none()
        {
            // Registration can be the first tool call after reconnect. Only a
            // server-internal identity, or the harness's own CAS_SESSION_ID
            // authenticated read-only and uncached, may name the predecessor.
            // A row a public registration created (its session file or PID
            // mapping) never becomes server-internal (cas-e1db), and a
            // caller-supplied name alone never selects an identity.
            let caller = match self.agent_id.get() {
                Some(Some(id)) => self.has_server_internal_identity(id).then(|| id.clone()),
                Some(None) => None,
                None => std::env::var("CAS_SESSION_ID").ok()
                    .filter(|id| !id.trim().is_empty())
                    .and_then(|_| self.resolve_registered_agent_id_read_only().ok()),
            };
            let existing = caller.as_deref()
                .map(|id| agent_store.get(id)).transpose().map_err(Self::registration_error)?;
            let harness = crate::agent_id::get_cc_pid_for_mcp();
            match existing.filter(|agent| {
                // The row this call itself registered (session_start writes
                // it first) is not a predecessor to rebind.
                agent.id != session_id
                    && agent.name == name && agent.role == crate::types::AgentRole::Supervisor
                    && agent.is_alive()
                    && (agent.pid == Some(pid) || agent.pid == Some(harness) || agent.ppid == Some(harness))
                    && matches!(crate::daemon::evaluate_liveness(agent,
                        crate::daemon::pid_alive, crate::daemon::pid_matches_fingerprint),
                        crate::daemon::LivenessOutcome::Alive { .. })
            }) {
                Some(agent) => {
                    let ended = crate::daemon::supervisor_session_ended(&self.cas_root, &agent)
                        .map_err(Self::registration_error)?;
                    (!ended).then_some(agent)
                }
                None => None,
            }
        } else { None };

        // clear_context stores the new harness session id on the existing
        // worker row. Rebind to that row before constructing a new one so its
        // durable name and task leases survive the SessionStart transition.
        let rebound_worker = (configured_role == Some(crate::types::AgentRole::Worker))
            .then(|| {
                agent_store
                    .get_by_cc_session_id(&session_id)
                    .ok()
                    .flatten()
                    .filter(|agent| agent.role == crate::types::AgentRole::Worker)
            })
            .flatten();
        let bind_source = if rebound_supervisor.is_some() {
            AgentIdentitySource::ServerInternal
        } else {
            source
        };
        let rebound = rebound_supervisor.or(rebound_worker);
        let canonical_id = rebound
            .as_ref()
            .map(|agent| agent.id.clone())
            .unwrap_or_else(|| session_id.clone());

        // Create and register the agent, or refresh the durable worker row
        // matched by the post-reset session id.
        let mut agent = rebound.unwrap_or_else(|| {
            if let Some(parent) = parent_id.clone() {
                crate::types::Agent::new_sub_agent(session_id.clone(), name.clone(), parent)
            } else {
                crate::types::Agent::new(session_id.clone(), name.clone())
            }
        });

        if let Some(agent_type) = agent_type_hint {
            agent.agent_type = agent_type;
        }

        agent.pid = Some(pid);
        // PID-reuse fingerprint (cas-ea46): see daemon::stamp_pid_fingerprint.
        crate::daemon::stamp_pid_fingerprint(&mut agent, pid);
        #[cfg(unix)]
        {
            let ppid = crate::agent_id::get_cc_pid_for_mcp();
            agent.ppid = Some(ppid);
            crate::daemon::stamp_harness_parent_fingerprint(&mut agent, ppid);
        }
        agent.machine_id = Some(crate::types::Agent::get_or_generate_machine_id());

        if let Some(role) = configured_role {
            agent.role = role;
            agent.agent_type = match role {
                crate::types::AgentRole::Worker => crate::types::AgentType::Worker,
                crate::types::AgentRole::Supervisor | crate::types::AgentRole::Director => {
                    crate::types::AgentType::Primary
                }
                crate::types::AgentRole::Standard => agent.agent_type,
            };
        } else if agent.agent_type == crate::types::AgentType::Worker {
            agent.role = crate::types::AgentRole::Worker;
        }

        // If type hint was not provided, infer agent_type from resolved role.
        if agent_type_hint.is_none() {
            match agent.role {
                crate::types::AgentRole::Worker => {
                    agent.agent_type = crate::types::AgentType::Worker;
                }
                crate::types::AgentRole::Supervisor
                | crate::types::AgentRole::Director
                | crate::types::AgentRole::Standard => {}
            }
        }

        crate::daemon::apply_factory_worker_metadata(&mut agent, None);
        // cas-bfe3: server bootstrap reads CAS_SESSION_ID, the pane's launch
        // session. A SessionStart rebind after /clear is newer, so an MCP
        // reconnect keeps it instead of pointing the row (and the Commander
        // mirror) back at the pre-clear transcript.
        // The previous MCP's end deletes the row, so a reconnect that finds
        // none resumes the session that row had been rebound to (GH #1829).
        let bootstrap = source == AgentIdentitySource::ServerInternal;
        let (prior, retired) = match agent_store.get(&canonical_id) {
            Ok(prior) => {
                if crate::daemon::supervisor_session_ended(&self.cas_root, &prior)
                    .map_err(Self::registration_error)?
                {
                    return Err(Self::ended_supervisor_error());
                }
                if bootstrap {
                    agent.cc_session_id.clone_from(&prior.cc_session_id);
                }
                (Some(prior), None)
            }
            Err(crate::store::StoreError::NotFound(_)) => {
                let retired = self.retired_supervisor(&mut agent, false)?;
                if bootstrap && retired.is_none() {
                    agent.cc_session_id = cas_store::SqliteAgentStore::open(&self.cas_root)
                        .and_then(|store| store.retired_cc_session_id(&canonical_id))
                        .ok()
                        .flatten();
                }
                (None, retired)
            }
            Err(error) => return Err(Self::registration_error(error)),
        };
        if !bootstrap || agent.cc_session_id.is_none() {
            agent.cc_session_id = Some(session_id.clone());
        }

        let registered = Self::register_mcp(
            agent_store.as_ref(), &agent, prior.as_ref(), retired.as_ref(), configured_role,
            source == AgentIdentitySource::PublicRegistration,
        )?;

        crate::tools::service::mutation_receipt::registration_committed(&canonical_id, &session_id);
        self.bind_agent_identity(canonical_id.clone(), bind_source)?;
        self.pin(&registered);
        if let Err(error) = crate::supervisor_continuity::resume(&self.cas_root, &registered) {
            warn!(%error, "supervisor handoff publication will retry at startup");
        }


        if source == AgentIdentitySource::ServerInternal {
            match agent_store.get(&canonical_id) {
                Ok(registered) => crate::daemon::recover_supervisor_verification_dispatches(
                    &self.cas_root,
                    agent_store.as_ref(),
                    &registered,
                ),
                Err(error) => {
                    warn!(agent_id = %canonical_id, %error, "verification recovery could not inspect registered agent; registration continues")
                }
            }
        }

        info!(
            agent_id = %canonical_id,
            agent_name = %agent.name,
            pid = ?agent.pid,
            ppid = ?agent.ppid,
            cc_session_id = ?agent.cc_session_id,
            parent_id = ?agent.parent_id,
            machine_id = ?agent.machine_id,
            role = %agent.role,
            agent_type = %agent.agent_type,
            "Agent registered"
        );

        // Tell the daemon to send heartbeats for this agent
        // This keeps the agent alive and prevents it from being marked as dead
        if let Some(ref daemon) = self.daemon {
            daemon.bind_heartbeat(registered);
        }

        Ok(canonical_id)
    }

    /// Auto-claim the exact task whose close is awaiting verification.
    pub(crate) fn auto_claim_for_verification(
        &self,
        task_id: &str,
        task_store: &dyn TaskStore,
    ) -> Result<(), McpError> {
        // Get or register agent
        let agent_id = self.get_agent_id()?;
        let agent_store = self.open_agent_store()?;
        let config = self.load_config();
        let lease_duration = (config.lease().default_duration_mins as i64) * 60;

        // Try to claim - ignore if already claimed by us or others
        match agent_store.try_claim(
            task_id,
            &agent_id,
            lease_duration,
            Some("Verification pending"),
        ) {
            Ok(crate::types::ClaimResult::Success(_))
            | Ok(crate::types::ClaimResult::AlreadyClaimed { .. }) => {
                // Claimed successfully or already claimed - keep the task in
                // progress until its own close transition is resolved.
                if let Ok(mut task) = task_store.get(task_id) {
                    if task.status == crate::types::TaskStatus::Open {
                        task.status = crate::types::TaskStatus::InProgress;
                        let _ = task_store.update(&task);
                    }
                }
            }
            Ok(_) | Err(_) => {
                // Claim failed for other reasons - log but continue
                // The tool_error response will still signal the issue to Claude
            }
        }

        Ok(())
    }

    /// Sync rules to Claude Code
    pub fn sync_rules(&self) -> Result<crate::sync::SyncReport, McpError> {
        let config = self.load_config();
        let project_root = self.cas_root.parent().unwrap_or(&self.cas_root);
        let syncer = Syncer::new(
            project_root.join(&config.sync.target),
            config.sync.min_helpful,
        )
        .with_project_root(project_root);

        let rule_store = self.open_rule_store()?;
        let mut rules = rule_store.list().map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to list rules: {e}"),
            )
        })?;
        // cas-caae (skills audit M27): a rule naming another registered
        // project never reaches this project's Claude Code rules.
        crate::store::foreign_project_guard::ForeignProjectGuard::for_project_root(project_root)
            .retain_syncable_rules(&mut rules);

        syncer.sync_all(&rules).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to sync rules: {e}"),
            )
        })
    }

    /// Sync skills to Claude Code
    pub(crate) fn sync_skills(&self) -> Result<usize, McpError> {
        let project_root = self.cas_root.parent().unwrap_or(&self.cas_root);
        let syncer = SkillSyncer::with_defaults(project_root);

        let skill_store = self.open_skill_store()?;
        let skills = skill_store.list(None).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to list skills: {e}"),
            )
        })?;

        let report = syncer.sync_all(&skills).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to sync skills: {e}"),
            )
        })?;

        Ok(report.synced)
    }

    /// Promote entries from a specific branch to parent scope (clear branch field)
    ///
    /// Used when a worktree is merged - entries created in that worktree
    /// become visible in the parent context.
    pub(crate) fn promote_branch_entries(&self, branch: &str) -> Result<usize, McpError> {
        let store = self.open_store()?;
        let entries = store.list_by_branch(branch).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to list entries for branch: {e}"),
            )
        })?;

        let mut promoted = 0;
        for mut entry in entries {
            entry.branch = None; // Promote to parent scope
            if store.update(&entry).is_ok() {
                promoted += 1;
            }
        }

        Ok(promoted)
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub mod memory;
pub mod parent_watchdog;
mod pre_initialize_guard;
mod prompts;
mod resources;
pub mod runtime;
pub mod front;
#[cfg(unix)]
pub mod backend;
#[cfg(unix)]
pub(crate) use backend::run as run_backend;
pub use front::serving_state;

/// The front's release when its transport closes, for tests in the
/// application crate.
#[cfg(all(unix, any(test, feature = "test-support")))]
pub fn release_front_session(
    root: &std::path::Path, id: &str, backend: u32, start: Option<u64>,
) -> anyhow::Result<()> {
    front::release_front_session(root, id, backend, start)
}

/// Application callbacks the server runtime uses.
pub struct ServerHooks {
    pub classify_parent: fn(u32) -> parent_watchdog::ParentState,
    #[cfg(unix)]
    pub format_error: fn(&anyhow::Error) -> String,
    #[cfg(feature = "mcp-proxy")]
    pub load_proxy_credentials: fn(&[String]) -> anyhow::Result<usize>,
}

#[cfg(feature = "mcp-proxy")]
pub use runtime::{install_proxy_policy, load_proxy_config_for_process, worker_proxy_policy};
pub(crate) use runtime::run_server;
pub use runtime::{QA_SANDBOX_ENV, enforce_qa_sandbox, qa_sandbox};
#[cfg(feature = "mcp-proxy")]
pub use runtime::{
    ProxySnapshotCache, ProxySnapshotFailure, ProxySnapshotReadError, ProxySnapshotReadErrorKind,
    ProxySnapshotState, proxy_config_fingerprint, read_proxy_catalog_cache,
    read_proxy_health_cache, read_proxy_snapshot_cache, write_empty_proxy_snapshot_cache,
    write_proxy_catalog_cache, write_proxy_health_cache, write_proxy_snapshot_cache,
    write_proxy_snapshot_cache_for_config, write_unavailable_proxy_snapshot_cache,
};

#[cfg(test)]
mod role_registration_tests {
    use super::*;
    use crate::store::{init_cas_dir, open_agent_store, open_task_store};
    use crate::test_env_guard::TestEnvGuard;
    use crate::types::{Agent, AgentRole, AgentType, Task};

    #[test]
    fn eager_environment_registration_persists_supervisor_role() {
        let _env = TestEnvGuard::with_optional_vars(&[
            ("CAS_AGENT_ROLE", Some("supervisor")),
            ("CAS_FACTORY_SESSION", Some("factory-eager-supervisor")),
        ]);
        let temp = tempfile::tempdir().unwrap();
        let cas_root = init_cas_dir(temp.path()).unwrap();
        let core = CasCore::with_daemon(cas_root.clone(), None, None);

        core.register_agent(
            "eager-supervisor-session".to_string(),
            "eager-supervisor".to_string(),
            None,
        )
        .unwrap();

        let agent = open_agent_store(&cas_root)
            .unwrap()
            .get("eager-supervisor-session")
            .unwrap();
        assert_eq!(agent.role, AgentRole::Supervisor);
        assert_eq!(agent.agent_type, AgentType::Primary);
        assert_eq!(
            agent.factory_session.as_deref(),
            Some("factory-eager-supervisor")
        );
    }

    #[test]
    fn missing_cached_agent_reregisters_as_supervisor() {
        let _env = TestEnvGuard::with_optional_vars(&[
            ("CAS_AGENT_ROLE", Some("supervisor")),
            ("CAS_FACTORY_SESSION", Some("factory-reregister-supervisor")),
        ]);
        let temp = tempfile::tempdir().unwrap();
        let cas_root = init_cas_dir(temp.path()).unwrap();
        let core = CasCore::with_daemon(cas_root.clone(), None, None);
        core.register_agent(
            "cached-supervisor-session".to_string(),
            "original-supervisor".to_string(),
            None,
        )
        .unwrap();
        let store = open_agent_store(&cas_root).unwrap();
        store.unregister("cached-supervisor-session").unwrap();

        core.ensure_agent_active("cached-supervisor-session")
            .unwrap();

        let agent = store.get("cached-supervisor-session").unwrap();
        assert_eq!(agent.name, "Primary (re-registered)");
        assert_eq!(agent.role, AgentRole::Supervisor);
        assert_eq!(agent.agent_type, AgentType::Primary);
    }

    #[test]
    fn cached_owner_repairs_replaced_process_before_heartbeat_cas_b815() {
        let mut env = TestEnvGuard::temp_home();
        env.set("CAS_AGENT_ROLE", "supervisor");
        env.set("CAS_FACTORY_SESSION", "factory-owner-repair");
        for status in [
            crate::types::AgentStatus::Active,
            crate::types::AgentStatus::Stale,
        ] {
            let project = tempfile::tempdir().unwrap();
            let root = init_cas_dir(project.path()).unwrap();
            let core = CasCore::with_daemon(root.clone(), None, None);
            let id = core
                .register_agent("owner".into(), "supervisor".into(), None)
                .unwrap();
            let agents = open_agent_store(&root).unwrap();
            let mut corrupted = agents.get(&id).unwrap();
            corrupted.pid = Some(i32::MAX as u32);
            corrupted.ppid = None;
            corrupted.status = status;
            agents.update(&corrupted).unwrap();

            assert_eq!(core.get_agent_id().unwrap(), id);
            let repaired = agents.get(&id).unwrap();
            assert!(
                matches!(
                    crate::daemon::evaluate_liveness(
                        &repaired,
                        crate::daemon::pid_alive,
                        crate::daemon::pid_matches_fingerprint,
                    ),
                    crate::daemon::LivenessOutcome::Alive { .. }
                ),
                "the next daemon tick must not reap the live owner: {status}"
            );
            agents.heartbeat(&id).unwrap();
            let owner = crate::tools::core::task::lifecycle::supervisor_push::resolve_worker_supervisor(
                agents.as_ref(), Some("factory-owner-repair"),
            ).expect("workers can still resolve the supervisor after its heartbeat");
            assert_eq!(owner.agent_id, id);
            assert_eq!(repaired.cc_session_id, corrupted.cc_session_id);

            // A successor under another live harness reused the cached ID.
            let mut successor = agents.get(&id).unwrap();
            successor.pid = Some(i32::MAX as u32);
            successor.ppid = Some(std::process::id());
            successor.metadata.remove(crate::daemon::PPID_STARTTIME_KEY);
            agents.update(&successor).unwrap();
            assert!(core.get_agent_id().is_err(), "old core repaired a foreign successor: {status}");
            assert_eq!(agents.get(&id).unwrap().ppid, successor.ppid);

            // A successor alive in another process: the old core neither acts
            // for it nor hands its row to a later writer.
            let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
            let mut live = agents.get(&id).unwrap();
            live.pid = Some(child.id());
            crate::daemon::stamp_pid_fingerprint(&mut live, child.id());
            live.ppid = None;
            agents.update(&live).unwrap();
            let refused = core.get_agent_id().is_err()
                && core.registration().is_none()
                && core.current_registration(&id).is_none();
            child.kill().unwrap();
            child.wait().unwrap();
            assert!(refused, "old core acted for a live successor: {status}");

            // cas-0c805: a Codex core pins the row its SessionStart hook
            // committed: the harness itself, with no parent.
            let harness = crate::agent_id::get_cc_pid_for_mcp();
            let mut hooked = repaired.clone();
            hooked.pid = Some(harness);
            hooked.ppid = None;
            crate::daemon::stamp_pid_fingerprint(&mut hooked, harness);
            agents.update(&hooked).unwrap();
            let hook_core = CasCore::with_daemon(root.clone(), None, None);
            hook_core.bind_agent_identity(id.clone(), AgentIdentitySource::ServerInternal).unwrap();
            assert_eq!(hook_core.get_agent_id().unwrap(), id);
            // A real harness parent stamps its start time on the MCP form.
            let mut stamped = repaired.clone();
            stamped.metadata.insert(
                crate::daemon::PPID_STARTTIME_KEY.into(),
                hooked.pid_starttime.unwrap().to_string(),
            );
            agents.update(&stamped).unwrap();
            assert_eq!(core.get_agent_id().unwrap(), id);
            let cores = [&core, &hook_core];

            // cas-df56: a native child's first tool call started a second
            // transport of this harness, which re-registered the session.
            let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
            let mut sibling = stamped.clone();
            sibling.pid = Some(child.id());
            crate::daemon::stamp_pid_fingerprint(&mut sibling, child.id());
            agents.update(&sibling).unwrap();
            let kept = cores.map(|core| core.get_agent_id().is_ok() && core.registration().is_some());
            // SessionEnd recorded, its row cleanup failed: the pinned sibling ends too.
            cas_store::SqliteAgentStore::open(&root).unwrap()
                .record_session_end(&id, Some("exit")).unwrap();
            let ended_refused = cores.map(|core| core.get_agent_id().is_err()
                && core.current_registration(&id).is_none());
            // The sibling then exits without releasing its row: the end still holds.
            child.kill().unwrap();
            child.wait().unwrap();
            let exit_refused = cores.map(|core| core.get_agent_id().is_err());
            assert_eq!(kept, [true; 2], "a sibling transport ended the live supervisor: {status}");
            assert_eq!(ended_refused, [true; 2], "old core acted for an ended sibling row: {status}");
            assert_eq!(exit_refused, [true; 2], "old core repaired an ended sibling row after it exited: {status}");

            // A successor that took a new epoch and died is not revived.
            let mut ended = agents.get(&id).unwrap();
            ended.registered_at += chrono::Duration::seconds(1);
            ended.pid = Some(i32::MAX as u32);
            ended.status = crate::types::AgentStatus::Stale;
            agents.update(&ended).unwrap();
            assert_eq!(cores.map(|core| core.get_agent_id().is_err()), [true; 2],
                "old core revived a later epoch: {status}");
            assert_eq!(agents.get(&id).unwrap().status, crate::types::AgentStatus::Stale);

            // Nor is another machine's row, even by a core with no history.
            let mut remote = agents.get(&id).unwrap();
            remote.machine_id = Some("another-machine".into());
            agents.update(&remote).unwrap();
            let fresh = CasCore::with_daemon(root.clone(), None, None);
            fresh.bind_agent_identity(id.clone(), AgentIdentitySource::ServerInternal).unwrap();
            assert!(fresh.get_agent_id().is_err(), "repaired another machine's row: {status}");
            assert_eq!(agents.get(&id).unwrap().pid, Some(i32::MAX as u32));
        }
    }

    #[test]
    fn context_reset_server_registration_reuses_worker_identity_for_claude_and_codex() {
        for worker_cli in ["claude", "codex"] {
            let _env = TestEnvGuard::with_optional_vars(&[
                ("CAS_AGENT_ROLE", Some("worker")),
                ("CAS_FACTORY_SESSION", Some("factory-context-reset")),
                ("CAS_FACTORY_WORKER_CLI", Some(worker_cli)),
            ]);
            let temp = tempfile::tempdir().unwrap();
            let cas_root = init_cas_dir(temp.path()).unwrap();
            let store = open_agent_store(&cas_root).unwrap();
            let tasks = open_task_store(&cas_root).unwrap();
            tasks
                .add(&Task::new(
                    "cas-742-server-lease".to_string(),
                    "reset lease".to_string(),
                ))
                .unwrap();

            let new_session = format!("{worker_cli}-post-clear-session");
            let mut original = Agent::new(
                format!("{worker_cli}-old-session"),
                "patient-lion-85".to_string(),
            );
            original.role = AgentRole::Worker;
            original.agent_type = AgentType::Worker;
            original.cc_session_id = Some(new_session.clone());
            store.register(&original).unwrap();
            store
                .try_claim("cas-742-server-lease", &original.id, 600, Some("in progress"))
                .unwrap();

            let core = CasCore::with_daemon(cas_root.clone(), None, None);
            let canonical_id = core
                .register_agent(
                    new_session.clone(),
                    "Primary (re-registered)".to_string(),
                    None,
                )
                .unwrap();

            assert_eq!(canonical_id, original.id);
            let rebound = store.get(&original.id).unwrap();
            assert_eq!(rebound.name, original.name);
            assert_eq!(rebound.cc_session_id.as_deref(), Some(new_session.as_str()));
            assert_eq!(
                store
                    .get_lease("cas-742-server-lease")
                    .unwrap()
                    .unwrap()
                    .agent_id,
                original.id
            );
            assert!(store.get(&new_session).is_err());
        }
    }
}

/// cas-5d2e: a store read that timed out on a busy connection is not evidence
/// that the caller is unregistered. Keep its real cause and a retryable code.
pub(crate) const STORE_BUSY_CODE: &str = "store_busy";

pub(crate) fn store_busy_error(error: &crate::store::StoreError) -> Option<McpError> {
    matches!(error, crate::store::StoreError::Database(sqlite)
        if cas_store::shared_db::is_busy_error(sqlite))
    .then(|| McpError {
        code: ErrorCode::INTERNAL_ERROR,
        message: Cow::from(error.to_string()),
        data: Some(serde_json::json!({ "error_code": STORE_BUSY_CODE })),
    })
}
