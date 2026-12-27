//! Embedded daemon for MCP server
//!
//! Runs maintenance tasks in the background while the MCP server is active.
//! Includes idle detection to avoid running during active conversations.
//! Also handles cloud sync when user is logged in.
//!
//! # Architecture
//!
//! The daemon types (EmbeddedDaemonStatus, ActivityTracker, EmbeddedDaemonConfig,
//! MaintenanceResult) are defined in `cas-mcp` for cross-crate sharing.
//! This module provides the implementation that depends on CLI-specific modules.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use cas_runtime::agent_liveness::{RealProcessTable, find_worker_pid};
use chrono::DateTime;
use chrono::Utc;
use tokio::sync::RwLock;

pub use cas_mcp::{ActivityTracker, EmbeddedDaemonConfig, EmbeddedDaemonStatus};

#[cfg(all(test, target_os = "linux"))]
pub(crate) use cas_runtime::process_liveness::parse_starttime_from_stat;
#[cfg(target_os = "linux")]
pub(crate) use cas_runtime::process_liveness::read_pid_stat;
#[cfg(target_os = "macos")]
pub(crate) use cas_runtime::process_liveness::read_pid_taskallinfo;
pub use cas_runtime::process_liveness::{
    LivenessOutcome, PID_STARTTIME_KEY, PPID_STARTTIME_KEY, evaluate_liveness, pid_alive,
    pid_is_zombie, pid_matches_fingerprint, read_pid_starttime, stamp_pid_fingerprint,
};

use crate::cloud::{
    CloudConfig, CloudCoordinator, CloudSyncer, CloudSyncerConfig, SyncQueue, SyncResult,
    maybe_mark_personal_scope_notice,
};
use cas_factory_ops::daemon::{CodeWatcher, DaemonConfig, DaemonRunResult, WatcherConfig};
use crate::error::CasError;
use crate::socket::{self, DaemonEvent, DaemonResponse};
use crate::store::open_agent_store;
use crate::store::{
    SqliteStore, open_commit_link_store, open_event_store, open_file_change_store,
    open_prompt_store, open_rule_store_local, open_skill_store_local, open_spec_store,
    open_store_local, open_task_store_local,
};
use crate::types::{Agent, AgentRole};
#[cfg(test)]
use crate::types::AgentStatus;

pub mod registration;

pub use registration::register_session_start_agent;
pub use registration::{
    apply_factory_worker_metadata, ensure_factory_process_owner,
    register_with_role_reconciliation, stamp_harness_parent_fingerprint,
    supervisor_session_ended,
};
pub(crate) use registration::{
    WORKER_LAUNCH_SPEC, prepare_registration, queue_stale_factory_worker_shutdown,
    recover_supervisor_verification_dispatches, same_factory_session,
};

pub(crate) const CODE_INDEX_MAX_STALENESS_SECS: u64 = 300;

const EVENT_RETENTION_INTERVAL_SECS: u64 = 15 * 60;
/// Delay before the first retention pass, so startup work goes first.
const EVENT_RETENTION_FIRST_DELAY_SECS: u64 = 60;

/// Should the code-index cycle run on this tick?
///
/// Idle-preferred with a max-staleness override. Extracted from the `select!` arm so the policy
/// is testable without standing up a daemon.
pub(crate) fn should_run_code_index(is_idle: bool, stale_for: Duration) -> bool {
    is_idle || stale_for >= Duration::from_secs(CODE_INDEX_MAX_STALENESS_SECS)
}

/// Extension trait for EmbeddedDaemonConfig to convert to DaemonConfig
///
/// This is CLI-specific since DaemonConfig is defined in cas-cli.
pub trait EmbeddedDaemonConfigExt {
    /// Convert to standard DaemonConfig for running maintenance
    fn to_daemon_config(&self) -> DaemonConfig;
}

struct HostKnowledgeSymbols;

impl KnowledgeSymbolLoader for HostKnowledgeSymbols {
    fn load_knowledge_symbols(
        &self,
        cas_root: &std::path::Path,
    ) -> (Vec<crate::knowledge::sources::SymbolLite>, bool) {
        crate::host::host().load_knowledge_symbols(cas_root)
    }
}

pub(crate) trait KnowledgeSymbolLoader: Sync {
    /// Load the same symbol sources as the interactive knowledge builder.
    /// The boolean indicates that the result hit the symbol cap.
    fn load_knowledge_symbols(
        &self,
        cas_root: &std::path::Path,
    ) -> (Vec<crate::knowledge::sources::SymbolLite>, bool);
}


impl EmbeddedDaemonConfigExt for EmbeddedDaemonConfig {
    fn to_daemon_config(&self) -> DaemonConfig {
        DaemonConfig {
            cas_root: self.cas_root.clone(),
            interval_minutes: self.maintenance_interval_secs / 60,
            min_idle_minutes: self.min_idle_secs / 60,
            batch_size: self.batch_size,
            process_observations: self.process_observations,
            consolidate_memories: false,
            auto_prune: false,
            apply_decay: self.apply_decay,
            curated_importance_floor: self.curated_importance_floor,
            promote_on_access: self.promote_on_access,
            model: crate::light_lane::default_model(),
            update_entity_summaries: false,
            index_code: self.index_code,
            code_watch_paths: self.code_watch_paths.clone(),
            code_index_interval_secs: self.code_index_interval_secs,
            agent_purge_age_hours: 24,
            archive_max_bytes: self.archive_max_bytes,
            archive_retention_days: self.archive_retention_days,
            index_bm25: true,
            index_batch_size: 32,
            index_max_per_run: 200,
            index_interval_secs: 120,
            relevance_sampling_enabled: self.relevance_sampling_enabled,
            relevance_sampling_interval_secs: self.relevance_sampling_interval_secs,
            relevance_sampling_sample_size: self.relevance_sampling_sample_size,
        }
    }
}

pub type PresenceBatch = Vec<Option<Arc<Agent>>>;

/// Background daemon runner for the MCP server
///
/// This struct orchestrates background maintenance tasks while the MCP server
/// is running. It uses types from `cas-mcp` but contains CLI-specific logic
/// for running maintenance, cloud sync, and embedding generation.
pub struct EmbeddedDaemon {
    config: EmbeddedDaemonConfig,
    knowledge_symbols: &'static dyn KnowledgeSymbolLoader,
    activity: Arc<ActivityTracker>,
    status: Arc<RwLock<EmbeddedDaemonStatus>>,
    shutdown: Arc<AtomicBool>,
    cloud_syncer: std::sync::RwLock<Option<Arc<CloudSyncer>>>,
    /// Cloud coordinator for real-time agent registration/heartbeat
    cloud_coordinator: RwLock<Option<CloudCoordinator>>,
    /// Code watcher (if code indexing is enabled)
    pub code_watcher: Option<Arc<std::sync::Mutex<CodeWatcher>>>,
    #[cfg(any(test, feature = "test-support"))]
    pub code_index_started: tokio::sync::Notify,
    /// MCP proxy engine for hot-reload (set after server startup)
    #[cfg(feature = "mcp-proxy")]
    proxy: RwLock<Option<Arc<cmcp_core::ProxyEngine>>>,
    /// Last known mtime of .cas/proxy.toml for change detection
    #[cfg(feature = "mcp-proxy")]
    proxy_config_mtime: std::sync::Mutex<Option<std::time::SystemTime>>,
    /// Last successful authoritative snapshot refresh. Healthy proxies still
    /// republish periodically so stopped servers cannot leave indefinitely
    /// fresh-looking evidence behind.
    #[cfg(feature = "mcp-proxy")]
    proxy_snapshot_refreshed_at: std::sync::Mutex<Option<std::time::Instant>>,
    /// Pin the registration that authorized the heartbeat, even across ID reuse.
    heartbeat_owner: std::sync::Mutex<Option<Arc<Agent>>>,
    /// PID → session ID mapping for hooks to look up their session
    /// Key is Claude Code's PID, value is the session ID
    pub pid_sessions: RwLock<std::collections::HashMap<u32, String>>,
    /// The owned cloud presence worker, coalescing kicks while requests run.
    pub presence_task: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    pub presence_pending: Arc<std::sync::Mutex<Option<PresenceBatch>>>,
    #[cfg(any(test, feature = "test-support"))]
    pub presence_kick_count: std::sync::atomic::AtomicUsize,
}

impl EmbeddedDaemon {
    /// Create an embedded daemon with the host's knowledge symbol loader.
    pub fn new(config: EmbeddedDaemonConfig) -> Self {
        Self::with_knowledge_symbols(config, &HostKnowledgeSymbols)
    }

