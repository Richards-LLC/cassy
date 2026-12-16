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
pub const RELAY_TOKEN_HEADER: &str = "x-cas-relay-token";

pub fn token_path(hub_root: &Path, session: &str) -> PathBuf {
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
pub fn mint(hub_root: &Path, session: &str) -> anyhow::Result<String> {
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

pub fn read(hub_root: &Path, session: &str) -> Option<String> {
    std::fs::read_to_string(token_path(hub_root, session))
        .ok()
        .map(|token| token.trim().to_owned())
        .filter(|token| !token.is_empty())
}

pub fn remove(hub_root: &Path, session: &str) {
    let _ = std::fs::remove_file(token_path(hub_root, session));
}

/// Constant-time comparison; an empty token never matches.
pub fn matches(presented: Option<&str>, expected: &str) -> bool {
    use subtle::ConstantTimeEq as _;
    match presented {
        Some(presented) if !expected.is_empty() && presented.len() == expected.len() => {
            presented.as_bytes().ct_eq(expected.as_bytes()).into()
        }
        _ => false,
    }
}

pub type HandshakeRequest = tokio_tungstenite::tungstenite::handshake::client::Request;

/// The hub's upstream request to a session daemon, carrying the relay token.
pub fn upstream_request(port: u16, token: Option<&str>) -> anyhow::Result<HandshakeRequest> {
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
pub fn presented_token<B>(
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
pub async fn accept(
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

/// The application MCP calls the epic-worker app tests drive. `cas`
/// implements it for its MCP service; those tests are generic over it.
#[cfg(any(test, feature = "test-support"))]
pub mod worker_tests {
    use std::path::Path;

    use cas_mcp::{CoordinationRequest, FactoryRequest, TaskRequest};
    use cas_store::AgentStore;
    use cas_types::Agent;
    use rmcp::handler::server::wrapper::Parameters;
    use rmcp::model::CallToolResult;

    pub type Reply = Result<CallToolResult, rmcp::ErrorData>;

    #[allow(async_fn_in_trait)]
    pub trait EpicWorkerTestHooks: Sized {
        fn new(root: &Path, agent: &str) -> Self;
        fn retire_dead_worker(root: &Path, name: &str) -> crate::Result<Option<usize>>;
        fn recover_worker_vanished(
            root: &Path,
            agents: &dyn AgentStore,
            agent: &Agent,
            tasks: &[String],
            reason: &str,
        );
        fn project_syncer(
            cas_dir: &Path,
            config: crate::cloud::CloudConfig,
            project_id: &str,
        ) -> crate::cloud::CloudSyncer;
        async fn start(root: &Path, agent: &str, task: &str, brief: Option<bool>) -> Reply;
        async fn task(&self, request: Parameters<TaskRequest>) -> Reply;
        async fn coordination(&self, request: Parameters<CoordinationRequest>) -> Reply;
        async fn factory(&self, request: Parameters<CoordinationRequest>) -> Reply;
        async fn factory_request(&self, request: Parameters<FactoryRequest>) -> Reply;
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
