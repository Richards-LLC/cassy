//! Commander relay token (cas-ca22).
//!
//! The hub is the only component that authenticates Commander operators
//! (DPoP device credentials). A session daemon must therefore accept the
//! `operator_verified` attribution only from the hub's relay connection. At
//! startup the daemon mints a random token into the hub's private directory
//! (`~/.cas/hub/relay-tokens/<session>.token`, 0600 in 0700); the hub presents
//! it in its WebSocket handshake. Every other client, including the GUI
//! socket and any WebSocket without the token, is stored unverified.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, ensure};

/// WebSocket handshake header the hub relay presents to a session daemon.
pub(crate) const RELAY_TOKEN_HEADER: &str = "x-cas-relay-token";

pub(crate) fn token_path(hub_root: &Path, session: &str) -> PathBuf {
    hub_root
        .join("relay-tokens")
        .join(format!("{session}.token"))
}

// The daemon logs a refusal. Keep OS details and private paths out of it.
fn directory_error(error: std::io::Error) -> anyhow::Error {
    use std::io::ErrorKind;
    match error.kind() {
        ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => {
            anyhow::anyhow!("hub state hierarchy is not accessible")
        }
        ErrorKind::NotADirectory => anyhow::anyhow!("hub state hierarchy contains a symlink or non-directory"),
        #[cfg(unix)]
        _ if error.raw_os_error() == Some(libc::ELOOP) => anyhow::anyhow!("hub state hierarchy contains a symlink or non-directory"),
        _ => anyhow::anyhow!("cannot prepare private hub state"),
    }
}

/// Walk from the root without following links. Preserve existing parent modes,
/// but create missing components privately and refuse a loose token directory.
#[cfg(unix)]
fn ensure_private_dir(path: &Path) -> anyhow::Result<()> {
    use std::ffi::CString;
    use std::fs::{File, Permissions};
    use std::io::{Error, ErrorKind};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::Component;

    ensure!(path.is_absolute(), "hub state path must be absolute");
    let mut components = path.components().skip(1).peekable();
    ensure!(components.peek().is_some(), "hub state path has no directory");
    ensure!(
        components.clone().all(|part| matches!(part, Component::Normal(_))),
        "hub state path is not normalized"
    );
    let mut parent = File::open("/").map_err(directory_error)?;
    let uid = unsafe { libc::geteuid() };
    while let Some(part) = components.next() {
        let name = CString::new(part.as_os_str().as_bytes())
            .map_err(|_| anyhow::anyhow!("hub state hierarchy contains an invalid component"))?;
        let mut created = false;
        let child = loop {
            // The parent descriptor and single NUL-terminated name stay live
            // through both calls. Each successful open yields an owned fd.
            let fd = unsafe {
                libc::openat(
                    parent.as_raw_fd(),
                    name.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if fd >= 0 {
                break unsafe { File::from_raw_fd(fd) };
            }
            let error = Error::last_os_error();
            if error.kind() != ErrorKind::NotFound {
                return Err(directory_error(error));
            }
            let meta = parent.metadata().map_err(directory_error)?;
            ensure!(meta.uid() == uid, "hub state hierarchy has the wrong owner");
            ensure!(meta.mode() & 0o300 == 0o300, "hub state hierarchy is not owner-writable");
            if unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) } == 0 {
                created = true;
            } else {
                let error = Error::last_os_error();
                if error.kind() != ErrorKind::AlreadyExists {
                    return Err(directory_error(error));
                }
            }
        };
        if created {
            child.set_permissions(Permissions::from_mode(0o700)).map_err(directory_error)?;
        }
        if created || components.peek().is_none() {
            let meta = child.metadata().map_err(directory_error)?;
            ensure!(meta.uid() == uid, "hub state directory has the wrong owner");
            ensure!(meta.mode() & 0o777 == 0o700, "hub state directory must have mode 0700");
        }
        parent = child;
    }
    Ok(())
}