    pub(crate) fn with_knowledge_symbols(
        config: EmbeddedDaemonConfig,
        knowledge_symbols: &'static dyn KnowledgeSymbolLoader,
    ) -> Self {
        let activity = Arc::new(ActivityTracker::new(config.min_idle_secs));

        let cloud_syncer = if config.cloud_sync_enabled {
            init_cloud_syncer(&config.cas_root)
        } else {
            None
        };

        let cloud_coordinator = if config.cloud_sync_enabled
            && !crate::cloud::presence::opted_out(&config.cas_root)
        {
            init_cloud_coordinator(&config.cas_root)
        } else {
            None
        };

        let code_watcher = if config.index_code {
            init_code_watcher(&config)
        } else {
            None
        };

        Self {
            config,
            knowledge_symbols,
            activity,
            status: Arc::new(RwLock::new(EmbeddedDaemonStatus::default())),
            shutdown: Arc::new(AtomicBool::new(false)),
            cloud_syncer: std::sync::RwLock::new(cloud_syncer),
            cloud_coordinator: RwLock::new(cloud_coordinator),
            code_watcher,
            #[cfg(any(test, feature = "test-support"))]
            code_index_started: tokio::sync::Notify::new(),
            #[cfg(feature = "mcp-proxy")]
            proxy: RwLock::new(None),
            #[cfg(feature = "mcp-proxy")]
            proxy_config_mtime: std::sync::Mutex::new(None),
            #[cfg(feature = "mcp-proxy")]
            proxy_snapshot_refreshed_at: std::sync::Mutex::new(None),
            heartbeat_owner: std::sync::Mutex::new(None),
            pid_sessions: RwLock::new(std::collections::HashMap::new()),
            presence_task: tokio::sync::Mutex::new(None),
            presence_pending: Arc::new(std::sync::Mutex::new(None)),
            #[cfg(any(test, feature = "test-support"))]
            presence_kick_count: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn owner(&self) -> std::sync::MutexGuard<'_, Option<Arc<Agent>>> {
        self.heartbeat_owner.lock().expect("heartbeat owner")
    }

    /// The registration this daemon heartbeats for, as it was committed.
    #[cfg(any(test, feature = "test-support"))]
    pub fn heartbeat_owner(&self) -> Option<Arc<Agent>> {
        self.owner().clone()
    }

    /// Bind synchronously before service activation. An older core cannot
    /// steal the hook's binding after /clear or publish a shutdown placeholder.
    pub fn bind_heartbeat(self: &Arc<Self>, agent: Agent) {
        let pending = {
            let mut owner = self.owner();
            if owner.as_ref().is_some_and(|current| current.id != agent.id) {
                return;
            }
            if !agent.is_alive() {
                None
            } else {
                if agent.role == AgentRole::Supervisor && !self.can_adopt_heartbeat(&agent) {
                    return;
                }
                *owner = Some(Arc::new(agent));
                owner.clone()
            }
        };
        let daemon = self.clone();
        tokio::spawn(async move { daemon.kick_cloud_presence(pending).await });
    }

    /// The project's Cassy Cloud login as cloud.json holds it now, or `None`
    /// when it is logged out, cloud sync is off for this daemon, or the
    /// project opted out (`cloud.auto_sync = false`).
    fn current_cloud_login(&self) -> Option<CloudConfig> {
        if !self.config.cloud_sync_enabled
            || crate::cloud::presence::opted_out(&self.config.cas_root)
        {
            return None;
        }
        CloudConfig::load_from_cas_dir(&self.config.cas_root)
            .ok()
            .filter(CloudConfig::is_logged_in)
    }

    async fn fresh_cloud_coordinator(&self) -> Option<CloudCoordinator> {
        let login = self.current_cloud_login();
        let mut guard = self.cloud_coordinator.write().await;
        let Some(login) = login else {
            *guard = None;
            return None;
        };
        let stale = guard
            .as_ref()
            .is_none_or(|coordinator| !coordinator.cloud_config().same_credentials(&login));
        if stale {
            *guard = init_cloud_coordinator(&self.config.cas_root);
            if guard.is_some() {
                serve_stderr!("[Cassy] Cloud login changed; presence now uses the current token");
                if let Some(owner) = self.owner().clone() {
                    crate::cloud::presence::retry_now(&self.config.cas_root, &owner.id);
                }
            }
        }
        guard.clone()
    }

    /// The cloud syncer as last built, without checking cloud.json (status
    /// reads only).
    fn cached_cloud_syncer(&self) -> Option<Arc<CloudSyncer>> {
        self.cloud_syncer
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn fresh_cloud_syncer(&self) -> Option<Arc<CloudSyncer>> {
        let login = self.current_cloud_login();
        let mut guard = self.cloud_syncer.write().unwrap_or_else(|e| e.into_inner());
        let Some(login) = login else {
            *guard = None;
            return None;
        };
        if guard
            .as_ref()
            .is_none_or(|syncer| !syncer.cloud_config().same_credentials(&login))
        {
            *guard = init_cloud_syncer(&self.config.cas_root);
        }
        guard.clone()
    }

    /// Start one cloud presence tick for the bound registration in the background
    /// ([`crate::cloud::presence::tick`]): register when unregistered, due
    /// for a retry or refocused; otherwise heartbeat, re-registering when
    /// the cloud answers 404/401. Busy kicks coalesce by agent and run after
    /// current work; projects without a coordinator have no cloud work.
    pub async fn kick_cloud_presence(&self, owner: Option<Arc<Agent>>) {
        #[cfg(any(test, feature = "test-support"))]
        self.presence_kick_count.fetch_add(1, Ordering::Relaxed);
        let Some(coordinator) = self.fresh_cloud_coordinator().await else {
            return;
        };
        let mut slot = self.presence_task.lock().await;
        {
            let mut pending = self.presence_pending.lock().expect("presence pending");
            let running = slot.as_ref().is_some_and(|task| !task.is_finished());
            let was_pending = pending.is_some();
            let queue = pending.get_or_insert_default();
            if !queue.iter().any(|entry| match (entry, &owner) {
                (Some(a), Some(b)) => cas_store::same_registration(a, b),
                (None, None) => true,
                _ => false,
            }) {
                queue.push(owner);
            }
            if was_pending && running {
                return;
            }
        }
        let cas_root = self.config.cas_root.clone();
        let pending = Arc::clone(&self.presence_pending);
        *slot = Some(tokio::task::spawn_blocking(move || {
            loop {
                let batch = {
                    let mut state = pending.lock().expect("presence pending");
                    let queue = state.as_mut().expect("presence worker owns pending");
                    if queue.is_empty() {
                        *state = None;
                        break;
                    }
                    std::mem::take(queue)
                };
                let mut shutdown = crate::cloud::shutdown::Snapshot::load(&cas_root);
                if let Err(error) = crate::cloud::shutdown::drain_snapshot(
                    &cas_root,
                    &coordinator,
                    Utc::now(),
                    &mut shutdown,
                ) {
                    tracing::warn!(%error, "cloud shutdown drain failed");
                }
                let Ok(store) = open_agent_store(&cas_root) else { continue; };
                for owner in batch.into_iter().flatten() {
                    let Ok(agent) = store.get(&owner.id) else { continue };
                    if !cas_store::same_registration(&owner, &agent) {
                        continue;
                    }
                    let short: String = agent.id.chars().take(8).collect();
                    match crate::cloud::presence::tick_with_shutdown(
                        &coordinator,
                        &cas_root,
                        &agent,
                        Utc::now(),
                        &mut shutdown,
                    ) {
                        crate::cloud::presence::TickAction::Registered => {
                            serve_stderr!("[Cassy] Cloud registered agent: {short}");
                        }
                        crate::cloud::presence::TickAction::Reregistered => {
                            serve_stderr!("[Cassy] Cloud re-registered agent after a refused heartbeat: {short}");
                        }
                        crate::cloud::presence::TickAction::Failed(cause) => {
                            tracing::warn!(agent_id = %short, %cause, "cloud presence failing; will retry");
                        }
                        crate::cloud::presence::TickAction::Heartbeat
                        | crate::cloud::presence::TickAction::Waiting => {}
                    }
                }
            }
        }));
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn heartbeat_id(&self) -> Option<String> {
        self.owner().as_ref().map(|a| a.id.clone())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn cas_root(&self) -> &std::path::Path {
        &self.config.cas_root
    }

    /// Wait for all coalesced cloud presence work, including kicks at worker exit.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn await_cloud_presence(&self) {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        loop {
            if self.presence_pending.lock().expect("presence pending").is_none() { return; }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    /// Set the proxy engine for hot-reload watching
    #[cfg(feature = "mcp-proxy")]
    pub async fn set_proxy(&self, proxy: Arc<cmcp_core::ProxyEngine>) {
        let proxy_path = self.config.cas_root.join("proxy.toml");
        if let Ok(metadata) = std::fs::metadata(&proxy_path) {
            if let Ok(mtime) = metadata.modified() {
                if let Ok(mut guard) = self.proxy_config_mtime.lock() {
                    *guard = Some(mtime);
                }
            }
        }
        if let Ok(mut guard) = self.proxy_snapshot_refreshed_at.lock() {
            *guard = Some(std::time::Instant::now());
        }
        let mut proxy_guard = self.proxy.write().await;
        *proxy_guard = Some(proxy);
    }

    #[cfg(feature = "mcp-proxy")]
    fn proxy_snapshot_refresh_due(&self) -> bool {
        self.proxy_snapshot_refreshed_at
            .lock()
            .ok()
            .and_then(|guard| *guard)
            .is_none_or(|last| last.elapsed() >= std::time::Duration::from_secs(30))
    }

    #[cfg(feature = "mcp-proxy")]
    fn mark_proxy_snapshot_refreshed(&self) {
        if let Ok(mut guard) = self.proxy_snapshot_refreshed_at.lock() {
            *guard = Some(std::time::Instant::now());
        }
    }

    #[cfg(feature = "mcp-proxy")]
    async fn check_proxy_config_reload(&self) {
        let proxy_path = self.config.cas_root.join("proxy.toml");
        let proxy = {
            let proxy_guard = self.proxy.read().await;
            proxy_guard.as_ref().cloned()
        };
        let Some(proxy) = proxy else {
            return;
        };

        let new_mtime = match std::fs::metadata(&proxy_path) {
            Ok(m) => m.modified().ok(),
            Err(_) => None,
        };

        let changed = {
            match self.proxy_config_mtime.lock().ok() {
                Some(guard) => *guard != new_mtime,
                None => false,
            }
        };

        if !changed {
            let retried = proxy.retry_unhealthy().await > 0;
            if retried || self.proxy_snapshot_refresh_due() {
                match crate::server::write_proxy_snapshot_cache(&self.config.cas_root, &proxy)
                    .await
                {
                    Ok(()) => self.mark_proxy_snapshot_refreshed(),
                    Err(error) => {
                        serve_stderr!("[Cassy] Failed to publish MCP proxy state: {error}");
                    }
                }
            }
            return;
        }

        if let Ok(mut guard) = self.proxy_config_mtime.lock() {
            *guard = new_mtime;
        }

        serve_stderr!("[Cassy] Proxy config changed, reloading...");

        let cfg = crate::server::load_proxy_config_for_process(&self.config.cas_root);

        match cfg {
            Ok(cfg) => {
                let server_count = cfg.servers.len();
                let snapshot_config = cfg.clone();
                proxy
                    .set_policy(std::sync::Arc::new(
                        cmcp_core::ExternalToolAllowlistPolicy::default(),
                    ))
                    .await;
                match proxy.reload(cfg.servers).await {
                    Ok(()) => {
                        crate::server::install_proxy_policy(&proxy, &snapshot_config).await;
                        let tool_count = proxy.tool_count().await;
                        serve_stderr!(
                            "[Cassy] Proxy reloaded ({server_count} server(s), {tool_count} tools)"
                        );
                        serve_stderr!("[Cassy] {}", proxy.callable_tools_banner().await);
                        match crate::server::write_proxy_snapshot_cache_for_config(
                            &self.config.cas_root,
                            &proxy,
                            &snapshot_config,
                        )
                        .await
                        {
                            Ok(()) => self.mark_proxy_snapshot_refreshed(),
                            Err(error) => {
                                serve_stderr!("[Cassy] Failed to publish MCP proxy state: {error}");
                            }
                        }
                    }
                    Err(e) => {
                        serve_stderr!("[Cassy] Proxy reload failed: {e}");
                        match crate::server::write_unavailable_proxy_snapshot_cache(
                            &self.config.cas_root,
                            Some(&snapshot_config),
                            crate::server::ProxySnapshotFailure::EngineReloadFailed,
                        ) {
                            Ok(()) => self.mark_proxy_snapshot_refreshed(),
                            Err(error) => {
                                serve_stderr!(
                                    "[Cassy] Failed to publish MCP proxy failure state: {error}"
                                );
                            }
                        }
                    }
                }
            }
            Err(e) => {
                serve_stderr!("[Cassy] Failed to load proxy config: {e}");
                match crate::server::write_unavailable_proxy_snapshot_cache(
                    &self.config.cas_root,
                    None,
                    crate::server::ProxySnapshotFailure::ConfigInvalid,
                ) {
                    Ok(()) => self.mark_proxy_snapshot_refreshed(),
                    Err(error) => {
                        serve_stderr!("[Cassy] Failed to publish MCP proxy failure state: {error}");
                    }
                }
            }
        }
    }

    /// Get the activity tracker for use by the MCP service
    pub fn activity_tracker(&self) -> Arc<ActivityTracker> {
        Arc::clone(&self.activity)
    }

    /// Get current status
    pub async fn status(&self) -> EmbeddedDaemonStatus {
        let mut status = self.status.read().await.clone();
        status.idle_seconds = self.activity.idle_seconds();
        status.is_idle = self.activity.is_idle();

        {
            let syncer = self.cached_cloud_syncer();
            status.cloud_sync_available = syncer.is_some();
            if let Some(syncer) = &syncer {
                status.cloud_sync_pending = syncer.queue().queue_depth().unwrap_or(0);
            }
        }

        status
    }

    /// Signal shutdown
    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
    }

    /// Run the background daemon loop using proper Tokio intervals
    pub async fn run(self: Arc<Self>) -> Result<(), CasError> {
        use tokio::sync::watch;

        let root = self.config.cas_root.clone();
        tokio::task::spawn_blocking(move || {
            crate::tools::service::close_continuation::recover(&root);
        });

        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

        let shutdown_flag = Arc::clone(&self.shutdown);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                if shutdown_flag.load(Ordering::SeqCst) {
                    let _ = shutdown_tx.send(true);
                    break;
                }
            }
        });

        {
            let mut status = self.status.write().await;
            status.running = true;
            {
                status.cloud_sync_available = self.cached_cloud_syncer().is_some();
            }
            status.next_maintenance = Some(
                Utc::now()
                    + chrono::Duration::seconds(self.config.maintenance_interval_secs as i64),
            );
        }

        let daemon_id = format!("daemon-{:08x}", std::process::id());
        if let Ok(store) = open_agent_store(&self.config.cas_root) {
            let _ = store.register_daemon(&daemon_id, "mcp_embedded");
        }

        {
            use cas_store::{HistoryStore, SqliteHistoryStore};
            let started_at = Utc::now().to_rfc3339();
            match SqliteHistoryStore::open(&self.config.cas_root) {
                Ok(store) => {
                    let (hash, _) = cas_factory_ops::host::host().build_identity();
                    let epoch = crate::history::epochs::current_daemon_epoch(&started_at, Some(hash));
                    if let Err(e) = store.record_epoch(&epoch) {
                        tracing::debug!(error = %e, "history epoch not recorded");
                    }
                }
                Err(e) => tracing::debug!(error = %e, "history epoch store unavailable"),
            }
        }

        let election =
            socket::ElectionConfig::new(self.config.cas_root.clone(), Arc::clone(&self.shutdown));
        let owns_socket = Arc::clone(&election.owns_socket);
        let socket_task = {
            let daemon = Arc::clone(&self);
            tokio::spawn(socket::run_socket_election(election, move |mut stream| {
                let daemon = Arc::clone(&daemon);
                async move {
                    if let Some(event) = socket::read_event(&mut stream).await {
                        let response = daemon.handle_socket_event(event).await;
                        let _ = socket::send_response(&mut stream, &response).await;
                    }
                }
            }))
        };

        let mut cloud_sync_interval =
            tokio::time::interval(Duration::from_secs(self.config.cloud_sync_interval_secs));
        let mut maintenance_interval =
            tokio::time::interval(Duration::from_secs(self.config.maintenance_interval_secs));
        let mut relevance_sampling_interval = tokio::time::interval(Duration::from_secs(
            self.config.relevance_sampling_interval_secs.max(1),
        ));
        let mut code_index_interval =
            tokio::time::interval(Duration::from_secs(self.config.code_index_interval_secs));
        let mut history_index_interval = tokio::time::interval(Duration::from_secs(
            self.config.history_index_interval_secs.max(1),
        ));
        let mut history_docs_interval = tokio::time::interval(Duration::from_secs(
            self.config.history_docs_interval_secs.max(1),
        ));
        let mut embed_drain_interval = tokio::time::interval(Duration::from_secs(
            self.config.embed_drain_interval_secs.max(1),
        ));
        let mut last_code_index = tokio::time::Instant::now();
        let proxy_config_secs = if cfg!(feature = "mcp-proxy") {
            3
        } else {
            86400
        };
        let mut proxy_config_interval =
            tokio::time::interval(Duration::from_secs(proxy_config_secs));
        let mut event_retention_interval = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(EVENT_RETENTION_FIRST_DELAY_SECS),
            Duration::from_secs(EVENT_RETENTION_INTERVAL_SECS),
        );
        event_retention_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        cloud_sync_interval.tick().await;
        maintenance_interval.tick().await;
        relevance_sampling_interval.tick().await;
        code_index_interval.tick().await;
        history_index_interval.tick().await;
        history_docs_interval.tick().await;
        embed_drain_interval.tick().await;
        proxy_config_interval.tick().await;

