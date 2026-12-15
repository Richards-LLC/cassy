//! Long-lived local helper server for external orchestration tools.
//!
//! This is intended to replace repeated `cas ... --json` subprocess calls with a single
//! long-running process that reads/writes Cassy stores directly.

mod factory;
mod http;
mod routes;
pub(crate) mod session;
mod sse;
pub(crate) mod types;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result};
use tiny_http::{HTTPVersion, Header, Method, Response, Server};

use crate::bridge::server::factory::handle_factory_start;
use crate::bridge::server::http::{error_response, json_response, require_auth, url_decode};
use crate::bridge::server::routes::handle_session_routes;
use crate::bridge::server::sse::handle_session_events_sse_request;
use crate::bridge::server::types::{
    Health, ServeInfo, SessionListJson, StartFactoryRequest, session_json,
};
pub use crate::ops::bridge::serve;

/// The CLI supplies the local factory records and daemon operations.
pub(crate) struct BridgeServerHost;

type SessionInfo = <BridgeServerHost as BridgeServerHooks>::SessionInfo;
type SupervisorPhase = <BridgeServerHost as BridgeServerHooks>::SupervisorPhase;

pub(crate) trait BridgeServerHooks {
    type SessionInfo;
    type SupervisorPhase;

    fn list_sessions() -> std::io::Result<Vec<Self::SessionInfo>>;
    fn find_session(name: &str) -> std::io::Result<Option<Self::SessionInfo>>;
    fn find_session_for_project(project: &str) -> std::io::Result<Option<Self::SessionInfo>>;
    fn generate_session_name(project: &str) -> String;
    fn supervisor_phase_for_session(
        root: &Path,
        project: &Path,
        session: &str,
        supervisor: &str,
    ) -> Option<Self::SupervisorPhase>;
    fn enqueue_external_message(
        root: &Path,
        from: &str,
        target: &str,
        message: &str,
        no_wrap: bool,
    ) -> Result<i64>;
    fn injection_status_reached_transport(status: &str) -> bool;
}

#[cfg(test)]
pub(crate) trait BridgeServerTestHooks {
    type SessionMetadata;
    type Observation;
    type EpicStatusOptions;
    type EpicStatusCollection;

    fn create_metadata(
        name: &str,
        pid: u32,
        supervisor: &str,
        workers: &[String],
        epic: Option<&str>,
        project: Option<&str>,
        port: Option<u16>,
    ) -> Self::SessionMetadata;
    fn save_metadata(metadata: &Self::SessionMetadata) -> std::io::Result<()>;
    fn metadata_path(name: &str) -> std::path::PathBuf;
    fn persist_session_metadata_pinned_epic_id_at(
        path: &Path,
        epic: Option<&str>,
    ) -> std::io::Result<()>;
    fn apply_factory_worker_metadata(worker: &mut cas_types::Agent, clone_path: Option<&str>);
    fn worker_liveness_for_agent(
        root: &Path,
        worker: &cas_types::Agent,
        now: chrono::DateTime<chrono::Utc>,
        stall_secs: i64,
    ) -> Self::Observation;
    fn forget_commit_facts();
    fn collect_epic_branch_statuses_with_options(
        tasks: &[cas_types::Task],
        branch: &str,
        repo: &Path,
        options: Self::EpicStatusOptions,
    ) -> Self::EpicStatusCollection;
}

const STATUS_CACHE_TTL_MS: u64 = 250;

pub(crate) struct ServerOptions {
    pub bind: String,
    pub port: u16,
    pub cas_root: Option<std::path::PathBuf>,
    pub token: Option<String>,
    pub no_auth: bool,
    pub cors_allow_origin: Option<String>,
    pub json: bool,
}

impl ServerOptions {
    pub fn serve(self) -> Result<()> {
        use std::io::Write;

        let token = if self.no_auth {
            None
        } else {
            Some(
                self.token
                    .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            )
        };

        let addr = format!("{}:{}", self.bind, self.port);
        let server =
            Server::http(&addr).map_err(|e| anyhow::anyhow!("Failed to bind {addr}: {e}"))?;

        let port = server
            .server_addr()
            .to_ip()
            .map(|a| a.port())
            .unwrap_or(self.port);

        let base_url = format!("http://{}:{}", self.bind, port);
        let info = ServeInfo {
            schema_version: 1,
            bind: self.bind,
            port,
            base_url: base_url.clone(),
            cas_root: self
                .cas_root
                .as_ref()
                .map(|p| p.to_string_lossy().to_string()),
            token,
            auth_enabled: !self.no_auth,
        };

        if self.json {
            // One line JSON so callers can read a single line from stdout.
            println!("{}", serde_json::to_string(&info)?);
            let _ = std::io::stdout().flush();
        } else {
            println!("Cassy Bridge Server");
            println!("  Base URL: {base_url}");
            if let Some(ref t) = info.token {
                println!("  Token:    {t}");
            } else {
                println!("  Token:    (disabled)");
            }
        }
        // From here on this is a long-lived server: a client that drops an SSE
        // stream or a response mid-write must not kill it (cas-5918). The startup
        // banner above still exits quietly if its reader is already gone.
        cas_runtime::server_signals::ignore_sigpipe_for_server();

        serve_requests(server, info, self.cors_allow_origin, self.cas_root)
    }
}