#[cfg(not(unix))]
fn ensure_private_dir(path: &Path) -> anyhow::Result<()> {
    ensure!(path.is_absolute(), "hub state path must be absolute");
    let mut missing = Vec::new();
    for dir in path.ancestors() {
        match std::fs::symlink_metadata(dir) {
            Ok(meta) => {
                ensure!(meta.is_dir(), "hub state hierarchy contains a symlink or non-directory");
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => missing.push(dir),
            Err(error) => return Err(directory_error(error)),
        }
    }
    for dir in missing.into_iter().rev() {
        match std::fs::create_dir(dir) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(directory_error(error)),
        }
        ensure!(std::fs::symlink_metadata(dir).map_err(directory_error)?.is_dir(), "hub state hierarchy contains a symlink or non-directory");
    }
    Ok(())
}

/// Mint a fresh 256-bit token for `session`, replacing any earlier one.
pub(crate) fn mint(hub_root: &Path, session: &str) -> anyhow::Result<String> {
    use rand::RngCore as _;
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    let token = hex::encode(bytes);
    let path = token_path(hub_root, session);
    let dir = path.parent().context("relay token path has no parent")?;
    ensure_private_dir(dir)?;
    let temp = dir.join(format!(".{session}.{}.tmp", std::process::id()));
    {
        use std::io::Write as _;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options
            .open(&temp)
            .with_context(|| format!("create {}", temp.display()))?;
        file.write_all(token.as_bytes())?;
        file.sync_all()?;
    }
    std::fs::rename(&temp, &path).with_context(|| format!("publish {}", path.display()))?;
    Ok(token)
}

pub(crate) fn read(hub_root: &Path, session: &str) -> Option<String> {
    std::fs::read_to_string(token_path(hub_root, session))
        .ok()
        .map(|token| token.trim().to_owned())
        .filter(|token| !token.is_empty())
}

pub(crate) fn remove(hub_root: &Path, session: &str) {
    let _ = std::fs::remove_file(token_path(hub_root, session));
}

/// Constant-time comparison; an empty token never matches.
pub(crate) fn matches(presented: Option<&str>, expected: &str) -> bool {
    use subtle::ConstantTimeEq as _;
    match presented {
        Some(presented) if !expected.is_empty() && presented.len() == expected.len() => {
            presented.as_bytes().ct_eq(expected.as_bytes()).into()
        }
        _ => false,
    }
}

pub(crate) type HandshakeRequest = tokio_tungstenite::tungstenite::handshake::client::Request;

/// The hub's upstream request to a session daemon, carrying the relay token.
pub(crate) fn upstream_request(port: u16, token: Option<&str>) -> anyhow::Result<HandshakeRequest> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let mut request = format!("ws://127.0.0.1:{port}").into_client_request()?;
    if let Some(token) = token {
        request
            .headers_mut()
            .insert(RELAY_TOKEN_HEADER, token.parse()?);
    }
    Ok(request)
}