        let cc_pid = crate::agent_id::get_cc_pid_for_mcp();

        let expected_owner = self.owner().clone();
        if let Ok(store) = open_agent_store(&self.config.cas_root)
            && let Some(agent) = self.adoptable_registration(store.as_ref(), cc_pid)
        {
            let mut pid_sessions = self.pid_sessions.write().await;
            let agent = Arc::new(agent);
            let adopted = {
                let mut owner = self.owner();
                let unchanged = match (&*owner, &expected_owner) {
                    (None, None) => true,
                    (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                    _ => false,
                };
                if unchanged && pid_sessions.get(&cc_pid).is_none_or(|id| id == &agent.id) {
                    *owner = Some(agent.clone());
                    true
                } else {
                    false
                }
            };
            if adopted {
                serve_stderr!(
                    "[Cassy] Adopting pre-registered agent: {} (registered via fallback)",
                    agent.id
                );
                pid_sessions.insert(cc_pid, agent.id.clone());
                drop(pid_sessions);
                self.kick_cloud_presence(Some(agent)).await;
            }
        }

        let mut heartbeat_worker = tokio::task::JoinSet::new();
        heartbeat_worker.spawn(Arc::clone(&self).run_heartbeat_worker(shutdown_rx.clone()));

        if self.fresh_cloud_syncer().is_some() {
            serve_stderr!("[Cassy] Running initial cloud sync (push stale + pull)...");
            match self.run_cloud_sync().await {
                Ok(result) => {
                    let pushed = result.total_pushed();
                    let pulled = result.total_pulled();
                    if pushed > 0 || pulled > 0 {
                        serve_stderr!(
                            "[Cassy] Initial cloud sync complete: {pushed} pushed, {pulled} pulled"
                        );
                    }
                    let mut status = self.status.write().await;
                    status.cloud_items_pushed += pushed;
                    status.cloud_items_pulled += pulled;
                    status.last_cloud_sync = Some(Utc::now());
                    if result.has_errors() { status.last_error = result.errors.first().cloned(); }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "Initial cloud sync failed — will retry on next interval");
                }
            }
        }

