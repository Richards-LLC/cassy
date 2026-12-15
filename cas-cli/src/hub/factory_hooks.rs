//! Application services consumed by the hub. The application installs each
//! host when its library loads, so the hub reaches them only through `dyn`.
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::OnceLock;

use cas_mux::SupervisorCli;
use serde::Deserialize;
use serde_json::Value;
use tokio_tungstenite::tungstenite::handshake::client::Request;

use super::factory_wire::{
    Birth, EndedSession, MessageAttribution, ModelList, SessionInfo, SessionMetadata,
    SupervisorCommand, SupervisorCommandPhase,
};

/// A host future that crosses the `dyn` boundary.
pub(crate) type HostFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

static FACTORY: OnceLock<&'static dyn HubFactoryHooks> = OnceLock::new();
static OPS: OnceLock<&'static dyn HubOpsHooks> = OnceLock::new();
static BRIDGE: OnceLock<&'static dyn HubBridgeHooks> = OnceLock::new();
#[cfg(test)]
static FACTORY_TEST: OnceLock<&'static dyn HubFactoryTestHooks> = OnceLock::new();

fn installed<T: ?Sized>(slot: &OnceLock<&'static T>, name: &str) -> &'static T {
    slot.get()
        .copied()
        .unwrap_or_else(|| panic!("Cassy hub {name} host is not installed"))
}

/// Install the factory host. The first install wins.
pub(crate) fn install_factory_host(host: &'static dyn HubFactoryHooks) {
    let _ = FACTORY.set(host);
}

/// Install the operations host. The first install wins.
pub(crate) fn install_ops_host(host: &'static dyn HubOpsHooks) {
    let _ = OPS.set(host);
}

/// Install the bridge host. The first install wins.
pub(crate) fn install_bridge_host(host: &'static dyn HubBridgeHooks) {
    let _ = BRIDGE.set(host);
}

/// Install the factory fixture host. The first install wins.
#[cfg(test)]
pub(crate) fn install_factory_test_host(host: &'static dyn HubFactoryTestHooks) {
    let _ = FACTORY_TEST.set(host);
}

pub(crate) fn factory_host() -> &'static dyn HubFactoryHooks {
    installed(&FACTORY, "factory")
}

pub(crate) fn ops_host() -> &'static dyn HubOpsHooks {
    installed(&OPS, "operations")
}

pub(crate) fn bridge_host() -> &'static dyn HubBridgeHooks {
    installed(&BRIDGE, "bridge")
}

#[cfg(test)]
pub(crate) fn factory_test_host() -> &'static dyn HubFactoryTestHooks {
    installed(&FACTORY_TEST, "factory fixture")
}

pub(crate) trait HubFactoryHooks: Send + Sync {
    fn list_sessions(&self) -> io::Result<Vec<SessionInfo>>;
    fn sessions_with_ends(&self) -> io::Result<(Vec<SessionInfo>, Vec<EndedSession>)>;
    fn list_sessions_read_only(&self, home: &Path) -> io::Result<Vec<SessionInfo>>;
    fn project_worker_names(&self, session: &SessionInfo) -> Vec<String>;
    fn recorded_birth(&self, session: &str) -> Option<SessionMetadata>;
    fn daemon_identity_is_live(&self, birth: &SessionMetadata) -> bool;
    fn command_matches_birth(&self, saved: &Birth, birth: &SessionMetadata) -> bool;
    fn needs_confirmation(&self, command: SupervisorCommand) -> bool;
    fn audit_outcome(&self, phase: &SupervisorCommandPhase) -> &'static str;

    fn relay_token(&self, root: &Path, session: &str) -> Option<String>;
    fn upstream_request(&self, port: u16, token: Option<&str>) -> anyhow::Result<Request>;
    fn wake_daemon_after_enqueue(&self, root: &Path);
    fn secret_turn_kind(&self) -> &'static str;
    fn valid_secret_name(&self, name: &str) -> bool;
    fn model_list(&self, cli: SupervisorCli, dir: Option<&Path>) -> Option<ModelList>;
    fn pick_is_session_only(&self, cli: SupervisorCli) -> bool;

    fn valid_session_name(&self, name: &str) -> bool;
    fn generate_session_name(&self) -> String;
    fn metadata_exists(&self, name: &str) -> bool;
    fn daemon_log_path(&self, name: &str) -> PathBuf;
    #[cfg(target_os = "linux")]
    fn create_daemon_scope(&self, name: &str) -> anyhow::Result<PathBuf>;
    #[cfg(target_os = "linux")]
    fn add_pid(&self, scope: &Path, pid: u32) -> io::Result<()>;
    #[cfg(target_os = "linux")]
    fn remove_scope(&self, scope: &Path);
}