/// The relay token a WebSocket client presented in its handshake, if any.
pub(crate) fn presented_token<B>(
    request: &tokio_tungstenite::tungstenite::http::Request<B>,
) -> Option<String> {
    request
        .headers()
        .get(RELAY_TOKEN_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

/// Authenticate the hub relay at the WebSocket boundary. Anonymous local
/// viewers remain usable but cannot supply operator provenance.
pub(crate) async fn accept(
    stream: tokio::net::TcpStream,
    expected: Option<&str>,
) -> Result<(tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>, bool), tokio_tungstenite::tungstenite::Error> {
    let mut trusted = false;
    let socket = tokio_tungstenite::accept_hdr_async(stream, |request: &tokio_tungstenite::tungstenite::handshake::server::Request, response: tokio_tungstenite::tungstenite::handshake::server::Response| {
        let presented = presented_token(request);
        trusted = expected.is_some_and(|expected| matches(presented.as_deref(), expected));
        // A relay that raced token rotation must reconnect with the current
        // credential, never remain connected with downgraded provenance.
        if presented.is_some() && !trusted {
            return Err(tokio_tungstenite::tungstenite::http::Response::builder()
                .status(401)
                .body(Some("relay_token_rejected".to_owned()))
                .expect("fixed relay refusal response"));
        }
        Ok(response)
    }).await?;
    Ok((socket, trusted))
}

// Bind hub operations here so factory state and daemon internals stay on the UI side.
use super::daemon::runtime::supervisor_commands::Birth;
use super::model_catalog::{self, ModelList};
use super::supervisor_commands::{SupervisorCommand, SupervisorCommandPhase};
use super::{EndedSession, SessionInfo, SessionManager, SessionMetadata};
use crate::hub::factory_hooks::HubFactoryHooks;
use cas_mux::SupervisorCli;
use std::io;

struct HubFactoryHost;

static HUB_FACTORY_HOST: HubFactoryHost = HubFactoryHost;

/// Install this application as the hub's factory host. Loading the library
/// already did on Linux and macOS.
pub(crate) fn install_hub_factory_host() {
    use crate::hub::factory_hooks;
    factory_hooks::install_factory_host(&HUB_FACTORY_HOST);
    #[cfg(test)]
    factory_hooks::install_factory_test_host(&HUB_FACTORY_HOST);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod hub_host_load_time_install {
    // The loader calls this before `main` and before any test thread.
    #[used]
    #[cfg_attr(target_os = "linux", unsafe(link_section = ".init_array"))]
    #[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__mod_init_func"))]
    static INIT: extern "C" fn() = install;

    extern "C" fn install() {
        super::install_hub_factory_host();
    }
}

impl HubFactoryHooks for HubFactoryHost {
    fn list_sessions(&self) -> io::Result<Vec<SessionInfo>> {
        SessionManager::new().list_sessions()
    }

    fn sessions_with_ends(&self) -> io::Result<(Vec<SessionInfo>, Vec<EndedSession>)> {
        let manager = SessionManager::new();
        Ok((manager.list_sessions()?, manager.ended_sessions()?))
    }

    fn list_sessions_read_only(&self, home: &Path) -> io::Result<Vec<SessionInfo>> {
        SessionManager::for_home_read_only(home).list_sessions_read_only()
    }

    fn project_worker_names(&self, session: &SessionInfo) -> Vec<String> {
        session.project_worker_names()
    }

    fn recorded_birth(&self, session: &str) -> Option<SessionMetadata> {
        SessionManager::new().recorded_birth(session)
    }

    fn daemon_identity_is_live(&self, birth: &SessionMetadata) -> bool {
        super::daemon_identity_is_live(birth)
    }

    fn command_matches_birth(&self, saved: &Birth, birth: &SessionMetadata) -> bool {
        saved.matches(&Birth::of(birth))
    }

    fn needs_confirmation(&self, command: SupervisorCommand) -> bool {
        command.needs_confirmation()
    }

    fn audit_outcome(&self, phase: &SupervisorCommandPhase) -> &'static str {
        phase.audit_outcome()
    }

    fn relay_token(&self, root: &Path, session: &str) -> Option<String> {
        read(root, session)
    }

    fn upstream_request(
        &self,
        port: u16,
        token: Option<&str>,
    ) -> anyhow::Result<HandshakeRequest> {
        upstream_request(port, token)
    }

    fn wake_daemon_after_enqueue(&self, root: &Path) {
        super::daemon::runtime::delivery::wake_daemon_after_enqueue(root);
    }

    fn secret_turn_kind(&self) -> &'static str {
        super::OperatorTurnKind::Secret.as_str()
    }

    fn valid_secret_name(&self, name: &str) -> bool {
        super::valid_secret_name(name)
    }

    fn model_list(&self, cli: SupervisorCli, dir: Option<&Path>) -> Option<ModelList> {
        model_catalog::model_list(cli, dir)
    }

    fn pick_is_session_only(&self, cli: SupervisorCli) -> bool {
        model_catalog::pick_is_session_only(cli)
    }

    fn valid_session_name(&self, name: &str) -> bool {
        super::valid_session_name(name)
    }

    fn generate_session_name(&self) -> String {
        super::generate_session_name(None)
    }

    fn metadata_exists(&self, name: &str) -> bool {
        super::metadata_path(name).exists()
    }

    fn daemon_log_path(&self, name: &str) -> PathBuf {
        super::daemon_log_path(name)
    }

    #[cfg(target_os = "linux")]
    fn create_daemon_scope(&self, name: &str) -> anyhow::Result<PathBuf> {
        use super::cgroup;
        let scope = cgroup::create_server_scope(name, "daemon").ok_or_else(|| {
            anyhow::anyhow!("no separate Cassy cgroup available after systemd-run failed")
        })?;
        if !cgroup::outside_current_scope(&scope) {
            cgroup::remove_scope(&scope);
            anyhow::bail!("separate Cassy cgroup is inside the hub's own scope");
        }
        Ok(scope)
    }

    #[cfg(target_os = "linux")]
    fn add_pid(&self, scope: &Path, pid: u32) -> io::Result<()> {
        super::cgroup::add_pid(scope, pid)
    }

    #[cfg(target_os = "linux")]
    fn remove_scope(&self, scope: &Path) {
        super::cgroup::remove_scope(scope);
    }
}

#[cfg(test)]
use crate::hub::factory_hooks::{HostFuture, HubFactoryTestHooks, RelayAccept, TestSessionManager};

#[cfg(test)]
impl HubFactoryTestHooks for HubFactoryHost {
    fn daemon_capabilities(&self) -> Vec<super::ProtocolCapability> {
        super::daemon_capabilities()
    }

    fn mint_relay_token(&self, root: &Path, session: &str) -> anyhow::Result<String> {
        mint(root, session)
    }

    fn accept_relay<'a>(
        &self,
        stream: tokio::net::TcpStream,
        expected: Option<&'a str>,
    ) -> HostFuture<'a, RelayAccept> {
        Box::pin(accept(stream, expected))
    }

    fn session_manager(&self) -> Box<dyn TestSessionManager> {
        Box::new(SessionManager::new())
    }

    fn metadata_path(&self, name: &str) -> PathBuf {
        super::metadata_path(name)
    }

    fn worker_holds(&self, name: &str) -> Option<std::collections::HashSet<String>> {
        super::worker_holds_from_session_metadata_named(name)
    }

    fn create_metadata(
        &self,
        name: &str,
        pid: u32,
        supervisor: &str,
        workers: &[String],
        epic: Option<&str>,
        project: Option<&str>,
        port: Option<u16>,
    ) -> SessionMetadata {
        super::create_metadata(name, pid, supervisor, workers, epic, project, port)
    }
}

