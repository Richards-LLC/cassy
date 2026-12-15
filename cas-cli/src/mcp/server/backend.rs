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

use crate::mcp::daemon::EmbeddedDaemon;
use crate::mcp::tools::CasService;
use super::{CasCore, ServerHooks};

#[derive(Clone)]
struct Switchable {
    passive: CasService,
    active: Arc<OnceLock<CasService>>,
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
    fn standby(root: std::path::PathBuf) -> Self {
        let core = CasCore::with_daemon(root, None, None);
        #[cfg(feature = "mcp-proxy")]
        let passive = CasService::new(core, None);
        #[cfg(not(feature = "mcp-proxy"))]
        let passive = CasService::new(core);
        Self { passive, active: Arc::new(OnceLock::new()), handlers: Arc::new(AtomicUsize::new(0)),
            idle: Arc::new(tokio::sync::Notify::new()) }
    }

    async fn activate(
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

    async fn wait_idle(&self) {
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
    let harness = crate::agent_id::get_parent_of_pid(parent).context("owning front's harness is unavailable")?;
    crate::agent_id::bind_mcp_front_harness(harness)?;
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

pub(in crate::mcp) async fn run(fd: i32, standby: bool, hooks: ServerHooks) -> Result<()> {
    let mut control = control_socket(fd)?;
    let front_pid = std::os::unix::process::parent_id();
    let harness_pid = crate::agent_id::get_cc_pid_for_mcp();
    let harness_starttime = crate::mcp::daemon::read_pid_starttime(harness_pid);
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
        && !crate::mcp::daemon::pid_alive(front_pid)
        && !super::runtime::live_factory_worker_harness(harness_pid, harness_starttime)
        && super::front::reported_state(&root, front_pid)
            .is_some_and(|state| state.backend_pid == std::process::id()) {
        if let Ok(id) = crate::agent_id::read_session_for_mcp(&root) {
            super::runtime::release_agent_tasks(&root, &id, end_reason)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[tokio::test(start_paused = true)]
    async fn background_tool_work_defers_backend_swap_cas_5fd5() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let backend = Switchable::standby(dir.path().join(".cas"));
        let service = backend.passive.clone();
        backend.active.set(service.clone()).ok().unwrap();
        let finish = Arc::new(tokio::sync::Notify::new());
        let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let work_finish = finish.clone();
        let work_finished = finished.clone();
        let arguments = json!({"action":"close", "id":"cas-background"});
        let response = service.call_with_deadline_and_grace("task", arguments.as_object(),
            std::time::Duration::from_secs(60), std::time::Duration::ZERO, async move {
                crate::mcp::tools::service::mutation_receipt::task_terminal_committed("cas-background");
                work_finish.notified().await;
                work_finished.store(true, Ordering::Release);
                Ok(rmcp::model::CallToolResult::success(Vec::new()))
            }).await.unwrap();
        assert_ne!(response.is_error, Some(true));
        assert!(!finished.load(Ordering::Acquire), "the response must precede background completion");
        // The front times out in another process. Its abandoned idle request
        // stays alive in this backend, including after the 45s switch budget.
        let idle_backend = backend.clone();
        let idle = tokio::spawn(async move { idle_backend.wait_idle().await });
        tokio::task::yield_now().await;
        tokio::time::advance(std::time::Duration::from_secs(46)).await;
        assert!(!idle.is_finished(), "background work still prevents retirement");
        let fresh = tokio::time::timeout(std::time::Duration::from_secs(1),
            service.call_with_deadline_and_grace("task", Some(&serde_json::Map::new()),
                std::time::Duration::from_secs(55), std::time::Duration::ZERO,
                async { Ok(rmcp::model::CallToolResult::success(Vec::new())) })).await
            .expect("an idle wait past the front timeout must not block a new tool before its budget starts")
            .unwrap();
        assert_ne!(fresh.is_error, Some(true));
        assert!(!idle.is_finished(), "the fresh call cannot release the unfinished background work");
        finish.notify_one();
        idle.await.expect("backend idle completes once background work finishes");
        assert!(finished.load(Ordering::Acquire));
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
        let tools = client.list_tools(None).await.unwrap();
        assert!(!tools.tools.is_empty());
        assert!(!root.exists(), "standby handshake/tools must not create a store or register an agent");
        client.cancel().await.unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn standby_heartbeats_and_renews_crown_during_slow_sync_cas_1045() {
        use std::time::Duration;

        use crate::mcp::tools::service::agent_liveness::{
            WORKER_STALE_SECS, evaluate_supervision_liveness_with,
        };

        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let root = crate::store::init_cas_dir(&env.home().join("project")).unwrap();
        // An absent project proxy config installs the managed user upstream.
        // Keep this fixture's only network traffic on its Cloud mock.
        #[cfg(feature = "mcp-proxy")]
        std::fs::write(root.join("proxy.toml"), "[servers]\n").unwrap();
        let id = "standby-supervisor-cas-1045";
        env.set("CAS_ROOT", &root);
        env.set("CAS_SESSION_ID", id);
        env.set("CAS_AGENT_NAME", id);
        env.set("CAS_AGENT_ROLE", "supervisor");
        crate::cloud::set_canonical_id_in_config_toml(&root, "standby-heartbeat").unwrap();

        let quality_started = Arc::new(tokio::sync::Notify::new());
        let release_quality = Arc::new(tokio::sync::Semaphore::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let team = "550e8400-e29b-41d4-a716-446655440000";
        let mut cloud = crate::cloud::CloudConfig {
            endpoint: format!("http://{}", listener.local_addr().unwrap()),
            token: Some("synthetic-standby-token".into()),
            ..Default::default()
        };
        cloud.set_team(team, "fixture-team");
        cloud.save_to_cas_dir(&root).unwrap();
        let app = axum::Router::new()
            .route(
                "/api/teams/{team}/sync/pull",
                axum::routing::get(|| async {
                    axum::Json(json!({
                        "entries": [], "tasks": [], "rules": [], "skills": [],
                        "task_dependencies": [], "pulled_at": "2026-11-12T00:00:00Z",
                    }))
                }),
            )
            .route("/api/teams/{team}/quality-events", {
                let started = quality_started.clone();
                let release = release_quality.clone();
                axum::routing::get(move || {
                    let started = started.clone();
                    let release = release.clone();
                    async move {
                        started.notify_one();
                        let _ = release.acquire().await;
                        axum::Json(json!({"events": [], "next_cursor": null}))
                    }
                })
            });
        let http = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let backend = Switchable::standby(root.clone());
        let agents = crate::store::open_agent_store(&root).unwrap();
        assert!(agents.get(id).is_err(), "standby cannot register a supervisor");
        let prepare = super::super::runtime::prepare_service_with_credentials(
            root.clone(),
            #[cfg(feature = "mcp-proxy")]
            |_| panic!("the fixture has no machine proxy credentials"),
        );
        let daemon = backend.activate(prepare).await.unwrap().unwrap();
        let mut last_heartbeat = agents.get(id).unwrap().last_heartbeat;
        assert!(crate::cloud::crown::snapshot(&root).is_none());
        tokio::time::timeout(Duration::from_secs(10), quality_started.notified())
            .await
            .expect("startup quality sync did not reach the held Cloud request");

        // Advance the daemon timer while keeping startup sync held. No MCP
        // call refreshes the registered timestamp or the local crown record.
        for _ in 0..2 {
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(30)).await;
            tokio::time::resume();
            last_heartbeat = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let heartbeat = agents.get(id).unwrap().last_heartbeat;
                    if heartbeat > last_heartbeat {
                        break heartbeat;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("the activated supervisor heartbeat stalled during startup sync");
        }
        let crown = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(crown) = crate::cloud::crown::snapshot(&root) {
                    break crown;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the activated supervisor crown stalled during startup sync");
        assert_eq!(crown.holder.agent_id, id);
        assert!(crown.holder.expires_at > crown.observed_at);
        let agent = agents.get(id).unwrap();
        assert!(evaluate_supervision_liveness_with(&agent, false, WORKER_STALE_SECS).is_live());

        daemon.shutdown();
        release_quality.close();
        tokio::time::timeout(Duration::from_secs(10), async {
            while daemon.status().await.running {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the retired backend daemon did not stop");
        http.abort();
    }
}