        let mut cloud_worker = tokio::task::JoinSet::new();
        let daemon = Arc::clone(&self);
        let cloud_shutdown = shutdown_rx.clone();
        cloud_worker.spawn(async move {
            daemon.run_cloud_sync_worker(cloud_sync_interval, cloud_shutdown).await;
        });
        let period = Duration::from_secs(self.config.cloud_sync_interval_secs.max(1));
        let mut quality_sync_interval = tokio::time::interval_at(
            tokio::time::Instant::now() + period, period,
        );
        quality_sync_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        self.run_cloud_quality_sync().await;

        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }

                _ = quality_sync_interval.tick() => {
                    self.run_cloud_quality_sync().await;
                }

                _ = maintenance_interval.tick() => {
                    if self.activity.is_idle() {
                        if let Err(e) = self.run_maintenance().await {
                            let mut status = self.status.write().await;
                            status.last_error = Some(format!("Maintenance failed: {e}"));
                        }

                        let mut status = self.status.write().await;
                        status.next_maintenance = Some(
                            Utc::now()
                                + chrono::Duration::seconds(self.config.maintenance_interval_secs as i64),
                        );
                    }
                }

                _ = relevance_sampling_interval.tick(), if self.config.relevance_sampling_enabled => {
                    if self.activity.is_idle() {
                        match self.run_relevance_sampling().await {
                            Ok(report) => {
                                if report.sampled > 0 {
                                    tracing::info!(
                                        sampled = report.sampled,
                                        labels_recorded = report.labels_recorded,
                                        unlabeled = report.unlabeled,
                                        "injected relevance sampling completed"
                                    );
                                }
                            }
                            Err(error) => {
                                let mut status = self.status.write().await;
                                status.last_error = Some(format!(
                                    "Injected relevance sampling failed: {error}"
                                ));
                            }
                        }
                    }
                }

                _ = code_index_interval.tick() => {
                    if self.code_watcher.is_some() {
                        let stale_for = last_code_index.elapsed();
                        let is_idle = self.activity.is_idle();
                        if should_run_code_index(is_idle, stale_for) {
                            if !is_idle {
                                serve_stderr!(
                                    "[Cassy] Code indexing: no idle window for {}s, indexing anyway \
                                     (max staleness {CODE_INDEX_MAX_STALENESS_SECS}s)",
                                    stale_for.as_secs()
                                );
                            }
                            last_code_index = tokio::time::Instant::now();
                            if let Err(e) = self.run_code_index_cycle().await {
                                let mut status = self.status.write().await;
                                status.last_error = Some(format!("Code indexing failed: {e}"));
                            }
                        }
                    }
                }

                _ = history_index_interval.tick() => {
                    if self.config.index_history {
                        if let Err(e) = self.run_history_index_cycle().await {
                            let mut status = self.status.write().await;
                            status.last_error = Some(format!("History indexing failed: {e}"));
                        }
                    }
                }

                _ = history_docs_interval.tick() => {
                    if self.config.index_history_docs {
                        if let Err(e) = self.run_history_docs_cycle().await {
                            let mut status = self.status.write().await;
                            status.last_error = Some(format!("History doc indexing failed: {e}"));
                        }
                    }
                }

                // The embedding endpoint allows up to 32 inputs per request and 120 requests per minute.
                _ = embed_drain_interval.tick() => {
                    if self.config.embed_drain {
                        if let Err(e) = self.run_embedding_drain_cycle().await {
                            let mut status = self.status.write().await;
                            status.last_error = Some(format!("Embedding drain failed: {e}"));
                        }
                    }
                }

                _ = event_retention_interval.tick() => {
                    if owns_socket.load(Ordering::SeqCst) {
                        self.run_event_retention_cycle().await;
                        self.run_target_cache_idle_reclaim().await;
                    }
                }

                _ = proxy_config_interval.tick() => {
                    #[cfg(feature = "mcp-proxy")]
                    self.check_proxy_config_reload().await;
                }
            }
        }

        drop(heartbeat_worker);

        if tokio::time::timeout(CLOUD_WORKER_STOP_WAIT, cloud_worker.join_next()).await.is_err() {
            tracing::warn!("cloud sync worker still running after {CLOUD_WORKER_STOP_WAIT:?}; aborting it");
            cloud_worker.shutdown().await;
        }

        if self.fresh_cloud_syncer().is_some() {
            serve_stderr!("[Cassy] Running final cloud sync before shutdown...");
            let entity = tokio::time::timeout(Duration::from_secs(10), self.run_cloud_sync()).await;
            self.run_cloud_quality_sync().await;
            match entity {
                Ok(Ok(result)) => {
                    let pushed = result.total_pushed();
                    let pulled = result.total_pulled();
                    if pushed > 0 || pulled > 0 {
                        serve_stderr!(
                            "[Cassy] Final cloud sync complete: {pushed} pushed, {pulled} pulled"
                        );
                    } else {
                        serve_stderr!("[Cassy] Final cloud sync complete (nothing pending)");
                    }
                }
                Ok(Err(e)) => {
                    tracing::warn!(error = %e, "Final cloud sync failed — items may sync next startup");
                }
                Err(_) => {
                    tracing::warn!(
                        "Final cloud sync timed out after 10s — items may sync next startup"
                    );
                }
            }
        }

        {
            let mut task = socket_task;
            if tokio::time::timeout(Duration::from_secs(2), &mut task)
                .await
                .is_err()
            {
                task.abort();
            }
        }

        {
            let mut status = self.status.write().await;
            status.running = false;
        }

        if let Ok(store) = open_agent_store(&self.config.cas_root) {
            let _ = store.unregister_daemon(&daemon_id);
        }

        Ok(())
    }

    /// Git subprocesses and SQLite writes run on the blocking pool. A missing repository or Git executable skips the pass.
    async fn run_history_index_cycle(&self) -> Result<(), CasError> {
        let cas_root = self.config.cas_root.clone();

        let outcome = tokio::task::spawn_blocking(move || {
            let repo_root = match crate::history::repo_root_for(&cas_root) {
                Ok(root) => root,
                Err(_) => return Ok::<_, anyhow::Error>(None),
            };
            let walked = crate::history::run_index_pass(&cas_root, &repo_root)?;

            let repaired = match crate::history::provenance::repair_commit_links(
                &cas_root,
                &repo_root,
                crate::history::provenance::REPAIR_BATCH,
            ) {
                Ok(outcome) => Some(outcome),
                Err(e) => {
                    serve_stderr!("[Cassy] History provenance repair failed: {e}");
                    None
                }
            };
            Ok::<_, anyhow::Error>(Some((walked, repaired)))
        })
        .await
        .map_err(|e| CasError::Other(format!("Task join error: {e}")))?
        .map_err(|e| CasError::Other(format!("History indexing failed: {e}")))?;

        if let Some((outcome, repaired)) = outcome {
            if outcome.commits_indexed > 0 {
                serve_stderr!(
                    "[Cassy] History indexing ({}): {} commits, {} file changes",
                    outcome.mode.as_str(),
                    outcome.commits_indexed,
                    outcome.files_indexed,
                );
            }
            if let Some(repaired) = repaired {
                if repaired.written > 0 {
                    serve_stderr!(
                        "[Cassy] History provenance: {} commit link(s) reconstructed \
                         ({} examined, {} with no session-bearing edge, {} ambiguous)",
                        repaired.written,
                        repaired.examined,
                        repaired.no_session_edge,
                        repaired.skipped_ambiguous,
                    );
                }
            }
        }

        Ok(())
    }

    /// A missing Git repository, GitHub CLI, GitHub source, or CHANGELOG skips indexing.
    async fn run_history_docs_cycle(&self) -> Result<(), CasError> {
        let cas_root = self.config.cas_root.clone();

        let outcome = tokio::task::spawn_blocking(move || {
            let Ok(repo_root) = crate::history::repo_root_for(&cas_root) else {
                return None;
            };
            let config = crate::config::Config::load(&cas_root).unwrap_or_default();
            let repo = crate::history::resolve_github_repo(&config, &repo_root);
            Some(crate::history::run_docs_pass(
                &cas_root,
                &repo_root,
                repo.as_deref(),
                false,
                true,
                true,
            ))
        })
        .await
        .map_err(|e| CasError::Other(format!("Task join error: {e}")))?;

        if let Some(outcome) = outcome
            && let Some(Ok(fetch)) = &outcome.github
            && fetch.docs_total() > 0
        {
            serve_stderr!(
                "[Cassy] History docs: {} issue(s), {} PR(s), {} comment(s)",
                fetch.issues, fetch.pull_requests, fetch.comments,
            );
        }

        Ok(())
    }

    async fn run_embedding_drain_cycle(&self) -> Result<(), CasError> {
        let cas_root = self.config.cas_root.clone();
        let code = crate::cloud::CodeVectorDrain::for_writer(self.config.drain_code_vectors);

        let report = tokio::task::spawn_blocking(move || {
            crate::cloud::drain_all_pending(&cas_root, crate::cloud::DRAIN_BATCH, code)
        })
        .await
        .map_err(|e| CasError::Other(format!("Task join error: {e}")))??;

        if report.capability_absent {
            return Ok(());
        }

        if report.did_work() {
            serve_stderr!(
                "[Cassy] Embedding drain: {} embedded ({} request(s), {} skipped), {} still pending",
                report.embedded(),
                report.requests(),
                report.skipped(),
                report.pending_after(),
            );
        }

        let problems = report.problems();
        if !problems.is_empty() {
            let mut status = self.status.write().await;
            status.last_error = Some(format!(
                "Embedding drain: {} ({} unit(s) still awaiting a vector)",
                problems.join("; "),
                report.pending_after()
            ));
        }

        Ok(())
    }

    async fn run_code_index_cycle(&self) -> Result<(), CasError> {
        let watcher = match &self.code_watcher {
            Some(w) => Arc::clone(w),
            None => return Ok(()),
        };
        let cas_root = self.config.cas_root.clone();

        #[cfg(any(test, feature = "test-support"))]
        self.code_index_started.notify_one();
        let result = tokio::task::spawn_blocking(move || {
            let watcher_guard = watcher
                .lock()
                .map_err(|e| CasError::Other(format!("Watcher lock error: {e}")))?;
            cas_factory_ops::daemon::run_code_index_cycle(&watcher_guard, &cas_root)
        })
        .await
        .map_err(|e| CasError::Other(format!("Task join error: {e}")))??;

        if result.files_indexed > 0 || result.files_deleted > 0 {
            serve_stderr!(
                "[Cassy] Code indexing: {} indexed, {} deleted, {} symbols",
                result.files_indexed, result.files_deleted, result.symbols_indexed,
            );

            if crate::knowledge::auto_distill_enabled() {
                self.run_knowledge_distillation().await;
            }
        }

        Ok(())
    }

    /// Distill changed sources into the knowledge wiki (opt-in, see
    /// [`crate::knowledge::AUTO_DISTILL_ENV`]).
    ///
    /// Failures are logged, never propagated: knowledge is an enrichment, and a
    /// missing provider binary must not take down the daemon's index cycle.
    async fn run_knowledge_distillation(&self) {
        let cas_root = self.config.cas_root.clone();
        let model = self.config.to_daemon_config().model;
        let loader = self.knowledge_symbols;

        let outcome = tokio::task::spawn_blocking(move || {
            let store = cas_store::SqliteKnowledgeStore::open(&cas_root)?;
            let project_root = cas_root
                .parent()
                .map(std::path::Path::to_path_buf)
                .ok_or_else(|| anyhow::anyhow!("cannot resolve project root"))?;
            let (symbols, truncated) = loader.load_knowledge_symbols(&cas_root);
            let scan = crate::knowledge::scan_sources(&project_root, &symbols);
            for note in scan.skip_notes() {
                tracing::warn!(%note, "Knowledge distillation skipped a source");
            }
            let sources = scan.sources;
            let runner = crate::knowledge::ClaudeCliRunner::new(Some(model));
            let config = crate::knowledge::DistillConfig {
                protected_prefixes: if truncated {
                    vec![crate::knowledge::sources::CODE_MODULE_SCHEME.to_string()]
                } else {
                    Vec::new()
                },
                ..crate::knowledge::DistillConfig::default()
            };
            crate::knowledge::run_distillation(&store, &runner, &sources, &config)
        })
        .await;

        match outcome {
            Ok(Ok(report)) if !report.is_noop() => {
                serve_stderr!(
                    "[Cassy] Knowledge distillation: {} pages written, {} llm calls",
                    report.pages_written, report.llm_calls
                );
            }
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                tracing::warn!(error = %error, "Knowledge distillation failed");
            }
            Err(error) => {
                tracing::warn!(error = %error, "Knowledge distillation task join error");
            }
        }
    }

    async fn run_target_cache_idle_reclaim(&self) {
        let cas_root = self.config.cas_root.clone();
        match tokio::task::spawn_blocking(move || {
            crate::factory_target_cache::reclaim_idle(&cas_root)
        })
        .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Ok(Err(error)) => tracing::warn!(%error, "idle target cache reclaim failed"),
            Err(error) => tracing::warn!(%error, "idle target cache reclaim join error"),
        }
    }

    async fn run_event_retention_cycle(&self) {
        let cas_root = self.config.cas_root.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            cas_factory_ops::daemon::run_event_telemetry_retention(&cas_root)
        })
        .await;
        match outcome {
            Ok(Ok(report)) => {
                if report.deleted > 0 {
                    tracing::info!(
                        deleted = report.deleted,
                        batches = report.batches,
                        backlog_remaining = !report.complete,
                        "telemetry event retention pass"
                    );
                }
            }
            Ok(Err(error)) => {
                let mut status = self.status.write().await;
                status.last_error = Some(format!("Telemetry event retention failed: {error}"));
            }
            Err(error) => {
                tracing::warn!(error = %error, "Telemetry event retention task join error");
            }
        }
        self.run_prompt_table_retention_cycle().await;
    }

    async fn run_prompt_table_retention_cycle(&self) {
        let cas_root = self.config.cas_root.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            cas_factory_ops::daemon::run_prompt_table_retention(&cas_root)
        })
        .await;
        match outcome {
            Ok(Ok(report)) => {
                let tables = [
                    ("prompts.messages_json", report.transcripts),
                    ("prompt_queue", report.prompt_queue),
                    ("supervisor_queue", report.supervisor_queue),
                    ("operator_delivery_outbox", report.operator_turns),
                    ("agent_session_ends", report.session_ends),
                ];
                for (table, pass) in tables {
                    if pass.affected > 0 {
                        tracing::info!(
                            table,
                            affected = pass.affected,
                            batches = pass.batches,
                            backlog_remaining = !pass.complete,
                            "prompt table retention pass"
                        );
                    }
                }
            }
            Ok(Err(error)) => {
                let mut status = self.status.write().await;
                status.last_error = Some(format!("Prompt table retention failed: {error}"));
            }
            Err(error) => {
                tracing::warn!(error = %error, "Prompt table retention task join error");
            }
        }
    }

    async fn run_maintenance(&self) -> Result<DaemonRunResult, CasError> {
        let daemon_config = self.config.to_daemon_config();
        let cas_root = self.config.cas_root.clone();

        let mut result =
            tokio::task::spawn_blocking(move || cas_factory_ops::daemon::run_maintenance(&daemon_config))
                .await
                .map_err(|e| CasError::Other(format!("Task join error: {e}")))??;

        if let Ok(queue) = SyncQueue::open(&cas_root) {
            if queue.init().is_ok() {
                if let Err(e) = queue.prune_failed(7, 5) {
                    let msg = format!("Failed to prune failed sync queue items: {e}");
                    serve_stderr!("[Cassy] {msg}");
                    result.errors.push(msg);
                }
            }
        }

        if let Ok(agent_store) = open_agent_store(&cas_root) {
            if let Ok(stale_agents) = agent_store.list_stale(600) {
                for agent in stale_agents {
                    if cas_factory_ops::daemon::newest_agent_for_identity(agent_store.as_ref(), &agent)
                        .is_some_and(|newest| newest.id != agent.id)
                    {
                        tracing::debug!(
                            worker = %agent.name,
                            agent_id = %agent.id,
                            "skipping stale superseded agent row in favor of newest registration"
                        );
                        continue;
                    }
                    if !cas_factory_ops::daemon::heartbeat_stale_agent_should_be_reaped(&agent, |name| {
                        find_worker_pid(&RealProcessTable, name).filter(|pid| pid_alive(*pid))
                    }) {
                        tracing::warn!(
                            worker = %agent.name,
                            agent_id = %agent.id,
                            "heartbeat stale but live factory worker process found; skipping reap"
                        );
                        continue;
                    }
                    let held: Vec<String> = agent_store
                        .list_agent_leases(&agent.id)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|l| l.task_id)
                        .collect();
                    let marked = agent_store.mark_stale_as_listed(&agent);
                    if let Err(e) = &marked {
                        let msg = format!("Failed to mark stale agent {}: {}", agent.id, e);
                        serve_stderr!("[Cassy] {msg}");
                        result.errors.push(msg);
                    } else if matches!(marked, Ok(true)) {
                        match queue_stale_factory_worker_shutdown(&cas_root, &agent) {
                            Ok(Some(request_id)) => {
                                tracing::warn!(worker = %agent.name, agent_id = %agent.id, request_id, "heartbeat reap queued factory process-tree teardown")
                            }
                            Ok(None) => {}
                            Err(error) => {
                                let msg = format!("Failed to queue factory teardown for stale worker {}: {error}", agent.id);
                                serve_stderr!("[Cassy] {msg}");
                                result.errors.push(msg);
                            }
                        }
                        let _ = crate::tools::service::orphan_recovery::recover_worker_vanished(
                            &cas_root,
                            agent_store.as_ref(),
                            &agent,
                            &held,
                            "embedded daemon maintenance: heartbeat stale",
                        );
                    }
                }
            }
            let expired: Vec<(String, String)> = agent_store
                .list_active_leases()
                .unwrap_or_default()
                .into_iter()
                .filter(|l| l.is_expired())
                .map(|l| (l.task_id, l.agent_id))
                .collect();
            if let Err(e) = agent_store.reclaim_expired_leases() {
                let msg = format!("Failed to reclaim expired leases: {e}");
                serve_stderr!("[Cassy] {msg}");
                result.errors.push(msg);
            } else if !expired.is_empty() {
                let _ = crate::tools::service::orphan_recovery::recover_expired_leases_for_dead_holders(
                    &cas_root,
                    agent_store.as_ref(),
                    &expired,
                    600,
                );
            }
        }

        let mut status = self.status.write().await;
        status.last_maintenance = Some(Utc::now());
        status.observations_processed += result.observations_processed;
        status.decay_applied += result.decay_applied;
        status.curated_entries_protected = result.curated_entries_protected;
        status.promoted_on_access = result.promoted_on_access;

        if let Some(err) = result.errors.first() {
            status.last_error = Some(err.clone());
        } else {
            status.last_error = None;
        }

        Ok(result)
    }

    /// Run the bounded injected-relevance sampler without holding up the
    /// async daemon loop. The default scheduled judge is deliberately
    /// unconfigured; tests and receiving-agent integrations use the public
    /// callback-based daemon function directly.
    async fn run_relevance_sampling(&self) -> Result<cas_store::RelevanceSamplingReport, CasError> {
        let cas_root = self.config.cas_root.clone();
        let sample_size = self.config.relevance_sampling_sample_size;
        let cooldown_secs = self.config.relevance_sampling_interval_secs;
        tokio::task::spawn_blocking(move || {
            cas_factory_ops::daemon::relevance::run_unconfigured_injected_relevance_sampling(
                &cas_root,
                sample_size,
                cooldown_secs,
            )
        })
        .await
        .map_err(|error| CasError::Other(format!("Relevance sampling task join error: {error}")))?
    }

    /// Trigger immediate maintenance (ignores idle check)
    pub async fn trigger_maintenance(&self) -> Result<DaemonRunResult, CasError> {
        self.run_maintenance().await
    }

    /// Handle events from hooks via Unix socket
    pub async fn handle_socket_event(&self, event: DaemonEvent) -> DaemonResponse {
        let process_identity = match &event {
            DaemonEvent::SessionStart {
                session_id, cc_pid, ..
            } => Some((session_id, *cc_pid)),
            DaemonEvent::SessionEnd {
                session_id, cc_pid: Some(pid),
            } => Some((session_id, *pid)),
            _ => None,
        };
        if let Some((id, pid)) = process_identity
            && let Ok(store) = open_agent_store(&self.config.cas_root)
            && let Err(error) = ensure_factory_process_owner(store.as_ref(), id, Some(pid), None)
        {
            return DaemonResponse::Error {
                message: error.to_string(),
            };
        }
        match event {
            DaemonEvent::SessionStart {
                session_id,
                agent_name,
                agent_role,
                cc_pid,
                clone_path,
            } => {
                serve_stderr!(
                    "[Cassy] Socket: SessionStart for {} (name: {:?}, role: {:?}, pid: {})",
                    session_id.chars().take(8).collect::<String>(),
                    agent_name,
                    agent_role,
                    cc_pid
                );
                self.register_agent(session_id, agent_name, agent_role, cc_pid, clone_path)
                    .await;
                DaemonResponse::Ok
            }
            DaemonEvent::SessionEnd { session_id, cc_pid } => {
                serve_stderr!(
                    "[Cassy] Socket: SessionEnd for {}",
                    session_id.chars().take(8).collect::<String>()
                );
                if let Some(pid) = cc_pid {
                    let mut pid_sessions = self.pid_sessions.write().await;
                    if !pid_sessions.get(&pid).is_some_and(|id| {
                        self.supervisor_continues(id) || self.supervisor_continues_for_pid(id, pid)
                    }) {
                        pid_sessions.remove(&pid);
                    }
                }
                let mut guard = self.owner();
                if guard.as_ref().is_some_and(|agent| agent.id == session_id
                    && cc_pid.is_none_or(|pid| agent.ppid.or(agent.pid) == Some(pid))
                    && !self.supervisor_continues(&agent.id)) {
                    *guard = None;
                }
                DaemonResponse::Ok
            }
            DaemonEvent::GetSession { cc_pid } => {
                let pid_sessions = self.pid_sessions.read().await;
                match pid_sessions.get(&cc_pid) {
                    Some(session_id) => DaemonResponse::Session {
                        session_id: session_id.clone(),
                    },
                    None => DaemonResponse::NoSession,
                }
            }
            DaemonEvent::Ping => DaemonResponse::Pong,
            DaemonEvent::WorkerActivity {
                session_id,
                event_type,
                description,
                entity_id,
            } => {
                use cas_store::{EventStore, SqliteEventStore};
                use cas_types::{Event, EventEntityType, EventType as CasEventType};

                if let Ok(event_store) = SqliteEventStore::open(&self.config.cas_root) {
                    let cas_event_type = match event_type.as_str() {
                        "worker_subagent_spawned" => CasEventType::WorkerSubagentSpawned,
                        "worker_subagent_completed" => CasEventType::WorkerSubagentCompleted,
                        "worker_file_edited" => CasEventType::WorkerFileEdited,
                        "worker_git_commit" => CasEventType::WorkerGitCommit,
                        "worker_verification_blocked" => CasEventType::WorkerVerificationBlocked,
                        "worker_push_blocked" => CasEventType::WorkerPushBlocked,
                        "worker_activity" => CasEventType::WorkerActivity,
                        "verification_started" => CasEventType::VerificationStarted,
                        "verification_added" => CasEventType::VerificationAdded,
                        "epic_subtasks_complete" => CasEventType::EpicSubtasksComplete,
                        "audit_trail_gap" => CasEventType::AuditTrailGap,
                        _ => CasEventType::WorkerSubagentSpawned,
                    };

                    let event = Event::new(
                        cas_event_type,
                        EventEntityType::Agent,
                        entity_id.as_deref().unwrap_or(&session_id),
                        &description,
                    )
                    .with_session(&session_id);

                    let _ = event_store.record(&event);
                    serve_stderr!(
                        "[Cassy] Worker activity: {} - {}",
                        session_id.chars().take(8).collect::<String>(),
                        description
                    );
                }
                DaemonResponse::Ok
            }
        }
    }

    /// Register an agent with the given session_id
    ///
    /// The agent_name is passed from the hook's environment (CAS_AGENT_NAME in Claude Code process).
    /// If not provided, falls back to generating a friendly name.
    ///
    /// The agent_role is passed from the hook's environment (CAS_AGENT_ROLE set by factory mode).
    /// The cc_pid is the Claude Code process's PID (the process that sent the event).
    async fn register_agent(
        &self,
        session_id: String,
        agent_name: Option<String>,
        agent_role: Option<String>,
        cc_pid: u32,
        clone_path: Option<String>,
    ) {
        // A shared daemon socket receives SessionStart from every harness.
        let our_cc_pid = crate::agent_id::get_cc_pid_for_mcp();
        let is_our_agent = cc_pid == our_cc_pid;

        if is_our_agent && self.owner().as_ref().is_some_and(|agent|
            agent.id == session_id && !agent.metadata.contains_key("recovered_session_end")
                && agent.cc_session_id.as_deref() == Some(session_id.as_str())
                && self.can_adopt_heartbeat(agent))
        {
            self.pid_sessions.write().await.insert(cc_pid, session_id);
            return;
        }

        if let Ok(store) = open_agent_store(&self.config.cas_root) {
            if let Ok((agent, reused)) = registration::register_session_start_identity(
                &self.config.cas_root,
                store.as_ref(),
                &session_id,
                agent_name.as_deref(),
                agent_role.as_deref(),
                cc_pid,
                clone_path.as_deref(),
                is_our_agent,
                true,
            ) {
                if agent.role == AgentRole::Supervisor
                    && (agent.pid != Some(cc_pid)
                        || agent.cc_session_id.as_deref() != Some(session_id.as_str())
                        || (is_our_agent && !self.can_adopt_heartbeat(&agent)))
                {
                    return;
                }
                serve_stderr!(
                    "[Cassy] Daemon {} agent: {} (role: {}, ours: {})",
                    if reused { "refreshed" } else { "registered" },
                    agent.id.chars().take(8).collect::<String>(),
                    agent.role,
                    is_our_agent,
                );

                match store.heartbeat_registration(&agent) {
                    Ok(false) => return,
                    Err(e) => tracing::warn!(agent_id = %agent.id, error = %e,
                        "Immediate post-registration heartbeat failed"),
                    Ok(true) => {}
                }
                self.pid_sessions
                    .write()
                    .await
                    .insert(cc_pid, agent.id.clone());
                let agent = Arc::new(agent);
                if is_our_agent {
                    *self.owner() = Some(agent.clone());
                }
                self.kick_cloud_presence(Some(agent)).await;
            }
        }
    }

    /// Advance the `ended_at` of this process's binary epoch (spec §9).
    ///
    /// Best-effort and synchronous: one small UPDATE on the shared connection,
    /// once every 30s. A failure here must never disturb the daemon loop — an
    /// un-advanced epoch degrades a verdict to INSUFFICIENT, which is the safe
    /// direction.
    fn touch_binary_epoch(&self) {
        use cas_store::{HistoryStore, SqliteHistoryStore};
        if let Ok(history) = SqliteHistoryStore::open(&self.config.cas_root) {
            let _ = history.touch_epoch_end(std::process::id() as i64, &Utc::now().to_rfc3339());
        }
    }

    fn clear_heartbeat_owner(&self, expected: &Arc<Agent>) {
        let mut owner = self.owner();
        if owner.as_ref().is_some_and(|current| Arc::ptr_eq(current, expected)) {
            *owner = None;
        }
    }

    fn owns_supervisor_process(agent: &Agent) -> bool {
        same_factory_session(agent.factory_session.as_deref())
            && agent.machine_id.as_deref()
                .is_none_or(|machine| machine == Agent::get_or_generate_machine_id())
            && (agent.pid == Some(crate::agent_id::get_cc_pid_for_mcp())
                || (agent.pid == Some(std::process::id())
                    && agent.ppid.is_none_or(|pid| pid == crate::agent_id::get_cc_pid_for_mcp())))
            && matches!(
                evaluate_liveness(agent, pid_alive, pid_matches_fingerprint),
                LivenessOutcome::Alive { fingerprint_checked: true, .. }
            )
    }

    /// This process is the live supervisor row's backend or harness, on this
    /// machine, and the row is the current registration with no recorded end.
    pub(crate) fn owns_current_supervisor(cas_root: &std::path::Path, agent: &Agent) -> bool {
        Self::owns_supervisor_process(agent)
            && cas_store::SqliteAgentStore::open(cas_root)
                .and_then(|store| store.current_supervisor_registration(agent)).unwrap_or(false)
    }

    fn can_adopt_heartbeat(&self, agent: &Agent) -> bool {
        agent.is_alive()
            && (agent.role != AgentRole::Supervisor
                || Self::owns_current_supervisor(&self.config.cas_root, agent))
            && !crate::cloud::shutdown::is_ended(&self.config.cas_root, agent).unwrap_or(true)
    }

    /// The supervisor row `id` is still this process's current registration.
    fn supervisor_continues(&self, id: &str) -> bool {
        open_agent_store(&self.config.cas_root)
            .ok()
            .and_then(|store| store.get(id).ok())
            .is_some_and(|row| row.role == AgentRole::Supervisor
                && Self::owns_current_supervisor(&self.config.cas_root, &row))
    }

    /// The supervisor row `id` is still the current registration of the live
    /// harness `pid`. Any harness on a shared socket: this daemon need not be
    /// its process.
    fn supervisor_continues_for_pid(&self, id: &str, pid: u32) -> bool {
        let root = &self.config.cas_root;
        let Some(row) = open_agent_store(root).ok().and_then(|store| store.get(id).ok()) else {
            return false;
        };
        let harness_runs = || {
            row.metadata
                .get(PPID_STARTTIME_KEY)
                .and_then(|start| start.parse::<u64>().ok())
                .map_or_else(
                    || pid_alive(pid),
                    |start| pid_matches_fingerprint(pid, start),
                )
        };
        row.role == AgentRole::Supervisor
            && row.is_alive()
            && row.machine_id.as_deref()
                .is_none_or(|machine| machine == Agent::get_or_generate_machine_id())
            && (row.pid == Some(pid) || (row.ppid == Some(pid) && harness_runs()))
            && matches!(
                evaluate_liveness(&row, pid_alive, pid_matches_fingerprint),
                LivenessOutcome::Alive { fingerprint_checked: true, .. }
            )
            && cas_store::SqliteAgentStore::open(root)
                .and_then(|store| store.current_supervisor_registration(&row)).unwrap_or(false)
            && !crate::cloud::shutdown::is_ended(root, &row).unwrap_or(true)
    }

    /// The registration an unbound daemon heartbeats for: its harness's own
    /// row, or the supervisor row this backend committed under that harness.
    fn adoptable_registration(
        &self,
        store: &dyn crate::store::AgentStore,
        harness: u32,
    ) -> Option<Agent> {
        let adoptable = |pid: u32| {
            store.get_by_pid(pid).ok().flatten().filter(|agent| self.can_adopt_heartbeat(agent))
        };
        adoptable(harness).or_else(|| {
            adoptable(std::process::id()).filter(|agent| agent.role == AgentRole::Supervisor)
        })
    }

    /// Send agent heartbeat to keep agent alive
    ///
    /// Agent registration is handled via Unix socket events from hooks.
    /// Heartbeat only sends keepalive for the registered agent.
    ///
    /// When agent_id is None (e.g. this daemon lost the socket race in factory
    /// mode), tries to adopt the agent by matching our Claude Code parent PID
    /// against agent records in the database.
    ///
    /// Retries up to 3 times with backoff on failure, since heartbeat
    /// failures under SQLite lock contention can cause workers to be
    /// incorrectly marked stale in multi-agent factory sessions.
    pub async fn send_agent_heartbeat(&self) {
        let mut presence = None;
        if let Ok(store) = open_agent_store(&self.config.cas_root) {
            if self.owner().is_none() {
                let our_cc_pid = crate::agent_id::get_cc_pid_for_mcp();

                if let Some(agent) = self.adoptable_registration(store.as_ref(), our_cc_pid) {
                    serve_stderr!(
                        "[Cassy] Adopted agent by PID match: {} (pid: {})",
                        agent.id.chars().take(8).collect::<String>(),
                        our_cc_pid
                    );
                    let mut sessions = self.pid_sessions.write().await;
                    let mut owner = self.owner();
                    if owner.is_none() {
                        sessions.insert(our_cc_pid, agent.id.clone());
                        *owner = Some(Arc::new(agent));
                    }
                }
            }

            let bound = self.owner().clone();
            if let Some(mut bound) = bound {
                if let Some(newest) = cas_factory_ops::daemon::newest_agent_for_identity(store.as_ref(), &bound)
                    && newest.id != bound.id
                    && self.can_adopt_heartbeat(&newest)
                {
                    let mut owner = self.owner();
                    if !owner.as_ref().is_some_and(|current| Arc::ptr_eq(current, &bound)) {
                        return;
                    }
                    tracing::info!(previous_agent_id = %bound.id, current_agent_id = %newest.id,
                        "switching heartbeat to newest agent registration");
                    bound = Arc::new(newest);
                    *owner = Some(bound.clone());
                }
                let id = &bound.id;
                let mut agent = match store.get(id) {
                    Ok(row) => row,
                    Err(error) => {
                        if matches!(error, cas_store::StoreError::NotFound(_)) {
                            self.clear_heartbeat_owner(&bound);
                        }
                        self.kick_cloud_presence(None).await;
                        return;
                    }
                };
                if agent.role != bound.role || (agent.role == AgentRole::Supervisor
                    && (!cas_store::same_registration(&bound, &agent)
                        || !Self::owns_supervisor_process(&agent)))
                {
                    self.clear_heartbeat_owner(&bound);
                    self.kick_cloud_presence(None).await;
                    return;
                }
                // The MCP server can outlive its client harness. Check the harness process before refreshing its heartbeat.
                {
                    let ended = supervisor_session_ended(&self.config.cas_root, &agent);
                    if !matches!(ended, Ok(false)) {
                        if ended.is_ok() {
                            self.clear_heartbeat_owner(&bound);
                        }
                        self.kick_cloud_presence(None).await;
                        return;
                    }
                    let short_id = id.chars().take(8).collect::<String>();
                    match evaluate_liveness(&agent, pid_alive, pid_matches_fingerprint) {
                        LivenessOutcome::NoPidRecorded => {
                            tracing::warn!(
                                agent_id = %short_id,
                                "Agent has no registered CC pid — liveness gate skipped \
                                 (cas-2749). Heartbeat continues; consider re-registering \
                                 the agent to activate the gate."
                            );
                        }
                        LivenessOutcome::Alive {
                            cc_pid,
                            fingerprint_checked: true,
                        } => {
                            let _ = cc_pid;
                        }
                        LivenessOutcome::Alive {
                            cc_pid,
                            fingerprint_checked: false,
                        } => {
                            tracing::warn!(
                                agent_id = %short_id,
                                cc_pid = cc_pid,
                                "Agent pid registered but no pid_starttime \
                                 fingerprint — falling back to pid-only liveness \
                                 (cas-ea46). Recycle the session to activate \
                                 PID-reuse protection."
                            );
                        }
                        LivenessOutcome::Dead {
                            cc_pid,
                            fingerprint_checked,
                        } => {
                            // Legacy Grok sessions can record an intermediary PID instead of the harness PID.
                            let live_pid = (agent.role != AgentRole::Supervisor)
                                .then(|| find_worker_pid(&RealProcessTable, &agent.name)).flatten();
                            if let Some(resolved) = live_pid {
                                tracing::warn!(
                                    agent_id = %short_id,
                                    registered_cc_pid = cc_pid,
                                    resolved_pid = resolved,
                                    fingerprint_checked = fingerprint_checked,
                                    "Registered harness PID dead/recycled but live \
                                     process found by agent name — continuing heartbeat \
                                     (cas-3e56)"
                                );
                                if let Some(start) = read_pid_starttime(resolved)
                                    && matches!(store.restamp_worker(&agent, resolved, start), Ok(true))
                                {
                                    agent.pid = Some(resolved);
                                    stamp_pid_fingerprint(&mut agent, resolved);
                                }
                            } else {
                                tracing::info!(
                                    agent_id = %short_id,
                                    cc_pid = cc_pid,
                                    fingerprint_checked = fingerprint_checked,
                                    "Harness client process is gone (or PID recycled to \
                                     a different process) — marking agent stale and stopping \
                                     heartbeat (cas-2749/cas-ea46/cas-3e56 liveness gate)"
                                );
                                let _ = store.mark_stale_registration(&agent);
                                self.clear_heartbeat_owner(&bound);
                                self.kick_cloud_presence(None).await;
                                return;
                            }
                        }
                    }
                }

                let mut succeeded = false;
                let mut terminal = false;
                for attempt in 0..3 {
                    match store.heartbeat_registration(&agent) {
                        Ok(owned) => {
                            succeeded = owned;
                            terminal = !owned;
                            break;
                        }
                        Err(e) => {
                            if attempt < 2 {
                                let delay = std::time::Duration::from_millis(
                                    100 * (1 + attempt as u64 * 2),
                                );
                                tokio::time::sleep(delay).await;
                            } else {
                                tracing::warn!(
                                    agent_id = %id.chars().take(8).collect::<String>(),
                                    error = %e,
                                    "Agent heartbeat failed after 3 attempts — \
                                     worker may be marked stale under DB contention"
                                );
                            }
                        }
                    }
                }
                if terminal {
                    self.clear_heartbeat_owner(&bound);
                } else if !succeeded {
                    tracing::error!(
                        agent_id = %id.chars().take(8).collect::<String>(),
                        "All heartbeat retries exhausted"
                    );
                }

                if succeeded {
                    presence = Some(Arc::new(agent));
                }
                if let Some(agent) = presence.clone() && self.current_cloud_login().is_some() {
                    let cas_root = self.config.cas_root.clone();
                    drop(tokio::task::spawn_blocking(move || {
                        let Some(report) =
                            crate::cloud::peer_claims::renew_agent_claims_if_due(&cas_root, &agent)
                        else {
                            return;
                        };
                        crate::cloud::peers::notify_idle_peer_capacity(&cas_root, &agent.id, || {
                            crate::tools::core::task::has_staffable_ready_work(&cas_root)
                        });
                        for (task, hold) in &report.conflicts {
                            tracing::warn!(
                                task = %task,
                                holder = %hold.describe(),
                                until = %hold.until(),
                                "cloud claim lost to a peer: this agent still holds the local lease, \
                                 but a session on another machine now holds the Cassy Cloud claim"
                            );
                        }
                    }));
                }
            }

            let daemon_id = format!("daemon-{:08x}", std::process::id());
            if let Err(e) = store.daemon_heartbeat(&daemon_id) {
                tracing::debug!(error = %e, "Daemon heartbeat failed");
            }
        }
        self.kick_cloud_presence(presence).await;
    }

    async fn run_heartbeat_worker(self: Arc<Self>, mut shutdown: tokio::sync::watch::Receiver<bool>) {
        let period = Duration::from_secs(30);
        let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                _ = shutdown.changed() => break,
                _ = interval.tick() => {
                    if self.shutdown.load(Ordering::SeqCst) { break; }
                    self.touch_binary_epoch();
                    self.send_agent_heartbeat().await;
                    let root = self.config.cas_root.clone();
                    tokio::task::spawn_blocking(move || {
                        crate::tools::service::close_continuation::recover(&root);
                        for error in crate::cloud::peer_mailbox::train_parks::reseal_adopted(&root) {
                            tracing::debug!(%error, "Train park re-seal deferred");
                        }
                    });
                    let root = self.config.cas_root.clone();
                    tokio::spawn(async move { crate::db_branch::fulfil_pending(&root).await });
                    drop(self.spawn_artifact_retention());
                }
            }
        }
    }

    fn spawn_artifact_retention(&self) -> Option<tokio::task::JoinHandle<()>> {
        (!cas_runtime::in_unit_test_process()).then(|| {
            let root = self.config.cas_root.clone();
            let idle = self.activity.is_idle();
            tokio::task::spawn_blocking(move || {
                crate::artifacts::retention::host::automatic(&root, idle);
            })
        })
    }

    /// Entity sync has its own scheduler: indexing, maintenance and telemetry
    /// may await slow work without consuming its timer. One cycle at a time.
    async fn run_cloud_sync_worker(
        self: Arc<Self>,
        mut interval: tokio::time::Interval,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
    ) {
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                _ = shutdown.changed() => {
                    if *shutdown.borrow() { break; }
                }
                _ = interval.tick() => {
                    if self.fresh_cloud_syncer().is_none() { continue; }
                    match self.run_cloud_sync().await {
                        Ok(result) => {
                            let mut status = self.status.write().await;
                            status.cloud_items_pushed += result.total_pushed();
                            status.cloud_items_pulled += result.total_pulled();
                            status.last_cloud_sync = Some(Utc::now());
                            if result.has_errors() { status.last_error = result.errors.first().cloned(); }
                        }
                        Err(error) => {
                            self.status.write().await.last_error = Some(format!("Cloud sync failed: {error}"));
                        }
                    }
                }
            }
        }
    }

    async fn run_cloud_quality_sync(&self) {
        let Some(syncer) = self.fresh_cloud_syncer() else { return; };
        match tokio::task::spawn_blocking(move || syncer.sync_quality_events(false)).await {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => tracing::warn!(target: "cas::sync", %error, "quality events sync failed (non-fatal)"),
            Err(error) => tracing::warn!(target: "cas::sync", %error, "quality events worker failed (non-fatal)"),
        }
    }

    async fn run_cloud_sync(&self) -> Result<SyncResult, CasError> {
        let syncer = self
            .fresh_cloud_syncer()
            .ok_or_else(|| CasError::Other("Cloud syncer not available".to_string()))?;

        let cas_root = self.config.cas_root.clone();

        // ureq performs synchronous network I/O.
        tokio::task::spawn_blocking(move || {
            let _lease = match crate::cloud::sync_lease::SyncLease::try_acquire(&cas_root) {
                Ok(Some(lease)) => lease,
                Ok(None) => {
                    tracing::debug!(target: "cas::sync", "cloud sync skipped: another syncer holds the store's lease");
                    return Ok(SyncResult::default());
                }
                Err(error) => {
                    return Err(CasError::Other(format!("cloud sync lease: {error}")));
                }
            };
            match maybe_mark_personal_scope_notice(&cas_root) {
                Ok(Some(notice)) => {
                    let msg = notice.message();
                    serve_stderr!("[Cassy] {msg}");
                    tracing::info!(target: "cas::sync", team_id = %notice.team_id, team_slug = %notice.team_slug, "{}", msg);
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!(
                        target: "cas::sync",
                        error = %e,
                        "could not persist personal-scope team availability notice"
                    );
                }
            }

            let store = open_store_local(&cas_root)?;
            let task_store = open_task_store_local(&cas_root)?;
            let rule_store = open_rule_store_local(&cas_root)?;
            let skill_store = open_skill_store_local(&cas_root)?;
            let spec_store = open_spec_store(&cas_root)?;
            let event_store = open_event_store(&cas_root)?;
            let prompt_store = open_prompt_store(&cas_root)?;
            let file_change_store = open_file_change_store(&cas_root)?;
            let commit_link_store = open_commit_link_store(&cas_root)?;

            let sessions = get_sessions_for_sync(&cas_root, syncer.queue());

            syncer.sync_with_sessions(
                store.as_ref(),
                task_store.as_ref(),
                rule_store.as_ref(),
                skill_store.as_ref(),
                spec_store.as_ref(),
                event_store.as_ref(),
                prompt_store.as_ref(),
                file_change_store.as_ref(),
                commit_link_store.as_ref(),
                &sessions,
            )
        })
        .await
        .map_err(|e| CasError::Other(format!("Task join error: {e}")))?
    }

    /// Trigger immediate cloud sync (ignores idle check)
    pub async fn trigger_cloud_sync(&self) -> Result<SyncResult, CasError> {
        let result = self.run_cloud_sync().await;
        self.run_cloud_quality_sync().await;
        result
    }
}