#[cfg(test)]
impl TestSessionManager for SessionManager {
    fn save_metadata(&self, metadata: &SessionMetadata) -> io::Result<()> {
        SessionManager::save_metadata(self, metadata)
    }

    fn save_daemon_metadata(
        &self,
        metadata: SessionMetadata,
        root: &Path,
    ) -> io::Result<SessionMetadata> {
        SessionManager::save_daemon_metadata(self, metadata, root)
    }

    fn record_ended(&self, name: &str, ended: super::SessionEndOutcome) -> io::Result<()> {
        SessionManager::record_ended(self, name, ended)
    }

    fn remove_metadata(&self, name: &str) -> io::Result<()> {
        SessionManager::remove_metadata(self, name)
    }

    fn find_session(&self, name: Option<&str>) -> io::Result<Option<SessionInfo>> {
        SessionManager::find_session(self, name)
    }

    fn list_sessions_read_only(&self) -> io::Result<Vec<SessionInfo>> {
        SessionManager::list_sessions_read_only(self)
    }
}

#[cfg(test)]
pub(super) mod worker_tests {
    use std::path::Path;

    use cas_mcp::{CoordinationRequest, FactoryRequest, TaskRequest};
    use cas_types::Agent;
    use rmcp::handler::server::wrapper::Parameters;
    use rmcp::model::CallToolResult;

    use crate::mcp::tools::{IdRequest, TaskStartRequest, service};
    use crate::mcp::{CasCore, CasService};
    use crate::store::AgentStore;

    type Reply = Result<CallToolResult, rmcp::ErrorData>;

    /// Keep a real service per agent across the worker takeover and recovery steps.
    pub(crate) struct WorkerMcp(CasService);

