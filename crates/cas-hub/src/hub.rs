//! Machine-local Commander hub.
//!
//! The binding security and multiplexing contract lives in
//! `docs/specs/2026-08-08-commander-security-architecture.md`.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, mpsc};

use crate::store::open_agent_store;
use self::factory_wire::{DaemonMessage, EndedSession, SessionEndOutcome, SessionInfo};

mod accounts;
mod attention;
mod auth;
#[cfg(feature = "test-support")]
pub mod connector;
#[cfg(not(feature = "test-support"))]
mod connector;
mod death;
mod discovery;
mod events;
pub mod factory_hooks;
#[cfg(feature = "test-support")]
pub mod factory_wire;
#[cfg(not(feature = "test-support"))]
mod factory_wire;
mod connection_recovery;
mod identity;
pub mod idle_sync;
pub mod observation;
pub mod launch_env;
pub mod open_files;
pub mod operator_inbox;
pub mod projects;
mod runtime;
mod runtime_hooks;
pub mod secret_auto_delete;
mod chunk_assets;
#[cfg(feature = "test-support")]
pub mod server;
#[cfg(not(feature = "test-support"))]
mod server;
mod session_account;
pub use session_account::SessionUsage;
pub mod state;
mod tailscale;
#[cfg(any(test, feature = "test-support"))]
mod test_fixtures;
#[cfg(test)]
mod tests;
mod visual_pages;
pub mod usage;
mod worker_gate;

pub use attention::spawn_attention_enricher;
pub use server::secret_request::{find_saved_secret, save_secret};
pub use server::gateway_accounts::{
    GatewayInventory, HubAccount, SharedQuota, effective_gateway_settings, inventory_for_cli,
    inventory_with, machine_gateway_enabled, provider_quota, quota_on, shared_quota,
};
pub use auth::{
    AUDIT_HEALTH_FILE, AUDIT_LOG_FILE, AuditHealth, AuditWriterReport, AuthRefusal, AuthStoreUnavailable,
    audit_writer_report,
    paired_browsers, read_audit_health,
};
pub use auth::{
    AccountEnrollment, InstallationAction, InstallationProof, AuthContext, AuthStore, DeviceCredential, DeviceSession, DeviceSummary, LeaseSummary,
    PairingExchange, PairingExchangeError, PairingInvitation, PairingPrefill, PreviewWindow, PublicJwk, Scope,
    WsTicket, required_scope,
};
pub use auth::PairingInvitationTarget;
#[cfg(any(test, feature = "test-support"))]
pub use death::diagnose_disconnect;
#[cfg(all(feature = "test-support", target_os = "linux"))]
pub use accounts::catalog;
#[cfg(feature = "test-support")]
pub use accounts::catalog_from;
#[cfg(feature = "test-support")]
pub use server::gateway_accounts::quotas;
pub use connector::DaemonConnector;
pub use death::{DaemonExitEvidenceStore, DaemonExitReceipt, DaemonIdentity};
#[cfg(unix)]
pub use death::{supervise_forked_daemon, supervise_spawned_daemon};
#[cfg(unix)]
pub use death::reap_spawned_daemon;
pub use discovery::{CloudDeviceSuggestion, load_cloud_device_suggestions};
pub use events::{
    AttentionAction, AttentionEnrichment, AttentionSeverity, MachineEvent, MachineEventBus,
    MachineEventKind, SessionAttentionContext,
};
pub use identity::{MachineIdentity, MachineIdentityStore};
pub use runtime::{
    HubInstanceLock, HubLockHolder, HubLockOwner, HubProcessRecord, HubRuntimePaths,
    processes_holding_file,
};
pub use runtime_hooks::{HubRuntimeHooks, UsageReading, install_runtime_host};
pub use server::{DaemonSupervisor, EndSessionReceiptOutcome, factory_daemon_args};
pub use server::{HubState, router, watch_theme};
#[cfg(feature = "test-support")]
pub use server::artifact_proxy;
pub use server::commander_capture_asset;
pub use visual_pages::{scene_csp, scene_wrapper, scene_wrapper_csp};
pub use runtime::process_command;
pub use state::ensure_private_dir;
pub use tailscale::{TailscaleServeManager, TailscaleServeReceipt};
pub use worker_gate::WorkerGate;
#[cfg(any(test, feature = "test-support"))]
pub use test_fixtures::{private_tempdir, public_jwk, sign_dpop};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MachineTransport {
    pub kind: String,
    pub public_url: Option<String>,
}