#[cfg(test)]
use super::factory_wire::{ProtocolCapability, SessionEndOutcome};

#[cfg(test)]
pub(crate) type RelayAccept = Result<
    (
        tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
        bool,
    ),
    tokio_tungstenite::tungstenite::Error,
>;

#[cfg(test)]
pub(crate) trait HubFactoryTestHooks: Send + Sync {
    fn daemon_capabilities(&self) -> Vec<ProtocolCapability>;
    fn mint_relay_token(&self, root: &Path, session: &str) -> anyhow::Result<String>;
    fn accept_relay<'a>(
        &self,
        stream: tokio::net::TcpStream,
        expected: Option<&'a str>,
    ) -> HostFuture<'a, RelayAccept>;

    fn session_manager(&self) -> Box<dyn TestSessionManager>;
    fn metadata_path(&self, name: &str) -> PathBuf;
    fn worker_holds(&self, name: &str) -> Option<std::collections::HashSet<String>>;
    #[allow(clippy::too_many_arguments)]
    fn create_metadata(
        &self,
        name: &str,
        pid: u32,
        supervisor: &str,
        workers: &[String],
        epic: Option<&str>,
        project: Option<&str>,
        port: Option<u16>,
    ) -> SessionMetadata;
}

/// Keep one registry handle across each fixture's writes and read-back checks.
#[cfg(test)]
pub(crate) trait TestSessionManager {
    fn save_metadata(&self, metadata: &SessionMetadata) -> io::Result<()>;
    fn save_daemon_metadata(
        &self,
        metadata: SessionMetadata,
        root: &Path,
    ) -> io::Result<SessionMetadata>;
    fn record_ended(&self, name: &str, ended: SessionEndOutcome) -> io::Result<()>;
    fn remove_metadata(&self, name: &str) -> io::Result<()>;
    fn find_session(&self, name: Option<&str>) -> io::Result<Option<SessionInfo>>;
    fn list_sessions_read_only(&self) -> io::Result<Vec<SessionInfo>>;
}

pub(crate) trait HubOpsHooks: Send + Sync {
    fn run_fleet_operation(
        &self,
        cas_dir: PathBuf,
        session: String,
        operation: FleetOperation,
        expected: Value,
        attribution: MessageAttribution,
    ) -> HostFuture<'static, Result<Value, FleetOperationError>>;

    fn enqueue_supervisor_receipt(
        &self,
        cas_dir: &Path,
        session: &str,
        text: &str,
        summary: &str,
        in_reply_to: Option<i64>,
        attribution: &MessageAttribution,
    ) -> anyhow::Result<cas_store::EnqueueOutcome>;

    #[cfg(test)]
    fn request_merge_text(
        &self,
        task_id: &str,
        title: &str,
        branch: Option<&str>,
        tip: Option<&str>,
    ) -> String;

    #[cfg(test)]
    fn pinned_epic(&self, session: &str) -> Option<String>;
}

pub(crate) trait HubBridgeHooks: Send + Sync {
    fn session_project_root(&self, name: &str) -> anyhow::Result<PathBuf>;
    /// The session's status, serialized by the application.
    fn session_status(&self, name: &str) -> anyhow::Result<Value>;
}

pub(crate) enum FleetOperationError {
    Stale(Value),
    NotFound(String),
    Invalid(String),
    Failed(String),
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum FleetOperation {
    /// O1: ask the session's supervisor to merge an awaiting-merge task.
    RequestMerge { task_id: String },
    /// O2: pin the session to an epic, or clear the pin.
    FocusEpic {
        #[serde(default)]
        epic_id: Option<String>,
        #[serde(default)]
        clear: bool,
    },
    /// O3: add 1-4 workers, optionally starting one on a ready task.
    SpawnWorkers {
        count: u8,
        #[serde(default)]
        task_id: Option<String>,
    },
    /// O4: pause (hold) or resume (release) a worker.
    SetWorkerHold { worker: String, hold: bool },
    /// O6: restart a worker in place; it loses its in-flight context.
    RecycleWorker { worker: String },
    /// O7: stop a worker. One worker per operation, so `expected` names it.
    ShutdownWorkers {
        workers: Vec<String>,
        #[serde(default)]
        force: bool,
    },
    /// O5: assign a task to a worker, or unassign it (null), through the
    /// supervisor's task_update (S3, cas-31f0).
    AssignTask {
        task_id: String,
        #[serde(default)]
        assignee: Option<String>,
    },
    /// O8: hand the project crown to this session's supervisor.
    BestowCrown,
}