    pub(crate) trait EpicWorkerTestHooks: Sized {
        fn new(root: &Path, agent: &str) -> Self;
        fn retire_dead_worker(root: &Path, name: &str) -> crate::Result<Option<usize>>;
        fn recover_worker_vanished(
            root: &Path,
            agents: &dyn AgentStore,
            agent: &Agent,
            tasks: &[String],
            reason: &str,
        );
        async fn start(root: &Path, agent: &str, task: &str, brief: Option<bool>) -> Reply;
        async fn task(&self, request: Parameters<TaskRequest>) -> Reply;
        async fn coordination(&self, request: Parameters<CoordinationRequest>) -> Reply;
        async fn factory(&self, request: Parameters<CoordinationRequest>) -> Reply;
        async fn factory_request(&self, request: Parameters<FactoryRequest>) -> Reply;
    }

    fn core(root: &Path, agent: &str) -> CasCore {
        let core = CasCore::with_daemon(root.to_owned(), None, None);
        core.set_agent_id_for_testing(agent.to_owned());
        core
    }

    impl EpicWorkerTestHooks for WorkerMcp {
        fn new(root: &Path, agent: &str) -> Self {
            Self(CasService::new(
                core(root, agent),
                #[cfg(feature = "mcp-proxy")]
                None,
            ))
        }

        fn retire_dead_worker(root: &Path, name: &str) -> crate::Result<Option<usize>> {
            service::factory_ops::retire_dead_worker_for_shutdown(root, name, None)
        }

        fn recover_worker_vanished(
            root: &Path,
            agents: &dyn AgentStore,
            agent: &Agent,
            tasks: &[String],
            reason: &str,
        ) {
            service::orphan_recovery::recover_worker_vanished(root, agents, agent, tasks, reason);
        }

        async fn start(root: &Path, agent: &str, task: &str, brief: Option<bool>) -> Reply {
            let core = core(root, agent);
            let id = task.to_owned();
            if brief.is_some() {
                core.cas_task_start_with_options(Parameters(TaskStartRequest {
                    id,
                    brief,
                    force: None,
                }))
                .await
            } else {
                core.cas_task_start(Parameters(IdRequest { id })).await
            }
        }

        async fn task(&self, request: Parameters<TaskRequest>) -> Reply {
            self.0.task(request).await
        }

        async fn coordination(&self, request: Parameters<CoordinationRequest>) -> Reply {
            self.0.coordination(request).await
        }

        async fn factory(&self, request: Parameters<CoordinationRequest>) -> Reply {
            self.0.factory(request).await
        }

        async fn factory_request(&self, request: Parameters<FactoryRequest>) -> Reply {
            self.0.factory_request(request).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cas_ca22_relay_token_is_private_random_and_compared_exactly() {
        let home = tempfile::tempdir().unwrap();
        let hub_root = home.path().canonicalize().unwrap().join(".cas/hub");
        let first = mint(&hub_root, "factory-1").unwrap();
        assert_eq!(first.len(), 64, "256 random bits, hex");
        assert!(first.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(
            read(&hub_root, "factory-1").as_deref(),
            Some(first.as_str())
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&token_path(&hub_root, "factory-1")), 0o600);
            assert_eq!(mode(&hub_root.join("relay-tokens")), 0o700);
        }
        // Each daemon start mints a fresh token.
        let second = mint(&hub_root, "factory-1").unwrap();
        assert_ne!(first, second);
        assert!(matches(Some(&second), &second));
        assert!(!matches(Some(&first), &second), "a stale token is refused");
        assert!(!matches(None, &second), "no header is refused");
        assert!(!matches(Some(""), ""), "an empty token never matches");
        assert!(!matches(Some(&second[..63]), &second));
        remove(&hub_root, "factory-1");
        assert_eq!(read(&hub_root, "factory-1"), None);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            let alias = home.path().join("alias");
            symlink(&hub_root, &alias).unwrap();
            assert!(mint(&alias, "factory-1").is_err());
            let dir = hub_root.join("relay-tokens");
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert!(mint(&hub_root, "factory-1").is_err());
            assert!(!token_path(&hub_root, "factory-1").exists());
        }
    }

    #[test]
    fn cas_ca22_hub_upstream_handshake_presents_the_token() {
        let request = upstream_request(4567, Some("abc123")).unwrap();
        assert_eq!(request.uri().to_string(), "ws://127.0.0.1:4567/");
        assert_eq!(presented_token(&request).as_deref(), Some("abc123"));
        let anonymous = upstream_request(4567, None).unwrap();
        assert_eq!(presented_token(&anonymous), None);
    }
}