impl Default for MachineTransport {
    fn default() -> Self {
        Self {
            kind: "loopback".to_owned(),
            public_url: None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MachineMetadata {
    pub transport: MachineTransport,
    pub cloud_devices: Vec<CloudDeviceSuggestion>,
}

pub const HUB_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_HUB_PORT: u16 = 4173;
pub const DEFAULT_VIEWER_QUEUE_CAPACITY: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HubAction {
    Health,
    MachineRead,
    SessionRead,
    PaneRead,
    Mutation,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubRequest {
    pub action: HubAction,
    pub origin: Option<String>,
}

impl HubRequest {
    pub fn health() -> Self {
        Self {
            action: HubAction::Health,
            origin: None,
        }
    }

    pub fn sessions(origin: Option<&str>) -> Self {
        Self {
            action: HubAction::SessionRead,
            origin: origin.map(str::to_owned),
        }
    }

    pub fn mutation(origin: Option<&str>) -> Self {
        Self {
            action: HubAction::Mutation,
            origin: origin.map(str::to_owned),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthorizationDecision {
    Allow,
    Deny,
}

impl AuthorizationDecision {
    pub fn is_allowed(self) -> bool {
        self == Self::Allow
    }

    pub fn is_denied(self) -> bool {
        self == Self::Deny
    }
}

/// H2 replaces this policy with DPoP/scoped authorization. H1 deliberately
/// defines only the enforcement seam and never mints temporary credentials.
pub trait HubAuthorizer: Send + Sync + 'static {
    fn authorize(&self, request: &HubRequest) -> AuthorizationDecision;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct PreAuthAuthorizer;

impl HubAuthorizer for PreAuthAuthorizer {
    fn authorize(&self, request: &HubRequest) -> AuthorizationDecision {
        if request.action == HubAction::Health {
            AuthorizationDecision::Allow
        } else {
            AuthorizationDecision::Deny
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportSecurity {
    Plaintext,
    Tls13,
    TrustedLoopbackTlsProxy,
}

pub fn validate_control_bind(addr: SocketAddr, transport: TransportSecurity) -> Result<()> {
    match transport {
        TransportSecurity::Plaintext if !addr.ip().is_loopback() => {
            anyhow::bail!("plaintext Commander hub control is restricted to loopback")
        }
        TransportSecurity::TrustedLoopbackTlsProxy if !addr.ip().is_loopback() => {
            anyhow::bail!("the hub behind a TLS proxy must itself bind loopback")
        }
        _ => Ok(()),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
// Public health stays readiness plus the running build, so a page can tell its
// hub was replaced. Installation capability discovery requires an invitation
// commitment at /v1/auth/pairing/protocol.
pub struct HealthResponse {
    pub schema_version: u32,
    pub ready: bool,
    pub build: String,
}

impl HealthResponse {
    pub fn ready() -> Self {
        Self {
            schema_version: HUB_SCHEMA_VERSION,
            ready: true,
            build: cas_types::CAS_VERSION.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyFrame {
    pub bytes: Vec<u8>,
    pub pane_id: Option<String>,
    pub kind: ProxyFrameKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyFrameKind {
    Output,
    PaneKeyframe,
    Other,
}

pub fn proxy_frame(message: DaemonMessage) -> ProxyFrame {
    let pane_id = match &message {
        DaemonMessage::Output { pane_id, .. }
        | DaemonMessage::PaneKeyframe { pane_id, .. }
        | DaemonMessage::ScrollbackPage { pane_id, .. }
        | DaemonMessage::PaneExited { pane_id, .. }
        | DaemonMessage::PaneRemoved { pane_id } => Some(pane_id.clone()),
        DaemonMessage::PaneAdded { pane } => Some(pane.id.clone()),
        _ => None,
    };
    let kind = match &message {
        DaemonMessage::Output { .. } => ProxyFrameKind::Output,
        DaemonMessage::PaneKeyframe { .. } => ProxyFrameKind::PaneKeyframe,
        _ => ProxyFrameKind::Other,
    };
    ProxyFrame {
        bytes: serde_json::to_vec(&message).expect("DaemonMessage must serialize"),
        pane_id,
        kind,
    }
}

struct Viewer {
    panes: HashSet<String>,
    tx: mpsc::Sender<ProxyFrame>,
    lagged: Arc<AtomicU64>,
}

#[derive(Default)]
struct SessionFanout {
    upstream_starts: usize,
    snapshot: Option<ProxyFrame>,
    viewers: HashMap<usize, Viewer>,
}

#[derive(Default)]
struct MultiplexerState {
    sessions: HashMap<String, SessionFanout>,
}

#[derive(Clone)]
pub struct SessionMultiplexer {
    capacity: usize,
    next_viewer_id: Arc<AtomicUsize>,
    state: Arc<Mutex<MultiplexerState>>,
}

impl SessionMultiplexer {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            next_viewer_id: Arc::new(AtomicUsize::new(1)),
            state: Arc::new(Mutex::new(MultiplexerState::default())),
        }
    }

    pub async fn subscribe<I, S>(&self, session: &str, panes: I) -> ViewerReceiver
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let viewer_id = self.next_viewer_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel(self.capacity);
        let lagged = Arc::new(AtomicU64::new(0));
        let mut state = self.state.lock().await;
        let fanout = state
            .sessions
            .entry(session.to_owned())
            .or_insert_with(|| SessionFanout {
                upstream_starts: 1,
                snapshot: None,
                viewers: HashMap::new(),
            });
        let snapshot = fanout.snapshot.clone();
        fanout.viewers.insert(
            viewer_id,
            Viewer {
                panes: panes.into_iter().map(Into::into).collect(),
                tx,
                lagged: lagged.clone(),
            },
        );
        if let Some(snapshot) = snapshot {
            let _ = fanout
                .viewers
                .get(&viewer_id)
                .expect("viewer was just inserted")
                .tx
                .try_send(snapshot);
        }
        ViewerReceiver {
            rx,
            lagged,
            viewer_id,
            session: session.to_owned(),
            state: self.state.clone(),
        }
    }

    pub async fn publish(&self, session: &str, frame: ProxyFrame) -> Result<()> {
        let state = self.state.lock().await;
        let Some(fanout) = state.sessions.get(session) else {
            anyhow::bail!("session '{session}' has no upstream fan-out")
        };
        for viewer in fanout.viewers.values() {
            if frame
                .pane_id
                .as_ref()
                .is_some_and(|pane| !viewer.panes.is_empty() && !viewer.panes.contains(pane))
            {
                continue;
            }
            match viewer.tx.try_send(frame.clone()) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => {
                    viewer.lagged.fetch_add(1, Ordering::Relaxed);
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {}
            }
        }
        Ok(())
    }

    pub async fn publish_snapshot(&self, session: &str, frame: ProxyFrame) -> Result<()> {
        {
            let mut state = self.state.lock().await;
            let Some(fanout) = state.sessions.get_mut(session) else {
                anyhow::bail!("session '{session}' has no upstream fan-out")
            };
            fanout.snapshot = Some(frame.clone());
        }
        self.publish(session, frame).await
    }

    /// End the dead upstream's viewers and discard its cached Welcome. A
    /// replacement must establish its own stream and authoritative snapshot.
    async fn retire_session(&self, session: &str) {
        self.state.lock().await.sessions.remove(session);
    }

    pub async fn upstream_start_count(&self, session: &str) -> usize {
        self.state
            .lock()
            .await
            .sessions
            .get(session)
            .map_or(0, |fanout| fanout.upstream_starts)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewerRecvError {
    Lagged { skipped: u64 },
    Closed,
}

pub struct ViewerReceiver {
    rx: mpsc::Receiver<ProxyFrame>,
    lagged: Arc<AtomicU64>,
    viewer_id: usize,
    session: String,
    state: Arc<Mutex<MultiplexerState>>,
}

impl ViewerReceiver {
    #[cfg(feature = "test-support")]
    pub fn try_recv_frame(&mut self) -> Result<ProxyFrame, mpsc::error::TryRecvError> {
        self.rx.try_recv()
    }

    pub async fn recv(&mut self) -> std::result::Result<ProxyFrame, ViewerRecvError> {
        let skipped = self.lagged.swap(0, Ordering::Relaxed);
        if skipped > 0 {
            // A queued terminal delta is no longer meaningful after any gap.
            // Discard the bounded backlog so the caller can request a fresh
            // authoritative keyframe instead of rendering seconds of stale IO.
            while self.rx.try_recv().is_ok() {}
            return Err(ViewerRecvError::Lagged { skipped });
        }
        self.rx.recv().await.ok_or(ViewerRecvError::Closed)
    }

    pub fn try_recv(&mut self) -> std::result::Result<ProxyFrame, ViewerRecvError> {
        let skipped = self.lagged.swap(0, Ordering::Relaxed);
        if skipped > 0 {
            while self.rx.try_recv().is_ok() {}
            return Err(ViewerRecvError::Lagged { skipped });
        }
        self.rx.try_recv().map_err(|_| ViewerRecvError::Closed)
    }
}

impl Drop for ViewerReceiver {
    fn drop(&mut self) {
        let state = self.state.clone();
        let session = self.session.clone();
        let viewer_id = self.viewer_id;
        if let Ok(mut state) = state.try_lock() {
            if let Some(fanout) = state.sessions.get_mut(&session) {
                fanout.viewers.remove(&viewer_id);
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum ProcessExit {
    Code(i32),
    Signal(i32),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(test, derive(schemars::JsonSchema), schemars(deny_unknown_fields))]
pub enum DaemonDeathCause {
    CleanExit {
        code: i32,
    },
    ExitCode {
        code: i32,
    },
    Signal {
        signal: i32,
        name: Option<String>,
        core_dumped: Option<bool>,
    },
    TransportLost,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(test, derive(schemars::JsonSchema), schemars(deny_unknown_fields))]
pub struct DaemonDeathDiagnostic {
    pub cause: DaemonDeathCause,
    pub next_action: String,
}

pub fn diagnose_daemon_death(
    exit: Option<ProcessExit>,
    core_dumped: Option<bool>,
) -> DaemonDeathDiagnostic {
    let cause = match exit {
        Some(ProcessExit::Code(0)) => DaemonDeathCause::CleanExit { code: 0 },
        Some(ProcessExit::Code(code)) => DaemonDeathCause::ExitCode { code },
        Some(ProcessExit::Signal(signal)) => DaemonDeathCause::Signal {
            signal,
            name: signal_name(signal).map(str::to_owned),
            core_dumped,
        },
        None => DaemonDeathCause::Unknown,
    };
    let next_action = match &cause {
        DaemonDeathCause::Signal { signal: 4, .. } => {
            "Replace this Cassy binary with the portable release artifact for this machine, then \
             restart the factory session; preserve the daemon log and core dump for diagnosis."
        }
        _ => {
            "Inspect the factory daemon log and session metadata; do not infer a cause from a \
             closed socket alone."
        }
    };
    DaemonDeathDiagnostic {
        cause,
        next_action: next_action.into(),
    }
}

fn signal_name(signal: i32) -> Option<&'static str> {
    match signal {
        4 => Some("SIGILL"),
        6 => Some("SIGABRT"),
        9 => Some("SIGKILL"),
        11 => Some("SIGSEGV"),
        15 => Some("SIGTERM"),
        _ => None,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum DaemonLiveness {
    Live,
    StaleMetadata,
    MissingEndpoint,
}

/// Which supervisor leads a project, and when an unrenewed lead passes on.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct HubCrown {
    pub holder: String,
    pub machine: String,
    pub renewed_at: chrono::DateTime<chrono::Utc>,
    pub passes_at: chrono::DateTime<chrono::Utc>,
    /// The holder is this session's own supervisor.
    pub held_by_session: bool,
}

/// The remote supervisor a worker-only daemon serves. Keep train credentials local.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(test, derive(schemars::JsonSchema), schemars(deny_unknown_fields))]
pub struct WorkerHostOwner {
    pub machine: String,
    pub session: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(test, derive(schemars::JsonSchema), schemars(deny_unknown_fields))]
pub struct HubSession {
    /// The queue owns notification IDs independently of feed enrollment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notification_head: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feed_project_id: Option<String>,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_host: Option<WorkerHostOwner>,
    /// The live supervisor's fingerprinted MCP daemon epoch, not the hub binary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_version: Option<String>,
    /// When that MCP process started, so its build has been loaded since then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_loaded_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Installed CLI on this machine; may be newer than a connected MCP server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_version: Option<String>,
    /// When that installed CLI was put in place on this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    pub mcp_reload_needed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supervisor_build: Option<crate::factory_binary_skew::SupervisorBuildBadge>,
    /// The project crown as this session's machine last saw it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crown: Option<HubCrown>,
    /// The recorded supervisor harness, normalized to its backend name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    /// Supervisor model ID or display name, including its model version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Recorded identities for this session. `workers` remains a name list.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<crate::agent_model::AgentModel>,
    /// Local account-file identity for the recorded selector. Only exposed
    /// through the session:read-authorized session catalog, never credentials.
    /// Legacy registrations without a proven selector remain unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_email: Option<String>,
    /// The supervisor's account as `GET /v1/accounts` keys it, e.g. `claude:main`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// `gateway` when the supervisor's model traffic goes through the home
    /// gateway, as its own registration recorded; absent when it runs direct.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supervisor_route: Option<String>,
    /// That account's usage from the sources `cas limits` reads (the home
    /// gateway's quota when this machine has one), reused for seconds. Absent when the account is unknown or the session is stopped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<SessionUsage>,
    /// Canonical project identity, falling back to the main project's folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Human project name for Commander: `[project] display_name`, else the
    /// main project's folder name; never the canonical id (cas-6f79).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
    /// This machine answered the local catalog. A dormant session's daemon
    /// may be dead while its machine remains online; those are separate facts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_online: Option<bool>,
    pub project_dir: Option<String>,
    pub supervisor: String,
    pub workers: Vec<String>,
    pub epic_id: Option<String>,
    pub ws_port: Option<u16>,
    pub liveness: DaemonLiveness,
    /// True when the session metadata remains but its registered supervisor
    /// is no longer live. Dormant sessions are hidden from Commander by
    /// default, but can be revealed for recovery.
    #[serde(default)]
    pub dormant: bool,
    /// The session's existing standby marker; cleared by the resume flow.
    #[serde(default)]
    pub standby: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<SessionEndOutcome>,
    /// Hub-owned navigation preference; the session and its history remain readable.
    #[serde(default)]
    pub dismissed: bool,
    /// When the session last did anything (cas-55a4): its newest queue row,
    /// Commander-facing or not. Lets Commander tell apart several live
    /// sessions of one project and show activity for a session that has not
    /// written to Commander yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity_at: Option<String>,
    /// Who that newest row was from and to, e.g. `supervisor → worker-1`.
    /// Never the row's content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity: Option<String>,
    /// When the session started (its metadata's `created_at`). Commander
    /// marks the newest of a project's sessions as most recent when none of
    /// them has activity yet (cas-6acf).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    /// The project's Cassy Cloud identity (cas-eaa3), the `project_id`
    /// Explorer filters on, so Commander's app switcher opens Explorer on
    /// this project. Absent when the project has no cloud identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_project_id: Option<String>,
    #[serde(skip)]
    pub daemon_identity: Option<DaemonIdentity>,
}

pub trait SessionReadModel: Clone + Send + Sync + 'static {
    fn list_sessions(&self) -> Result<Vec<HubSession>>;

    /// The `cas` binary installed on this machine, which a hub restart would
    /// run. A long-lived hub compares it with its own compiled version so
    /// Commander can say which process is old (cas-d786).
    fn installed_version(&self) -> Option<String> {
        None
    }

    /// Restart this machine's hub on the installed binary. Only the machine's
    /// real catalog owns a hub process, so the default refuses.
    fn restart_hub(&self) -> Result<()> {
        anyhow::bail!("this hub cannot restart itself")
    }
}

/// The command that restarts this machine's hub on `program` at the address
/// it already listens on: the lifecycle path `cas update` takes.
pub fn hub_restart_command(program: &std::path::Path, bind: &str, port: u16) -> crate::bounded_process::Command {
    let mut command = crate::bounded_process::Command::new(program);
    command.args(["hub", "restart", "--bind", bind, "--port"]).arg(port.to_string());
    command
}

/// The machine's real session catalog, read from session files and each
/// project's agent registry.
///
/// Every pass reads the agent registry (`<project>/.cas/cas.db`) of every
/// listed session. Before cas-e335 each pass opened that database and the
/// last store drop closed it again, once a second per project. On macOS a
/// close (`sqlite3WalClose`) racing a reopen (`sqlite3BtreeOpen`) of the same
/// file deadlocked inside SQLite's unix VFS and wedged the hub. `shared_db`
/// now owns every close, and the model also holds one registry handle per
/// listed project while that project has a listed session, so the hub's
/// registries never go idle and are never swept.
#[derive(Clone, Default)]
pub struct LocalSessionReadModel {
    hooks: HubRuntimeHooks,
    registries: Arc<std::sync::Mutex<HashMap<std::path::PathBuf, PinnedRegistry>>>,
    /// Last activity per session, read at most once per
    /// [`LAST_ACTIVITY_TTL`] so a device's five-second catalog refresh does
    /// not query every project's queue each time.
    activity: Arc<std::sync::Mutex<HashMap<String, CachedActivity>>>,
    versions: Arc<std::sync::Mutex<HashMap<std::path::PathBuf, CachedVersions>>>,
}

const MCP_VERSION_TTL: std::time::Duration = std::time::Duration::from_secs(10);

#[derive(Clone)]
pub struct CachedVersions {
    pub read_at: std::time::Instant,
    pub snapshot: Option<(crate::factory_binary_skew::Snapshot, Option<String>)>,
    pub installed_at: Option<chrono::DateTime<chrono::Utc>>,
    /// The MCP front reports' directory stamp when read. A reload starts a new
    /// front, so a changed stamp means this snapshot predates it (cas-8c4f).
    pub fronts: Option<std::time::SystemTime>,
}

/// When any MCP front last reported; it changes whenever a new MCP process serves.
pub fn mcp_fronts_stamp(cas_root: &std::path::Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(cas_root.join("mcp-fronts")).and_then(|meta| meta.modified()).ok()
}

/// How long a session's last activity is reused before it is read again.
const LAST_ACTIVITY_TTL: std::time::Duration = std::time::Duration::from_secs(10);

#[derive(Clone)]
struct CachedActivity {
    read_at: std::time::Instant,
    activity: Option<(String, String)>,
}

impl std::fmt::Debug for LocalSessionReadModel {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let pinned = self
            .registries
            .lock()
            .map(|registries| registries.len())
            .unwrap_or_default();
        formatter
            .debug_struct("LocalSessionReadModel")
            .field("pinned_registries", &pinned)
            .finish()
    }
}

/// One project's agent registry, held open across catalog passes.
struct PinnedRegistry {
    _store: Arc<dyn crate::store::AgentStore>,
    /// Identity of `cas.db` when the handle was opened. A database replaced or
    /// deleted underneath the hub is reopened instead of read stale.
    identity: Option<FileIdentity>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    device: u64,
    inode: u64,
}

fn file_identity(path: &std::path::Path) -> Option<FileIdentity> {
    let metadata = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(FileIdentity {
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        Some(FileIdentity {
            device: 0,
            inode: 0,
        })
    }
}

/// How long a project's resolved cloud identity is reused. Resolution may
/// run `git` (the remote step of the canonical-id chain), and the session list
/// is polled, so each project resolves at most once per interval.
const CLOUD_PROJECT_ID_TTL: std::time::Duration = std::time::Duration::from_secs(600);

/// A project's Cassy Cloud identity for Commander's Explorer link (cas-eaa3):
/// the same canonical id sync pushes under (config pin, git remote, then
/// folder name). The opaque path-hash fallback names no Explorer project, so
/// it is not reported.
pub fn cloud_project_id(cas_root: &std::path::Path) -> Option<String> {
    type Cache = std::sync::Mutex<HashMap<std::path::PathBuf, (std::time::Instant, Option<String>)>>;
    static CACHE: std::sync::OnceLock<Cache> = std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some((at, id)) = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(cas_root)
        && at.elapsed() < CLOUD_PROJECT_ID_TTL
    {
        return id.clone();
    }
    let id = crate::cloud::resolve_canonical_id_with_source(cas_root)
        .filter(|(_, source)| *source != crate::cloud::CanonicalIdSource::PathHash)
        .map(|(id, _)| id);
    cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(cas_root.to_path_buf(), (std::time::Instant::now(), id.clone()));
    id
}

/// The project's human name: a non-empty `[project] display_name` in
/// `<cas_root>/config.toml`, else the main project's folder name. The
/// canonical id is a grouping key, never a label (cas-6f79).
pub fn project_display_name(cas_root: &std::path::Path) -> Option<String> {
    let configured = crate::config::read_cached_text(&cas_root.join("config.toml"))
        .ok()
        .and_then(|content| toml::from_str::<toml::Value>(&content).ok())
        .and_then(|parsed| {
            parsed
                .get("project")?
                .get("display_name")?
                .as_str()
                .map(|name| name.trim().to_string())
        })
        .filter(|name| !name.is_empty());
    configured.or_else(|| {
        cas_root
            .parent()?
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
    })
}

fn session_cas_root(session: &SessionInfo) -> Option<std::path::PathBuf> {
    let project_dir = session.metadata.project_dir.as_deref()?;
    crate::store::project_cas_root(std::path::Path::new(project_dir))
}

#[cfg(feature = "test-support")]
impl LocalSessionReadModel {
    pub fn pinned_registry_count(&self) -> usize {
        self.registries.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).len()
    }

    pub fn cached_versions(&self) -> std::sync::MutexGuard<'_, HashMap<std::path::PathBuf, CachedVersions>> {
        self.versions.lock().unwrap()
    }
}

impl LocalSessionReadModel {
    pub fn with_hooks(hooks: HubRuntimeHooks) -> Self {
        Self { hooks, ..Self::default() }
    }

    /// Project discovered sessions onto the wire shape, holding each listed
    /// project's registry open for the whole pass and until the project stops
    /// being listed.
    pub fn project(&self, sessions: &[SessionInfo]) -> Vec<HubSession> {
        self.pin_registries(sessions);
        sessions
            .iter()
            .map(|session| {
                let mut projected = project_session(session, &self.hooks);
                let cas_root = session_cas_root(session);
                projected.standby = cas_root.as_deref()
                    .is_some_and(|root| crate::factory_standby::active(root, &session.name));
                if let Some(queue) = cas_root.as_deref()
                    .and_then(|root| cas_store::SqlitePromptQueueStore::open(root).ok())
                    && let Ok((id, head)) = queue.commander_database()
                {
                    projected.database_id = Some(id);
                    projected.notification_head = Some(head);
                    projected.feed_project_id = queue.operator_feed_binding().ok().flatten().map(|feed| feed.project_id);
                }
                projected.cloud_project_id = cas_root.as_deref().and_then(cloud_project_id);
                projected.project = projected.cloud_project_id.clone().or_else(|| {
                    cas_root
                        .as_deref()?
                        .parent()?
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                });
                projected.project_name = cas_root.as_deref().and_then(project_display_name);
                projected.crown = cas_root.as_deref()
                    .and_then(|root| crate::cloud::crown::session_view(root, &session.name))
                    .map(|view| HubCrown {
                        holder: view.holder.name,
                        machine: view.holder.machine,
                        renewed_at: view.holder.renewed_at,
                        passes_at: view.holder.expires_at,
                        held_by_session: view.mine,
                    });
                if !projected.dormant && projected.liveness == DaemonLiveness::Live
                    && let Some(root) = cas_root.as_deref()
                {
                    let CachedVersions { snapshot, installed_at, .. } = self.mcp_versions(root);
                    let matches = snapshot.as_ref().map_or_else(Vec::new, |(snapshot, _)| {
                        projected.installed_version = Some(snapshot.installed.clone()).filter(|version| version != "unknown");
                        projected.installed_at = installed_at.filter(|_| projected.installed_version.is_some());
                        snapshot.supervisor_servers(&session.name, &projected.supervisor)
                    });
                    let server = match matches.as_slice() { [server] => Some(*server), _ => None };
                    projected.supervisor_build = Some(crate::factory_binary_skew::supervisor_runtime(root, &session.metadata, server).badge());
                    // Reconnecting can briefly leave two live MCP processes.
                    // Different observations are unknown, never an arbitrary version.
                    projected.mcp_version = matches.first().and_then(|server| server.version.clone())
                        .filter(|version| matches.iter().all(|server| server.version.as_ref() == Some(version)));
                    projected.mcp_loaded_at = projected.mcp_version.as_ref().and(matches.as_slice().first())
                        .filter(|_| matches.len() == 1)
                        .and_then(|server| crate::factory_binary_skew::process_started_at(server.pid));
                    if let Some(server) = server
                        && server.version.as_deref().is_some_and(|version| !version.trim().is_empty() && version != "unknown")
                        && let Some(installed) = projected.installed_version.as_deref()
                    {
                        projected.mcp_reload_needed = !server.is_installed_build(installed, snapshot.as_ref().and_then(|(_, build)| build.as_deref()));
                    }
                }
                if let Some((at, label)) = self.last_activity(session) {
                    projected.last_activity_at = Some(at);
                    projected.last_activity = Some(label);
                }
                projected
            })
            .collect()
    }

    fn project_with_ends(&self, sessions: &[SessionInfo], ended: Vec<EndedSession>) -> Vec<HubSession> {
        let mut rows = self.project(sessions);
        for receipt in ended {
            // A same-name replacement owns the conversation; old receipts cannot end it.
            if sessions.iter().any(|session| session.name == receipt.metadata.name
                && session.metadata.created_at != receipt.metadata.created_at) {
                continue;
            }
            rows.retain(|row| row.name != receipt.metadata.name);
            let recorded = SessionInfo {
                name: receipt.metadata.name.clone(),
                metadata: receipt.metadata.clone(),
                is_running: false,
                socket_exists: false,
            };
            let identity = project_session(&recorded, &self.hooks);
            let cas_root = session_cas_root(&recorded);
            let project = cas_root.as_deref().and_then(|root| {
                cloud_project_id(root).or_else(|| {
                    root.parent()?.file_name().map(|name| name.to_string_lossy().into_owned())
                })
            });
            let project_name = cas_root.as_deref().and_then(project_display_name);
            rows.push(HubSession {
                name: receipt.metadata.name,
                worker_host: identity.worker_host,
                mcp_version: None,
                mcp_loaded_at: None,
                installed_version: None,
                installed_at: None,
                mcp_reload_needed: false,
                supervisor_build: None,
                crown: None,
                harness: identity.harness,
                model: identity.model,
                effort: identity.effort,
                agents: identity.agents,
                account_email: identity.account_email,
                account: None,
                supervisor_route: None,
                usage: None,
                project,
                project_name,
                machine_online: Some(false),
                project_dir: receipt.metadata.project_dir,
                supervisor: receipt.metadata.supervisor.name,
                workers: receipt.ended.orphans.clone(),
                epic_id: receipt.metadata.epic_id,
                ws_port: None,
                liveness: DaemonLiveness::StaleMetadata,
                dormant: false,
                standby: false,
                last_activity_at: Some(receipt.ended.at.clone()),
                last_activity: Some("Session ended".into()),
                started_at: Some(receipt.metadata.created_at),
                database_id: None,
                notification_head: None,
                feed_project_id: None,
                cloud_project_id: None,
                daemon_identity: None,
                ended: Some(receipt.ended),
                dismissed: false,
            });
        }
        rows
    }

    fn mcp_versions(&self, cas_root: &std::path::Path) -> CachedVersions {
        let mut cache = self.versions.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let fronts = mcp_fronts_stamp(cas_root);
        if let Some(cached) = cache.get(cas_root)
            && cached.read_at.elapsed() < MCP_VERSION_TTL
            && cached.fronts == fronts
        {
            return cached.clone();
        }
        let (installed, build) = crate::factory_binary_skew::installed_identity()
            .unwrap_or_else(|| ("unknown".to_owned(), None));
        let snapshot = crate::factory_binary_skew::snapshot_with_installed(
            cas_root, &installed, chrono::Utc::now(),
        ).ok().map(|snapshot| (snapshot, build));
        let cached = CachedVersions {
            read_at: std::time::Instant::now(), snapshot, fronts,
            installed_at: crate::factory_binary_skew::installed_at(),
        };
        cache.insert(cas_root.to_path_buf(), cached.clone());
        cached
    }

    fn last_activity(&self, session: &SessionInfo) -> Option<(String, String)> {
        let mut cache = self
            .activity
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(cached) = cache.get(&session.name)
            && cached.read_at.elapsed() < LAST_ACTIVITY_TTL
        {
            return cached.activity.clone();
        }
        let activity = session_cas_root(session).and_then(|cas_root| {
            read_last_activity(&cas_root, &session.name)
        });
        cache.insert(
            session.name.clone(),
            CachedActivity {
                read_at: std::time::Instant::now(),
                activity: activity.clone(),
            },
        );
        activity
    }

    fn pin_registries(&self, sessions: &[SessionInfo]) {
        let mut pinned = self
            .registries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Handles move from `previous` to `pinned` as their projects are seen
        // again. What is left over belongs to projects no longer listed and is
        // released at the end of the pass, on this thread. `SessionCatalog`
        // runs one pass at a time, so a release never races a pass's open.
        let mut previous = std::mem::take(&mut *pinned);
        for cas_root in sessions.iter().filter_map(session_cas_root) {
            if pinned.contains_key(&cas_root) {
                continue;
            }
            let identity = file_identity(&cas_root.join("cas.db"));
            if let Some(registry) = previous.remove(&cas_root) {
                if registry.identity.is_some() && registry.identity == identity {
                    pinned.insert(cas_root, registry);
                    continue;
                }
                // Close the stale handle before reopening, so the pool cannot
                // hand the replaced database's connection back.
                drop(registry);
            }
            if let Ok(store) = open_agent_store(&cas_root) {
                let identity = file_identity(&cas_root.join("cas.db"));
                pinned.insert(
                    cas_root,
                    PinnedRegistry {
                        _store: store,
                        identity,
                    },
                );
            }
        }
        drop(pinned);
        drop(previous);
    }
}

/// A session's newest queue row as `(rfc3339, "from → to")`. The store is
/// opened without its schema pass: the catalog only reads, and a project whose
/// queue predates the session index still answers, just more slowly.
fn read_last_activity(cas_root: &std::path::Path, session: &str) -> Option<(String, String)> {
    use cas_store::PromptQueueStore;
    let store = cas_store::SqlitePromptQueueStore::open(cas_root).ok()?;
    let row = store.latest_session_activity(session).ok()??;
    Some((
        row.created_at.to_rfc3339(),
        activity_label(&row.source, &row.target),
    ))
}

/// `from → to` for a queue row, naming Commander instead of the operator's
/// device label so the catalog never carries a paired device's name.
pub fn activity_label(source: &str, target: &str) -> String {
    fn party(name: &str) -> &str {
        if name.starts_with("commander:") || name.eq_ignore_ascii_case("operator") {
            "Commander"
        } else if name == "terminal-history" {
            // Input typed at the supervisor's terminal, recorded for history.
            "supervisor"
        } else {
            // `lifecycle-wake:worker-died:8290` reads as its kind.
            name.split(':').next().unwrap_or(name)
        }
    }
    format!("{} → {}", party(source), party(target))
}

/// Project one discovered session onto the wire shape Commander consumes.
///
/// The roster comes from `SessionInfo::worker_names()` — the live agent
/// registry, the same source the factory TUI counts — because the session file
/// this metadata is read from carries an empty `workers[]` even for a session
/// running five of them, which made every session report "0 workers".
pub fn project_session(session: &SessionInfo, hooks: &HubRuntimeHooks) -> HubSession {
    let account = supervisor_account(session);
    let home = dirs::home_dir();
    let selector = account.as_ref().and_then(|account| account.selector.as_deref());
    let harness = account.as_ref().map(|account| account.cli.backend().name().to_owned());
    let account_email = account.as_ref().zip(home.as_deref()).and_then(|(account, home)| {
        session_account::provider(account.cli)?.login_email(home, account.selector.as_deref()?)
    });
    let account_key = account.as_ref().zip(home.as_deref()).and_then(|(account, home)| match &account.opencode {
        Some((root, id)) => session_account::opencode_key(home, root, &session.metadata.supervisor.name, id),
        None => session_account::key(account.cli, home, selector),
    });
    let usage = account.as_ref().zip(home.as_deref()).filter(|_| session.is_running)
        .and_then(|(account, home)| match &account.opencode {
            Some((root, id)) => Some(session_account::opencode(root, id)),
            None => session_account::usage(account.cli, home, selector, account.gateway, hooks),
        });
    let agents = session_agent_models(session);
    let supervisor = agents.iter().find(|agent| agent.role == "supervisor" && agent.name == session.metadata.supervisor.name);
    let model = supervisor.and_then(|agent| agent.model.clone());
    let effort = supervisor.and_then(|agent| agent.effort.clone());
    HubSession {
        name: session.name.clone(),
        worker_host: session.metadata.worker_host.as_ref().map(|owner| WorkerHostOwner {
            machine: owner.machine.clone(),
            session: owner.session.clone(),
            name: owner.name.clone(),
        }),
        mcp_version: None,
        mcp_loaded_at: None,
        installed_version: None,
        installed_at: None,
        mcp_reload_needed: false,
        supervisor_build: None,
        crown: None,
        harness,
        model,
        effort,
        agents,
        account_email,
        account: account_key,
        supervisor_route: account.as_ref().is_some_and(|account| account.gateway).then(|| "gateway".to_owned()),
        usage,
        project: None,
        project_name: None,
        machine_online: Some(true),
        project_dir: session.metadata.project_dir.clone(),
        supervisor: session.metadata.supervisor.name.clone(),
        workers: session.project_worker_names(),
        epic_id: session.metadata.epic_id.clone(),
        ws_port: session.metadata.ws_port,
        liveness: if !session.is_running {
            DaemonLiveness::StaleMetadata
        } else if session.metadata.ws_port.is_none() {
            DaemonLiveness::MissingEndpoint
        } else {
            DaemonLiveness::Live
        },
        dormant: !has_live_supervisor(session),
        standby: false,
        ended: None,
        dismissed: false,
        last_activity_at: None,
        last_activity: None,
        started_at: Some(session.metadata.created_at.clone()).filter(|at| !at.trim().is_empty()),
        database_id: None,
        notification_head: None,
        feed_project_id: None,
        cloud_project_id: None,
        daemon_identity: session
            .metadata
            .daemon_pid_starttime
            .map(|pid_starttime| DaemonIdentity {
                session: session.name.clone(),
                pid: session.metadata.daemon_pid,
                pid_starttime,
            }),
    }
}

#[cfg(feature = "test-support")]
pub fn hub_session(session: &SessionInfo) -> HubSession {
    project_session(session, &HubRuntimeHooks::default())
}

pub fn session_agent_models(session: &SessionInfo) -> Vec<crate::agent_model::AgentModel> {
    let agents = session_cas_root(session)
        .and_then(|root| open_agent_store(&root).ok())
        .and_then(|store| store.list(None).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|agent| agent.visible_to_factory_session(Some(&session.name))
            && crate::agent_model::metadata_prefix(agent.role).is_some())
        .collect();
    cas_notices::supervisors::dedupe_authoritative_agents(agents).0
        .iter().map(crate::agent_model::AgentModel::from_agent).collect()
}

/// The supervisor's harness, and the account folder its registration proves
/// for it. Neither names/prompts nor the hub process's provider variables
/// establish the account of another pane.
struct SupervisorAccount {
    cli: cas_mux::SupervisorCli,
    model: Option<String>,
    selector: Option<std::path::PathBuf>,
    /// The supervisor's recorded transport is the home gateway.
    gateway: bool,
    /// An OpenCode supervisor's project Cassy folder and session ID.
    opencode: Option<(std::path::PathBuf, String)>,
}

fn supervisor_account(session: &SessionInfo) -> Option<SupervisorAccount> {
    let root = session_cas_root(session)?;
    let agent = open_agent_store(&root).ok()
        .and_then(|store| store.list(None).ok())
        .and_then(|agents| {
            agents
                .into_iter()
                .filter(|agent| {
                    agent.role == cas_types::AgentRole::Supervisor
                        && agent.factory_session.as_deref() == Some(session.name.as_str())
                        && agent.name == session.metadata.supervisor.name
                })
                .max_by_key(|agent| (agent.last_heartbeat, agent.registered_at))
        })?;
    let cli = agent
        .metadata
        .get("supervisor_cli")
        .and_then(|cli| crate::harness_policy::parse_harness(cli))?;
    // Older registrations wrote CODEX_HOME here even for Claude. Require
    // the provider binding captured alongside the corrected selector.
    let selector = session_account::provider(cli).and_then(|_| {
        let recorded = agent.metadata.get("supervisor_account_harness")?;
        if crate::harness_policy::parse_harness(recorded) != Some(cli) {
            return None;
        }
        let selector = std::path::Path::new(agent.metadata.get("supervisor_account_dir")?);
        selector.is_absolute().then(|| selector.to_path_buf())
    });
    let gateway = agent.metadata.get("supervisor_transport").is_some_and(|route| route == "gateway");
    let model = crate::agent_model::AgentModel::from_agent(&agent).model;
    let opencode = (cli == cas_mux::SupervisorCli::OpenCode)
        .then(|| (root, agent.cc_session_id.unwrap_or(agent.id)));
    Some(SupervisorAccount { cli, model, selector, gateway, opencode })
}

/// The profile and model a session's OpenCode supervisor runs on, when both are known.
pub(crate) fn opencode_selection(session: &SessionInfo) -> Option<(String, String)> {
    let account = supervisor_account(session)?;
    let (root, id) = account.opencode?;
    let key = session_account::opencode_key(&dirs::home_dir()?, &root, &session.metadata.supervisor.name, &id)?;
    Some((key.strip_prefix("opencode:")?.to_owned(), account.model?))
}

/// A session's metadata names the supervisor, but does not prove that the
/// pane's harness is responsive. Require the worker_status fresh-heartbeat
/// band (a surviving process alone is not a reachable conversation), scoped to the
/// recorded supervisor name.
fn has_live_supervisor(session: &SessionInfo) -> bool {
    let supervisor_name = session.metadata.supervisor.name.trim();
    if supervisor_name.is_empty() {
        return false;
    }
    let Some(cas_root) = session_cas_root(session) else {
        return false;
    };
    let Ok(agent_store) = open_agent_store(&cas_root) else {
        return false;
    };
    let Ok(agents) = agent_store.list(None) else {
        return false;
    };
    agents.iter().any(|agent| {
        agent.role == cas_types::AgentRole::Supervisor
            && agent.factory_session.as_deref() == Some(session.name.as_str())
            && agent.name == supervisor_name
            && cas_runtime::agent_liveness::supervisor_card_live(agent)
    })
}

impl SessionReadModel for LocalSessionReadModel {
    fn list_sessions(&self) -> Result<Vec<HubSession>> {
        let manager = cas_sessions::session::SessionManager::new();
        let (sessions, ended) = (manager.list_sessions()?, manager.ended_sessions()?);
        Ok(self.project_with_ends(&sessions, ended))
    }

    fn installed_version(&self) -> Option<String> {
        crate::factory_binary_skew::relaunch_version()
    }

    fn restart_hub(&self) -> Result<()> {
        use std::process::Stdio;
        let record = runtime::HubRuntimePaths::default_for_user()?.read_process_record()?;
        let program = crate::factory_binary_skew::relaunch_program()
            .ok_or_else(|| anyhow::anyhow!("no installed cas to restart the hub on"))?;
        let mut command = hub_restart_command(&program, &record.bind, record.port);
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        // SAFETY: setsid is async-signal-safe. The restart stops this hub, so
        // it must not die with the hub's session.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = command.spawn()?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }
}

/// Outcome of one catalog read. Both sides are shared among its callers.
type SessionReadOutcome = std::result::Result<Arc<Vec<HubSession>>, Arc<String>>;

/// One catalog read, shared by every caller that arrives while it runs.
type SharedSessionRead =
    futures_util::future::Shared<futures_util::future::BoxFuture<'static, SessionReadOutcome>>;

/// How long one `SessionCatalog::list` caller waits for the shared read.
/// The read itself keeps running on its blocking thread; a later caller joins
/// it instead of starting another.
const SESSION_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// The hub's view of the machine's factory sessions.
///
/// `SessionReadModel::list_sessions` is synchronous and reaches SQLite (the
/// agent registry of every project) on each call. Run inline on a Tokio worker,
/// a stalled read pins that worker; the hub's once-a-second catalog poller plus
/// a few `/v1/sessions` reads pinned every worker, the IO reactor starved, and
/// the process stayed alive holding `hub.lock` while `/v1/health` stopped
/// answering on loopback and Tailscale. Reads therefore run on the blocking
/// pool, and concurrent callers share one in-flight read (single-flight), so a
/// stalled read costs one blocking thread instead of one worker per caller.
#[derive(Clone)]
pub struct SessionCatalog<R: SessionReadModel> {
    read_model: R,
    in_flight: Arc<std::sync::Mutex<Option<SharedSessionRead>>>,
}

impl<R: SessionReadModel> SessionCatalog<R> {
    pub fn new(read_model: R) -> Self {
        Self {
            read_model,
            in_flight: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    /// The installed binary's version, read off the async runtime: the
    /// probe runs `cas --version` under its own short deadline.
    pub async fn installed_version(&self) -> Option<String> {
        let read_model = self.read_model.clone();
        tokio::task::spawn_blocking(move || read_model.installed_version())
            .await
            .ok()
            .flatten()
    }

    pub async fn restart_hub(&self) -> Result<()> {
        let read_model = self.read_model.clone();
        tokio::task::spawn_blocking(move || read_model.restart_hub()).await?
    }

    pub async fn list(&self) -> Result<Vec<HubSession>> {
        let read = self.shared_read();
        match tokio::time::timeout(SESSION_READ_TIMEOUT, read).await {
            Ok(Ok(sessions)) => Ok(sessions.as_ref().clone()),
            Ok(Err(error)) => Err(anyhow::anyhow!("{error}")),
            Err(_) => Err(anyhow::anyhow!(
                "session catalog read did not finish within {}s",
                SESSION_READ_TIMEOUT.as_secs()
            )),
        }
    }

    /// Join the read in flight, or start one when none is running. A finished
    /// read is never reused: a caller either joins the read already running
    /// or starts a fresh one.
    fn shared_read(&self) -> SharedSessionRead {
        use futures_util::FutureExt;

        let mut slot = self
            .in_flight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(read) = slot.as_ref()
            && read.peek().is_none()
        {
            return read.clone();
        }
        let read_model = self.read_model.clone();
        let read: SharedSessionRead = async move {
            match tokio::task::spawn_blocking(move || read_model.list_sessions()).await {
                Ok(Ok(sessions)) => Ok(Arc::new(sessions)),
                Ok(Err(error)) => Err(Arc::new(format!("{error:#}"))),
                Err(join) => Err(Arc::new(format!("session catalog read failed: {join}"))),
            }
        }
        .boxed()
        .shared();
        *slot = Some(read.clone());
        read
    }
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Clone)]
pub struct RecordingReadModel {
    sessions: Vec<HubSession>,
    reads: Arc<AtomicUsize>,
    installed: Option<String>,
    restarts: Arc<AtomicUsize>,
}

#[cfg(any(test, feature = "test-support"))]
impl RecordingReadModel {
    pub fn with_sessions(sessions: Vec<HubSession>) -> Self {
        Self {
            sessions,
            reads: Arc::new(AtomicUsize::new(0)),
            installed: None,
            restarts: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn restart_count(&self) -> usize {
        self.restarts.load(Ordering::Relaxed)
    }

    pub fn with_installed(mut self, version: &str) -> Self {
        self.installed = Some(version.to_owned());
        self
    }

    pub fn read_count(&self) -> usize {
        self.reads.load(Ordering::Relaxed)
    }

    pub fn pty_write_count(&self) -> usize {
        0
    }

    pub fn model_call_count(&self) -> usize {
        0
    }

    pub fn logical_session_create_count(&self) -> usize {
        0
    }
}

#[cfg(any(test, feature = "test-support"))]
impl SessionReadModel for RecordingReadModel {
    fn list_sessions(&self) -> Result<Vec<HubSession>> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        Ok(self.sessions.clone())
    }

    fn installed_version(&self) -> Option<String> {
        self.installed.clone()
    }

    fn restart_hub(&self) -> Result<()> {
        self.restarts.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn fixture_session(name: &str) -> HubSession {
    HubSession {
        name: name.to_owned(),
        worker_host: None,
        mcp_version: None,
        mcp_loaded_at: None,
        installed_version: None,
        installed_at: None,
        mcp_reload_needed: false,
        supervisor_build: None,
        crown: None,
        harness: None,
        model: None,
        effort: None,
        agents: Vec::new(),
        account_email: None,
        account: None,
        supervisor_route: None,
        usage: None,
        project: None,
        project_name: None,
        machine_online: None,
        project_dir: Some("/tmp/project".into()),
        supervisor: "supervisor".into(),
        workers: vec!["worker-1".into()],
        epic_id: None,
        ws_port: Some(12345),
        liveness: DaemonLiveness::Live,
        dormant: false,
        standby: false,
        ended: None,
        dismissed: false,
        last_activity_at: None,
        last_activity: None,
        started_at: None,
        database_id: None,
        notification_head: None,
        feed_project_id: None,
        cloud_project_id: None,
        daemon_identity: None,
    }
}
