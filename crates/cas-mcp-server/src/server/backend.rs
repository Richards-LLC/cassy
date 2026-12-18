//! Private child endpoint. Standby negotiation never opens stores, registers
//! an agent or starts background work. Only its owning front can activate it.
use std::path::Path;
use std::sync::{Arc, OnceLock, atomic::{AtomicUsize, Ordering}};
use anyhow::{Context, Result, bail};
use rmcp::{Service, ServiceExt};
use rmcp::model::{ClientRequest, ClientNotification, ProtocolVersion, ServerResult, ServerConfig};
use rmcp::service::{RoleServer, RequestContext, NotificationContext};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::daemon::EmbeddedDaemon;
use crate::tools::CasService;
use super::{CasCore, ServerHooks};

#[derive(Clone)]
pub struct Switchable {
    pub passive: CasService,
    pub active: Arc<OnceLock<CasService>>,
    handlers: Arc<AtomicUsize>,
    idle: Arc<tokio::sync::Notify>,
}

struct HandlerPermit(Switchable);
impl Drop for HandlerPermit {
    fn drop(&mut self) {
        if self.0.handlers.fetch_sub(1, Ordering::AcqRel) == 1 { self.0.idle.notify_waiters(); }
    }
}

impl Switchable {
    pub fn standby(root: std::path::PathBuf) -> Self {
        let core = CasCore::with_daemon(root, None, None);
        #[cfg(feature = "mcp-proxy")]
        let passive = CasService::new(core, None);
        #[cfg(not(feature = "mcp-proxy"))]
        let passive = CasService::new(core);
        Self { passive, active: Arc::new(OnceLock::new()), handlers: Arc::new(AtomicUsize::new(0)),
            idle: Arc::new(tokio::sync::Notify::new()) }
    }

    pub async fn activate(
        &self,
        prepare: impl std::future::Future<Output = Result<super::runtime::PreparedService>>,
    ) -> Result<Option<Arc<EmbeddedDaemon>>> {
        let (service, daemon) = prepare.await?;
        let _ = self.active.set(service);
        Ok(daemon)
    }

    fn permit(&self) -> HandlerPermit {
        self.handlers.fetch_add(1, Ordering::AcqRel);
        HandlerPermit(self.clone())
    }

    pub async fn wait_idle(&self) {
        loop {
            let changed = self.idle.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.handlers.load(Ordering::Acquire) == 0 {
                let service = self.active.get().unwrap_or(&self.passive);
                service.tool_work.wait_idle().await;
                if self.handlers.load(Ordering::Acquire) == 0 { return; }
            }
            changed.await;
        }
    }
}

impl Service<RoleServer> for Switchable {
    fn handle_request(&self, request: ClientRequest, context: RequestContext<RoleServer>)
        -> impl std::future::Future<Output=Result<ServerResult, rmcp::ErrorData>> + Send + '_ {
        let permit = self.permit();
        async move {
            let _permit = permit;
            let service = match self.active.get() {
                Some(service) => service,
                None if matches!(&request, ClientRequest::InitializeRequest(_)
                    | ClientRequest::ListToolsRequest(_) | ClientRequest::PingRequest(_)) => &self.passive,
                None => return Err(rmcp::ErrorData::internal_error("MCP backend is not active", None)),
            };
            Service::handle_request(service, request, context).await
        }
    }

    fn handle_notification(&self, notification: ClientNotification, context: NotificationContext<RoleServer>)
        -> impl std::future::Future<Output=Result<(), rmcp::ErrorData>> + Send + '_ {
        let permit = self.permit();
        async move {
            let _permit = permit;
            Service::handle_notification(self.active.get().unwrap_or(&self.passive), notification, context).await
        }
    }

    fn get_info(&self) -> ServerConfig {
        Service::get_info(self.active.get().unwrap_or(&self.passive))
    }

    fn supported_protocol_versions(&self) -> std::borrow::Cow<'static, [ProtocolVersion]> {
        Service::supported_protocol_versions(self.active.get().unwrap_or(&self.passive))
    }
}