/// How long shutdown waits for the entity-sync worker's in-flight cycle.
const CLOUD_WORKER_STOP_WAIT: Duration = Duration::from_secs(15);

fn init_cloud_syncer(cas_root: &std::path::Path) -> Option<Arc<CloudSyncer>> {
    let cloud_config = CloudConfig::load_from_cas_dir(cas_root).ok()?;
    cloud_config.validate_team_only().ok()?;

    if !cloud_config.is_logged_in() {
        return None;
    }

    let queue = SyncQueue::open(cas_root).ok()?;
    let _ = queue.init();

    Some(Arc::new(CloudSyncer::new(
        Arc::new(queue),
        cloud_config,
        CloudSyncerConfig::default(),
    )))
}

fn init_cloud_coordinator(cas_root: &std::path::Path) -> Option<CloudCoordinator> {
    let cloud_config = CloudConfig::load_from_cas_dir(cas_root).ok()?;
    let canonical_id = crate::cloud::resolve_canonical_id(cas_root);
    CloudCoordinator::new(cloud_config).ok().map(|coordinator| {
        coordinator
            .with_canonical_id(canonical_id)
            .with_machine_label(Some(crate::cloud::peers::machine_label_for(cas_root)))
    })
}

fn init_code_watcher(config: &EmbeddedDaemonConfig) -> Option<Arc<std::sync::Mutex<CodeWatcher>>> {
    if !config.index_code {
        return None;
    }

    let watch_paths = if config.code_watch_paths.is_empty() {
        vec![cas_factory_ops::daemon::indexing::code_project_root(&config.cas_root)]
    } else {
        config.code_watch_paths.clone()
    };

    let watcher_config = WatcherConfig {
        watch_paths,
        extensions: config.code_extensions.clone(),
        debounce_ms: config.code_debounce_ms,
        ignore_patterns: config.code_exclude_patterns.clone(),
    };

    let mut watcher = CodeWatcher::new(watcher_config);

    // Register before walking the tree. Changes during the walk are then in
    // either the snapshot or the event stream, never in an unobserved gap.
    let scan_paths = watcher.watch_paths().to_vec();
    let extensions = config.code_extensions.clone();
    let excludes = config.code_exclude_patterns.clone();
    if let Err(e) = watcher.start_with_initial_scan(|| {
        cas_factory_ops::daemon::indexing::collect_source_files(&scan_paths, &extensions, &excludes)
    }) {
        serve_stderr!("[Cassy] Failed to start code watcher: {e}");
        return None;
    }

    serve_stderr!("[Cassy] Code watcher started");
    Some(Arc::new(std::sync::Mutex::new(watcher)))
}

fn get_sessions_for_sync(
    cas_root: &std::path::Path,
    queue: &SyncQueue,
) -> Vec<crate::types::Session> {
    let since = queue
        .get_metadata("last_session_push_at")
        .ok()
        .flatten()
        .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|| Utc::now() - chrono::Duration::days(30));

    // SqliteStore::open expects the Cassy directory path, not cas.db.
    let sqlite_store = match SqliteStore::open(cas_root) {
        Ok(store) => store,
        Err(_) => return Vec::new(),
    };

    sqlite_store.list_sessions_since(since).unwrap_or_default()
}

/// Spawn the embedded daemon as a background task
pub fn spawn_daemon(
    config: EmbeddedDaemonConfig,
) -> (Arc<EmbeddedDaemon>, tokio::task::JoinHandle<()>) {
    let daemon = Arc::new(EmbeddedDaemon::new(config));
    let daemon_clone = Arc::clone(&daemon);

    let handle = tokio::spawn(async move {
        if let Err(e) = daemon_clone.run().await {
            serve_stderr!("Embedded daemon error: {e}");
        }
    });

    (daemon, handle)
}

#[cfg(test)]
#[path = "daemon_tests/tests.rs"]
mod tests;
