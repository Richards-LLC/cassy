//! Application services consumed by the hub. The application binds them at compile time.
use std::io;
use std::path::{Path, PathBuf};

use cas_mux::SupervisorCli;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_tungstenite::tungstenite::handshake::client::Request;

use super::factory_wire::{
    Birth, EndedSession, MessageAttribution, ModelList, SessionInfo, SessionMetadata,
    SupervisorCommand, SupervisorCommandPhase,
};

pub(crate) struct Application;

pub(crate) trait HubFactoryHooks {
    fn list_sessions() -> io::Result<Vec<SessionInfo>>;
    fn sessions_with_ends() -> io::Result<(Vec<SessionInfo>, Vec<EndedSession>)>;
    fn list_sessions_read_only(home: &Path) -> io::Result<Vec<SessionInfo>>;
    fn project_worker_names(session: &SessionInfo) -> Vec<String>;
    fn recorded_birth(session: &str) -> Option<SessionMetadata>;
    fn daemon_identity_is_live(birth: &SessionMetadata) -> bool;
    fn command_matches_birth(saved: &Birth, birth: &SessionMetadata) -> bool;
    fn needs_confirmation(command: SupervisorCommand) -> bool;
    fn audit_outcome(phase: &SupervisorCommandPhase) -> &'static str;

    fn relay_token(root: &Path, session: &str) -> Option<String>;
    fn upstream_request(port: u16, token: Option<&str>) -> anyhow::Result<Request>;
    fn wake_daemon_after_enqueue(root: &Path);
    fn secret_turn_kind() -> &'static str;
    fn valid_secret_name(name: &str) -> bool;
    fn model_list(cli: SupervisorCli, dir: Option<&Path>) -> Option<ModelList>;
    fn pick_is_session_only(cli: SupervisorCli) -> bool;

    fn valid_session_name(name: &str) -> bool;
    fn generate_session_name() -> String;
    fn metadata_exists(name: &str) -> bool;
    fn daemon_log_path(name: &str) -> PathBuf;
    #[cfg(target_os = "linux")]
    fn create_daemon_scope(name: &str) -> anyhow::Result<PathBuf>;
    #[cfg(target_os = "linux")]
    fn add_pid(scope: &Path, pid: u32) -> io::Result<()>;
    #[cfg(target_os = "linux")]
    fn remove_scope(scope: &Path);
}

#[cfg(test)]
use super::factory_wire::{ProtocolCapability, SessionEndOutcome};

#[cfg(test)]
pub(crate) trait HubFactoryTestHooks: HubFactoryHooks {
    fn daemon_capabilities() -> Vec<ProtocolCapability>;
    fn mint_relay_token(root: &Path, session: &str) -> anyhow::Result<String>;
    async fn accept_relay(
        stream: tokio::net::TcpStream,
        expected: Option<&str>,
    ) -> Result<
        (
            tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
            bool,
        ),
        tokio_tungstenite::tungstenite::Error,
    >;

    fn session_manager() -> impl TestSessionManager;
    fn metadata_path(name: &str) -> PathBuf;
    fn worker_holds(name: &str) -> Option<std::collections::HashSet<String>>;
    fn create_metadata(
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

pub(crate) trait HubOpsHooks {
    async fn run_fleet_operation(
        cas_dir: PathBuf,
        session: String,
        operation: FleetOperation,
        expected: Value,
        attribution: MessageAttribution,
    ) -> anyhow::Result<Value, FleetOperationError>;

    fn enqueue_supervisor_receipt(
        cas_dir: &Path,
        session: &str,
        text: &str,
        summary: &str,
        in_reply_to: Option<i64>,
        attribution: &MessageAttribution,
    ) -> anyhow::Result<cas_store::EnqueueOutcome>;

    #[cfg(test)]
    fn request_merge_text(
        task_id: &str,
        title: &str,
        branch: Option<&str>,
        tip: Option<&str>,
    ) -> String;

    #[cfg(test)]
    fn pinned_epic(session: &str) -> Option<String>;
}

pub(crate) trait HubBridgeHooks {
    type SessionStatus: Serialize + Send;

    fn session_project_root(name: &str) -> anyhow::Result<PathBuf>;
    fn session_status(name: &str) -> anyhow::Result<Self::SessionStatus>;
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