/// FD ownership is established from a live Unix stream socket and its peer,
/// never an environment-provided session or harness PID.
fn control_socket(fd: i32) -> Result<tokio::net::UnixStream> {
    use std::os::fd::FromRawFd;
    if fd < 3 { bail!("private MCP control requires a separate socket descriptor") }
    let mut kind: libc::c_int = 0;
    let mut len = std::mem::size_of_val(&kind) as libc::socklen_t;
    // SAFETY: the output pointers describe live appropriately-sized values;
    // getsockopt checks that the untrusted descriptor is an open socket.
    let valid = unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_TYPE,
        (&mut kind as *mut libc::c_int).cast(), &mut len) };
    if valid != 0 || kind != libc::SOCK_STREAM { bail!("invalid private MCP control socket") }
    // SAFETY: the descriptor above is valid, is transferred exclusively to
    // this private entry point, and is now owned by the UnixStream.
    let stream = unsafe { std::os::unix::net::UnixStream::from_raw_fd(fd) };
    stream.set_nonblocking(true)?;
    let stream = tokio::net::UnixStream::from_std(stream)?;
    let peer = stream.peer_cred()?;
    let parent = std::os::unix::process::parent_id();
    // SAFETY: geteuid is a plain process identity query.
    if peer.uid() != unsafe { libc::geteuid() } || peer.pid() != Some(parent as i32) {
        bail!("private MCP control peer is not the owning front");
    }
    let executable = crate::agent_id::process_executable(parent).context("read owning front executable")?;
    let command = crate::agent_id::process_commandline(parent).context("read owning front arguments")?;
    if !is_front_process(&executable, &std::env::current_exe()?, &command) {
        bail!("private MCP backend parent is not a stable cas serve front");
    }
    let launcher = crate::agent_id::get_parent_of_pid(parent).context("owning front's harness is unavailable")?;
    crate::agent_id::bind_mcp_front_harness(crate::agent_id::mcp_front_harness(launcher))?;
    Ok(stream)
}

fn executable_name(path: &Path) -> Option<&[u8]> {
    let name = path.file_name()?.as_encoded_bytes();
    #[cfg(target_os = "linux")]
    let name = name.strip_suffix(b" (deleted)").unwrap_or(name);
    Some(name)
}

fn is_front_process(executable: &Path, current: &Path, command: &[u8]) -> bool {
    let mut args = command.split(|byte| *byte == 0).skip(1);
    executable_name(executable).is_some_and(|name| Some(name) == executable_name(current))
        && args.clone().any(|arg| arg == b"serve")
        && !args.any(|arg| arg == b"--backend")
}

async fn control_reply(output: &mut (impl tokio::io::AsyncWrite + Unpin), reply: &Value) -> Result<()> {
    output.write_all(&serde_json::to_vec(reply)?).await?;
    output.write_all(b"\n").await?;
    output.flush().await?;
    Ok(())
}

fn startup_diagnostic(error: &anyhow::Error, format_error: fn(&anyhow::Error) -> String) -> String {
    let mut diagnostic = format_error(error);
    if let Some(suggestion) = error.downcast_ref::<crate::error::CasError>()
        .and_then(crate::error::CasError::suggestion)
    {
        diagnostic.push_str("\nSuggestion:\n");
        diagnostic.push_str(suggestion);
    }
    diagnostic
}

pub(crate) async fn run(fd: i32, standby: bool, hooks: ServerHooks) -> Result<()> {
    let mut control = control_socket(fd)?;
    let front_pid = std::os::unix::process::parent_id();
    let harness_pid = crate::agent_id::get_cc_pid_for_mcp();
    let harness_starttime = crate::daemon::read_pid_starttime(harness_pid);
    let root = super::runtime::resolve_mcp_serve_root()?;
    let watchdog = super::parent_watchdog::spawn(hooks.classify_parent);
    if !crate::store::detect::cas_store_present(&root) {
        let error = anyhow::anyhow!("no initialized Cassy store; run cas init first");
        if !standby {
            let diagnostic = startup_diagnostic(&error, hooks.format_error);
            control_reply(&mut control, &json!({"error":diagnostic})).await?;
        }
        return Err(error);
    }
    if standby && crate::migration::check_migrations(&root)?.has_pending() {
        bail!("candidate requires schema migrations; reconnect after an explicit migration instead");
    }
    let switchable = Switchable::standby(root.clone());
    let input = super::pre_initialize_guard::spawn(tokio::io::stdin(), tokio::io::stdout());
    let prepare = || {
        super::runtime::prepare_service_with_credentials(
            root.clone(),
            #[cfg(feature = "mcp-proxy")]
            hooks.load_proxy_credentials,
        )
    };
    let mut daemon = None;
    if !standby {
        // Initial startup retains the eager store/schema checks and readiness
        // banner even before a client sends initialize. Replacements stay inert.
        daemon = match switchable.activate(prepare()).await {
            Ok(prepared) => prepared,
            Err(error) => {
                let diagnostic = startup_diagnostic(&error, hooks.format_error);
                control_reply(&mut control, &json!({"error":diagnostic})).await?;
                return Err(error);
            }
        };
        control_reply(&mut control, &json!({"event":"ready"})).await?;
    }
    let server = switchable.clone().serve((input, tokio::io::stdout())).await?;
    let cancel = server.cancellation_token();
    let waiting = server.waiting();
    tokio::pin!(waiting);
    let (read, mut write) = control.into_split();
    let mut control = BufReader::new(read);
    let mut retire = false;
    let end_reason = loop {
        let mut line = String::new();
        tokio::select! {
            result = &mut waiting => {
                if let Err(error) = result { serve_stderr!("[Cassy] MCP backend terminated: {error}"); }
                break "transport_eof";
            }
            () = watchdog.tripped() => break "parent_watchdog",
            count = control.read_line(&mut line) => {
                if count? == 0 { break "front_eof"; }
                if line.len() > 4096 { bail!("private MCP control frame is too large") }
                let request: Value = serde_json::from_str(&line)?;
                let result = match request["action"].as_str() {
                    Some("activate") if switchable.active.get().is_none() => {
                        match switchable.activate(prepare()).await {
                            Ok(running_daemon) => {
                                daemon = running_daemon;
                                Ok(())
                            }
                            Err(error) => Err(error),
                        }
                    }
                    Some("activate") => Ok(()),
                    Some("resume") => {
                        if let Some(service) = switchable.active.get()
                            && let Some(Some(id)) = service.inner.agent_id.get() {
                            service.inner.ensure_agent_active(id).map_err(|error| anyhow::anyhow!("{error}"))
                        } else { Ok(()) }
                    }
                    Some("idle") => { switchable.wait_idle().await; Ok(()) }
                    Some("retire") => { switchable.wait_idle().await; retire = true; Ok(()) }
                    _ => Err(anyhow::anyhow!("unknown private backend control action")),
                };
                let reply = match result {
                    Ok(()) => json!({"id":request["id"], "ok":true}),
                    Err(error) => json!({"id":request["id"], "ok":false, "error":error.to_string()}),
                };
                control_reply(&mut write, &reply).await?;
                if retire { break "backend_retired"; }
            }
        }
    };
    cancel.cancel();
    if let Some(daemon) = daemon { daemon.shutdown(); }
    // Retirement is a transport replacement, never a session shutdown.
    // A rejected standby also never owned the session's task leases.
    if !retire && switchable.active.get().is_some()
        && !crate::daemon::pid_alive(front_pid)
        && !super::runtime::live_factory_worker_harness(harness_pid, harness_starttime)
        && owns_orphaned_backend(&root, front_pid) {
        if let Ok(id) = crate::agent_id::read_session_for_mcp(&root) {
            super::runtime::release_agent_tasks(&root, &id, end_reason)?;
        }
    }
    Ok(())
}

