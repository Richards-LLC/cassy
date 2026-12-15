//! Factory services consumed by the hub. The application binds them at compile time.
use std::io;
use std::path::{Path, PathBuf};

use cas_mux::SupervisorCli;
use tokio_tungstenite::tungstenite::handshake::client::Request;

use super::factory_wire::{
    Birth, EndedSession, ModelList, SessionInfo, SessionMetadata, SupervisorCommand,
    SupervisorCommandPhase,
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