fn serve_requests(
    server: Server,
    info: ServeInfo,
    cors: Option<String>,
    fallback_cas_root: Option<std::path::PathBuf>,
) -> Result<()> {
    let shutdown = Arc::new(AtomicBool::new(false));

    // Cache only the expensive aggregated status endpoint.
    let status_cache: std::sync::Mutex<
        std::collections::HashMap<String, (std::time::Instant, Vec<u8>)>,
    > = std::sync::Mutex::new(std::collections::HashMap::new());

    for mut req in server.incoming_requests() {
        if shutdown.load(Ordering::Relaxed) {
            break;
        }

        // CORS preflight
        if req.method() == &Method::Options {
            let resp = Response::empty(204);
            let resp = if let Some(ref origin) = cors {
                let mut resp = resp;
                resp.add_header(
                    Header::from_bytes("Access-Control-Allow-Origin", origin.as_bytes()).unwrap(),
                );
                resp.add_header(
                    Header::from_bytes(
                        "Access-Control-Allow-Headers",
                        "authorization, content-type",
                    )
                    .unwrap(),
                );
                resp.add_header(
                    Header::from_bytes("Access-Control-Allow-Methods", "GET, POST, OPTIONS")
                        .unwrap(),
                );
                resp
            } else {
                resp
            };
            let _ = req.respond(resp);
            continue;
        }

        if let Err(code) = require_auth(&req, info.token.as_deref(), !info.auth_enabled) {
            let _ = req.respond(error_response(
                tiny_http::StatusCode(401),
                code,
                "Unauthorized",
                cors.as_deref(),
            ));
            continue;
        }

        let url = req.url().to_string();
        let (path_str, query_str) = url.split_once('?').unwrap_or((&url, ""));
        // Keep &str for normal routing, but also create owned copies for SSE threads.
        let path = path_str.to_string();
        let query = query_str.to_string();

        // SSE session events stream is long-lived, so it must not block the main accept loop.
        // Handle it on a dedicated thread and continue accepting other requests.
        if req.method() == &Method::Get
            && path_str.starts_with("/v1/sessions/")
            && path_str.ends_with("/events")
        {
            if req.http_version() == &HTTPVersion(1, 0) {
                let _ = req.respond(error_response(
                    tiny_http::StatusCode(505),
                    "http_version_not_supported",
                    "SSE requires HTTP/1.1",
                    cors.as_deref(),
                ));
                continue;
            }

            let cors2 = cors.clone();
            let fallback2 = fallback_cas_root.clone();
            let shutdown2 = shutdown.clone();
            std::thread::spawn(move || {
                handle_session_events_sse_request(req, path, query, cors2, fallback2, shutdown2);
            });
            continue;
        }

        let respond = match (req.method(), path_str) {
            (&Method::Get, "/v1/health") => Ok(json_response(
                tiny_http::StatusCode(200),
                &Health {
                    schema_version: 1,
                    ok: true,
                },
                cors.as_deref(),
            )),

            (&Method::Post, "/v1/shutdown") => {
                shutdown.store(true, Ordering::Relaxed);
                server.unblock();
                Ok(json_response(
                    tiny_http::StatusCode(200),
                    &Health {
                        schema_version: 1,
                        ok: true,
                    },
                    cors.as_deref(),
                ))
            }

            (&Method::Post, "/v1/factory/start") => {
                let mut body = String::new();
                req.as_reader().read_to_string(&mut body)?;
                let start: StartFactoryRequest = serde_json::from_str(&body)
                    .with_context(|| "Invalid JSON body for factory start request")?;
                handle_factory_start(start, cors.as_deref())
            }

            (&Method::Get, "/v1/sessions") => {
                let mut sessions = BridgeServerHost::list_sessions()?;

                // Parse query params
                let mut name = None;
                let mut project_dir = None;
                let mut attachable_only = false;
                let mut running_only = false;
                for pair in query_str.split('&').filter(|s| !s.is_empty()) {
                    let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                    let v = url_decode(v);
                    match k {
                        "name" if !v.is_empty() => name = Some(v),
                        "project_dir" if !v.is_empty() => project_dir = Some(v),
                        "attachable_only" => attachable_only = v == "1" || v == "true",
                        "running_only" => running_only = v == "1" || v == "true",
                        _ => {}
                    }
                }

                if running_only {
                    sessions.retain(|s| s.is_running);
                }
                if attachable_only {
                    sessions.retain(|s| s.can_attach());
                }
                if let Some(ref name) = name {
                    sessions.retain(|s| &s.name == name);
                }
                if let Some(project_dir) = project_dir {
                    sessions.retain(|s| s.metadata.project_dir.as_ref() == Some(&project_dir));
                }

                let out = SessionListJson {
                    schema_version: 1,
                    sessions: sessions.iter().map(session_json).collect(),
                };
                Ok(json_response(
                    tiny_http::StatusCode(200),
                    &out,
                    cors.as_deref(),
                ))
            }

            _ if path_str.starts_with("/v1/sessions/") => handle_session_routes(
                &mut req,
                path_str,
                query_str,
                cors.as_deref(),
                fallback_cas_root.as_deref(),
                &status_cache,
                STATUS_CACHE_TTL_MS,
            ),

            _ => Ok(error_response(
                tiny_http::StatusCode(404),
                "not_found",
                "Unknown route",
                cors.as_deref(),
            )),
        };

        match respond {
            Ok(resp) => {
                let _ = req.respond(resp);
            }
            Err(e) => {
                let _ = req.respond(error_response(
                    tiny_http::StatusCode(500),
                    "internal_error",
                    e.to_string(),
                    cors.as_deref(),
                ));
            }
        }
    }

    Ok(())
}