// The front is gone, so only this backend's recorded process lifetime can
// identify the session that cleanup may release.
fn owns_orphaned_backend(root: &Path, front_pid: u32) -> bool {
    super::front::reported_state(root, front_pid).is_some_and(|state| {
        state.backend_pid == std::process::id()
            && crate::daemon::pid_matches_fingerprint(state.backend_pid, state.backend_starttime)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orphan_cleanup_checks_the_legacy_backend_fingerprint() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp-fronts/42.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let pid = std::process::id();
        let start = crate::daemon::read_pid_starttime(pid).unwrap();
        for stamp in [start, u64::MAX] {
            let report = json!({
                "front_pid":42, "harness_pid":41, "backend_pid":pid,
                "front_version":"1", "backend_version":"2",
                "front_starttime":1, "backend_starttime":stamp,
            });
            std::fs::write(&path, report.to_string()).unwrap();
            assert_eq!(owns_orphaned_backend(dir.path(), 42), stamp == start);
        }
    }

    #[test]
    fn front_ownership_requires_cas_serve_without_backend() {
        let current = Path::new("/installed/cas");
        let front = Path::new("/path with spaces/cas");
        let serve = b"/path with spaces/cas\0serve\0";
        assert!(is_front_process(front, current, serve));
        assert!(!is_front_process(Path::new("/bin/other"), current, serve));
        assert!(!is_front_process(front, current, b"cas\0not serve\0"));
        assert!(!is_front_process(front, current, b"cas\0serve\0--backend\0"));
        #[cfg(target_os = "linux")]
        assert!(is_front_process(Path::new("/path with spaces/cas (deleted)"), current, serve));
    }

    #[tokio::test]
    async fn standby_negotiates_real_rmcp_without_opening_a_store_cas_81c4() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("absent-cas-root");
        let standby = Switchable::standby(root.clone());
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let server = tokio::spawn(async move {
            standby.serve(server_io).await.unwrap().waiting().await.unwrap();
        });
        let client = ().serve(client_io).await.unwrap();
        let peer_info = client.peer_info().expect("server initialize result");
        assert_eq!(
            peer_info.capabilities.tools.as_ref().and_then(|tools| tools.list_changed),
            Some(true),
            "server must advertise tools.listChanged for additive hot-swap refreshes"
        );
        let tools = client.list_tools(None).await.unwrap();
        assert!(!tools.tools.is_empty());
        assert!(!root.exists(), "standby handshake/tools must not create a store or register an agent");
        client.cancel().await.unwrap();
        server.await.unwrap();
    }
}
