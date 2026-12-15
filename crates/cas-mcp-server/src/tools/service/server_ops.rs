//! `server_start` / `server_stop` / `server_list` (cas-7c93, GH #87).
//!
//! The sanctioned lifecycle for servers an agent needs to keep running. The
//! process work lives in the host behind [`ServerRegistryHooks`]; this file is
//! the MCP surface over it, and the operator-facing rendering that answers
//! "what is listening and who started it" without `ps`/`lsof` archaeology.

use crate::tools::service::imports::*;
use crate::tools::{Application, HostValue};
use std::{io, path::Path};

/// Lifecycle state of a registry entry. `Running` is a claim about the last
/// observation; resolve [`ServerLiveness`] before acting on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerState {
    Running,
    Stopped,
    Dead,
}

impl ServerState {
    pub(crate) fn label(self) -> &'static str {
        match self {
            ServerState::Running => "running",
            ServerState::Stopped => "stopped",
            ServerState::Dead => "dead",
        }
    }
}

/// Live verdict on a record's pid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerLiveness {
    Live,
    Gone,
    Replaced,
    Unverifiable,
}

/// A registered server, carried intact (including its process fingerprints
/// and the host's Docker workload) between lookup, authorization and stop.
#[derive(Debug, Clone)]
pub struct RegisteredServer {
    pub id: String,
    pub name: String,
    pub command: String,
    pub cwd: std::path::PathBuf,
    pub pid: u32,
    pub pgid: Option<u32>,
    pub process_group_scope: Option<u32>,
    pub pid_starttime: Option<u64>,
    pub expected_port: Option<u16>,
    pub owner_task: Option<String>,
    pub owner_worker: Option<String>,
    pub owner_agent_id: Option<String>,
    pub factory_session: Option<String>,
    pub shared: bool,
    pub cgroup: Option<std::path::PathBuf>,
    pub log_path: Option<std::path::PathBuf>,
    pub docker: Option<HostValue>,
    pub started_at: chrono::DateTime<chrono::Utc>,
    pub state: ServerState,
    pub ended_at: Option<chrono::DateTime<chrono::Utc>>,
    pub ended_detail: Option<String>,
}

/// What `server_start` asks the host to launch.
#[derive(Debug, Clone)]
pub struct ServerSpec {
    pub name: String,
    pub command: String,
    pub cwd: std::path::PathBuf,
    pub expected_port: Option<u16>,
    pub owner_task: Option<String>,
    pub owner_worker: Option<String>,
    pub factory_session: Option<String>,
    pub owner_agent_id: Option<String>,
    pub shared: bool,
}

/// Result of a stop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopOutcome {
    Stopped { pid: u32, ports: Vec<u16> },
    AlreadyGone,
    RefusedUnverified(ServerLiveness),
}

/// The process work behind the server registry.
pub trait ServerRegistryHooks: std::any::Any + Send + Sync {
    fn find(&self, root: &Path, handle: &str) -> io::Result<Option<RegisteredServer>>;
    fn list(&self, root: &Path) -> io::Result<Vec<RegisteredServer>>;
    fn refresh(&self, root: &Path) -> io::Result<Vec<RegisteredServer>>;
    fn prune_history(&self, root: &Path, records: &[RegisteredServer]) -> io::Result<usize>;
    fn start(&self, root: &Path, spec: &ServerSpec) -> io::Result<RegisteredServer>;
    fn stop(&self, root: &Path, record: &RegisteredServer) -> io::Result<StopOutcome>;
    fn liveness(&self, record: &RegisteredServer) -> ServerLiveness;
    fn listening_ports(&self, record: &RegisteredServer) -> Vec<u16>;
    fn live_descendant_count(&self, record: &RegisteredServer) -> usize;

    #[cfg(any(test, feature = "test-support"))]
    #[allow(unused_variables)]
    fn write_record(&self, root: &Path, record: &RegisteredServer) -> io::Result<()> {
        unreachable!("the cas application implements this test hook")
    }
}

static HOST: std::sync::OnceLock<&'static dyn ServerRegistryHooks> = std::sync::OnceLock::new();

/// Install the application's server registry. Installing the same host
/// again is a no-op; a different host is refused.
pub fn install(host: &'static dyn ServerRegistryHooks) {
    let installed = *HOST.get_or_init(|| host);
    crate::host::refuse_a_different_host(installed, host, "Cassy server registry");
}

fn host() -> &'static dyn ServerRegistryHooks {
    *HOST
        .get()
        .expect("Cassy server registry host is not installed")
}

impl Application {
    pub(crate) fn find(root: &Path, handle: &str) -> io::Result<Option<RegisteredServer>> {
        host().find(root, handle)
    }

    pub(crate) fn list(root: &Path) -> io::Result<Vec<RegisteredServer>> {
        host().list(root)
    }

    pub(crate) fn refresh(root: &Path) -> io::Result<Vec<RegisteredServer>> {
        host().refresh(root)
    }

    pub(crate) fn prune_history(root: &Path, records: &[RegisteredServer]) -> io::Result<usize> {
        host().prune_history(root, records)
    }

    pub(crate) fn start(root: &Path, spec: &ServerSpec) -> io::Result<RegisteredServer> {
        host().start(root, spec)
    }

    pub(crate) fn stop(root: &Path, record: &RegisteredServer) -> io::Result<StopOutcome> {
        host().stop(root, record)
    }

    pub(crate) fn liveness(record: &RegisteredServer) -> ServerLiveness {
        host().liveness(record)
    }

    pub(crate) fn listening_ports(record: &RegisteredServer) -> Vec<u16> {
        host().listening_ports(record)
    }

    pub fn live_descendant_count(record: &RegisteredServer) -> usize {
        host().live_descendant_count(record)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn write_record(root: &Path, record: &RegisteredServer) -> io::Result<()> {
        host().write_record(root, record)
    }
}

const DEFAULT_SERVER_LIST_LIMIT: usize = 20;
const MAX_SERVER_LIST_LIMIT: usize = 50;
const SERVER_LINE_BYTES: usize = 512;

/// Bound bytes (including UTF-8) and collapse control characters before a
/// registry field reaches the single-line MCP listing.
fn compact_server_text(value: &str, max_bytes: usize) -> String {
    let mut out = String::new();
    for c in value.chars() {
        let c = if c.is_control() || c.is_whitespace() {
            ' '
        } else {
            c
        };
        if out.len() + c.len_utf8() > max_bytes.saturating_sub(3) {
            out.push_str("...");
            return out;
        }
        out.push(c);
    }
    out
}

/// How a registry entry reads in `server_list`.
///
/// Kept separate from the handler so the rendering rules — including "a
/// shared entry must say it survives teardown" and the live descendant count
/// — are unit-testable without spawning a server.
pub fn render_server_line(
    record: &RegisteredServer,
    liveness: ServerLiveness,
    observed_ports: &[u16],
    live_descendants: usize,
) -> String {
    let state = match (record.state, liveness) {
        // The record's own claim is only trusted once reality agrees.
        (ServerState::Running, ServerLiveness::Live) => "running".to_string(),
        (ServerState::Running, ServerLiveness::Replaced) => "dead (pid reused)".to_string(),
        (ServerState::Running, ServerLiveness::Unverifiable) => "unverified".to_string(),
        (ServerState::Running, ServerLiveness::Gone) => "dead".to_string(),
        (state, _) => state.label().to_string(),
    };

    let ports = if !observed_ports.is_empty() {
        format!(
            " listening on {}",
            observed_ports
                .iter()
                .take(8)
                .map(u16::to_string)
                .collect::<Vec<_>>()
                .join(",")
                + if observed_ports.len() > 8 { ",..." } else { "" }
        )
    } else if let Some(port) = record.expected_port {
        format!(" expected port {port} (not bound)")
    } else {
        String::new()
    };

    let owner = match (record.owner_task.as_deref(), record.owner_worker.as_deref()) {
        (Some(task), Some(worker)) => format!(
            " — started by {} for {}",
            compact_server_text(worker, 64),
            compact_server_text(task, 64)
        ),
        (Some(task), None) => format!(" — for {}", compact_server_text(task, 64)),
        (None, Some(worker)) => format!(" — started by {}", compact_server_text(worker, 64)),
        (None, None) => String::new(),
    };

    let survival = if record.shared {
        " [shared: survives worker teardown]"
    } else {
        " [private: dies with its worker]"
    };
    // cas-5a88: the caller observes the process tree, so this stays pure.
    let descendant_count =
        if record.state == ServerState::Running && liveness == ServerLiveness::Live {
            live_descendants
        } else {
            0
        };
    let process_group = record
        .pgid
        .map(|pgid| pgid.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let line = format!(
        "  {} ({}) pid {} pgid {} live descendants {}{} — {}{}{}; cmd: {}; cwd: {}",
        compact_server_text(&record.name, 64),
        compact_server_text(&record.id, 64),
        record.pid,
        process_group,
        descendant_count,
        ports,
        state,
        owner,
        survival,
        compact_server_text(&record.command, 64),
        compact_server_text(&record.cwd.to_string_lossy(), 64),
    );
    compact_server_text(&line, SERVER_LINE_BYTES)
}

/// A port the caller may not take, and where it can go instead (cas-1163).
#[derive(Debug, PartialEq, Eq)]
pub(super) struct PortConflict {
    pub held_by: String,
    pub suggestion: Option<u16>,
}

/// Whether `caller` may expect a server on `port`. The port is refused when it
/// sits in another worker's range (`cas_mux::port_slots`) or when a live server
/// of another owner already expects it; `claimed` holds `(expected port, owner)`
/// for every live running registry server. The suggestion is the first port of
/// the caller's own range that no live server expects.
pub(super) fn port_conflict(
    cas_root: &std::path::Path,
    caller: Option<&str>,
    port: u16,
    claimed: &[(u16, String)],
) -> Option<PortConflict> {
    let held_by = cas_mux::port_slots::owner_of(cas_root, port)
        .map(|slot| slot.worker)
        .filter(|worker| Some(worker.as_str()) != caller)
        .or_else(|| {
            claimed
                .iter()
                .find(|(expected, owner)| *expected == port && Some(owner.as_str()) != caller)
                .map(|(_, owner)| owner.clone())
        })?;
    let suggestion = caller
        .and_then(|worker| cas_mux::port_slots::slot_of(cas_root, worker))
        .and_then(|slot| {
            (slot.base()..=slot.last()).find(|free| !claimed.iter().any(|(expected, _)| expected == free))
        });
    Some(PortConflict { held_by, suggestion })
}

/// New entries bind registered identity; legacy entries use name + session.
fn owns_server(record: &RegisteredServer, caller: &crate::types::Agent) -> bool {
    if let Some(owner) = &record.owner_agent_id {
        return owner == &caller.id && record.factory_session == caller.factory_session;
    }
    record.owner_worker.as_deref() == Some(caller.name.as_str())
        && caller.factory_session.is_some()
        && record.factory_session == caller.factory_session
}

impl CasService {
    pub(super) fn server_caller(&self) -> Option<crate::types::Agent> {
        let id = self.inner.get_registered_agent_id_read_only().ok()?;
        self.inner.open_agent_store().ok()?.get(&id).ok()
    }

    /// A recycle changes the registered UUID but preserves the task binding.
    /// Require task start's live lease as well as the original name/session;
    /// reusing a worker name alone never inherits another task's servers.
    fn owns_resumed_server(&self, record: &RegisteredServer, caller: &crate::types::Agent) -> bool {
        let Some(task_id) = record.owner_task.as_deref() else {
            return false;
        };
        if record.owner_agent_id.is_none()
            || record.owner_worker.as_deref() != Some(caller.name.as_str())
            || caller.factory_session.as_deref().is_none_or(str::is_empty)
            || record.factory_session != caller.factory_session
        {
            return false;
        }
        // This store selection resolves task assignees by canonical id/name
        // and excludes retired agents, reassigned tasks and terminal work.
        self.inner
            .open_agent_store()
            .ok()
            .and_then(|store| store.list_renewable_task_leases(&caller.id).ok())
            .is_some_and(|leases| {
                leases
                    .iter()
                    .any(|lease| lease.task_id == task_id && lease.is_valid())
            })
    }

    /// Launch a long-running server under Cassy supervision.
    pub(super) async fn factory_server_start(
        &self,
        req: FactoryRequest,
    ) -> Result<CallToolResult, McpError> {
        let command = req
            .command
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .ok_or_else(|| {
                Self::error(
                    ErrorCode::INVALID_PARAMS,
                    "server_start requires `command` (for example command=\"npm run dev\")",
                )
            })?;

        let cwd = match req.cwd.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
            Some(dir) => std::path::PathBuf::from(dir),
            None => std::env::current_dir().map_err(|e| {
                Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    format!("server_start could not resolve the current directory: {e}"),
                )
            })?,
        };

        let port = match req.port {
            Some(port) if !(1..=65535).contains(&port) => {
                return Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!("server_start port {port} is outside 1-65535"),
                ));
            }
            Some(port) => Some(port as u16),
            None => None,
        };

        if req
            .name
            .as_deref()
            .is_some_and(|name| name.trim().is_empty())
        {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                "server_start name must not be blank",
            ));
        }
        let name = req
            .name
            .as_deref()
            .or_else(|| req.id.as_deref().map(str::trim).filter(|n| !n.is_empty()))
            .map(str::to_string)
            .unwrap_or_else(|| default_server_name(command));

        if let Some(existing) = Application::find(&self.inner.cas_root, &name)
            .ok()
            .flatten()
            .filter(|record| {
                record.state == ServerState::Running
                    && matches!(Application::liveness(record), ServerLiveness::Live)
            })
        {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                format!(
                    "a server named '{}' is already running (id {}, pid {}). Stop it first \
                     (`server_stop id={}`) or start this one under a different `id`.",
                    existing.name, existing.id, existing.pid, existing.id
                ),
            ));
        }

        let caller = self.server_caller();
        if caller.is_none() && crate::harness_policy::is_worker_from_env() {
            return Err(Self::error(
                ErrorCode::INVALID_REQUEST,
                "server_start requires a registered worker identity to record server ownership",
            ));
        }
        let shared = req.shared.unwrap_or(false);
        let spec = ServerSpec {
            name,
            command: command.to_string(),
            cwd,
            expected_port: port,
            owner_task: req.task_id.clone(),
            owner_worker: caller
                .as_ref()
                .map(|a| a.name.clone())
                .or_else(|| std::env::var("CAS_AGENT_NAME").ok()),
            factory_session: caller
                .as_ref()
                .map(|a| a.factory_session.clone())
                .unwrap_or_else(|| std::env::var("CAS_FACTORY_SESSION").ok()),
            owner_agent_id: caller.as_ref().map(|a| a.id.clone()),
            shared,
        };

        if let Some(port) = port {
            let claimed: Vec<(u16, String)> = Application::list(&self.inner.cas_root)
                .unwrap_or_default()
                .into_iter()
                .filter(|record| {
                    record.state == ServerState::Running
                        && matches!(Application::liveness(record), ServerLiveness::Live)
                })
                .filter_map(|record| {
                    Some((record.expected_port?, record.owner_worker.unwrap_or(record.name)))
                })
                .collect();
            if let Some(conflict) =
                port_conflict(&self.inner.cas_root, spec.owner_worker.as_deref(), port, &claimed)
            {
                let advice = match conflict.suggestion {
                    Some(free) => format!("Use port {free} from your range instead."),
                    None => "Pick another port.".to_string(),
                };
                let mut error = Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!("server_start port {port} is taken by {}. {advice}", conflict.held_by),
                );
                error.data = Some(serde_json::json!({
                    "code": "port_owned_by_another_worker",
                    "held_by": conflict.held_by,
                    "suggested_port": conflict.suggestion,
                }));
                return Err(error);
            }
        }

        let record = Application::start(&self.inner.cas_root, &spec).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("server_start failed: {e}"),
            )
        })?;

        let survival = if shared {
            "shared: it is outside worker containment and survives worker teardown — \
             stop it with `server_stop` when the work is done"
        } else {
            "private: it stays in this worker's containment scope and dies at teardown. \
             Pass shared=true for a service that must outlive the task"
        };

        Ok(Self::success(format!(
            "Started server '{}' (id {})\n  pid: {}\n  pgid: {}\n  cwd: {}\n  cmd: {}\n  {}\n  logs: {}\n\n\
             Query it with `factory action=server_list`; stop it with \
             `factory action=server_stop id={}`.",
            record.name,
            record.id,
            record.pid,
            record
                .pgid
                .map(|pgid| pgid.to_string())
                .unwrap_or_else(|| "unknown".to_string()),
            record.cwd.display(),
            record.command,
            survival,
            record
                .log_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "(none)".to_string()),
            record.id,
        )))
    }

    /// Stop a registered server.
    pub(super) async fn factory_server_stop(
        &self,
        req: FactoryRequest,
    ) -> Result<CallToolResult, McpError> {
        let handle = req
            .id
            .as_deref()
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .ok_or_else(|| {
                Self::error(
                    ErrorCode::INVALID_PARAMS,
                    "server_stop requires `id` (the server id or name from server_list)",
                )
            })?;

        let record = Application::find(&self.inner.cas_root, handle)
            .map_err(|e| {
                Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    format!("Failed to read the server registry: {e}"),
                )
            })?
            .ok_or_else(|| {
                Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!(
                        "no registered server matches '{handle}' — \
                         run `factory action=server_list` to see the registry"
                    ),
                )
            })?;

        let caller = self.server_caller();
        let worker = caller
            .as_ref()
            .map(|a| a.role == crate::types::AgentRole::Worker)
            .unwrap_or_else(crate::harness_policy::is_worker_from_env);
        if worker
            && !caller
                .as_ref()
                .is_some_and(|a| owns_server(&record, a) || self.owns_resumed_server(&record, a))
        {
            return Err(Self::error(
                ErrorCode::INVALID_REQUEST,
                "server_stop: workers may stop only servers they started; ask the supervisor to stop another owner's server",
            ));
        }

        let outcome = Application::stop(&self.inner.cas_root, &record).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("server_stop failed: {e}"),
            )
        })?;

        let message = match outcome {
            StopOutcome::Stopped { pid, ref ports } => {
                let freed = if ports.is_empty() {
                    String::new()
                } else {
                    format!(
                        "\n  freed port(s): {}",
                        ports
                            .iter()
                            .map(u16::to_string)
                            .collect::<Vec<_>>()
                            .join(",")
                    )
                };
                format!(
                    "Stopped server '{}' (id {})\n  pid: {pid}{freed}",
                    record.name, record.id
                )
            }
            StopOutcome::AlreadyGone => format!(
                "Server '{}' (id {}) had already exited; the registry entry is now marked stopped.",
                record.name, record.id
            ),
            StopOutcome::RefusedUnverified(liveness) => format!(
                "Refused to signal server '{}' (id {}): pid {} {}.\n\n\
                 {} The entry is marked dead — Cassy never signals a pid it \
                 cannot prove is still the process it started, because the pid may now belong \
                 to something else entirely.",
                record.name,
                record.id,
                record.pid,
                match liveness {
                    ServerLiveness::Replaced => "now belongs to a different process",
                    _ => "could not be verified",
                },
                if record.docker.is_some() {
                    "The Docker container was stopped; the client pid was not signalled."
                } else {
                    "Nothing was killed."
                }
            ),
        };

        Ok(Self::success(message))
    }

    /// "What is listening, and who started it?"
    pub async fn factory_server_list(
        &self,
        req: FactoryRequest,
    ) -> Result<CallToolResult, McpError> {
        let status = req
            .status
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("running");
        if !matches!(
            status,
            "running" | "stopped" | "dead" | "unverified" | "all"
        ) {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                "server_list status must be 'running', 'stopped', 'dead', 'unverified', or 'all'",
            ));
        }
        if req.limit == Some(0) {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                "server_list limit must be greater than zero",
            ));
        }
        let limit = req
            .limit
            .unwrap_or(DEFAULT_SERVER_LIST_LIMIT)
            .min(MAX_SERVER_LIST_LIMIT);
        // Reconcile before reporting: a listing that shows a long-dead pid as
        // running is worse than no listing at all.
        let records = Application::refresh(&self.inner.cas_root).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to read the server registry: {e}"),
            )
        })?;

        // Keep the registry bounded: terminal entries age out, live ones never
        // do. Best-effort — a failed prune must not deny the listing.
        let _ = Application::prune_history(&self.inner.cas_root, &records);

        let task_filter = req
            .task_id
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty());
        let owner_filter = req
            .owner
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let mut lines = Vec::new();
        let mut matching = 0;
        for record in &records {
            if task_filter.is_some_and(|task| record.owner_task.as_deref() != Some(task))
                || owner_filter.is_some_and(|owner| {
                    record.owner_worker.as_deref() != Some(owner)
                        && record.owner_agent_id.as_deref() != Some(owner)
                })
            {
                continue;
            }
            let liveness = if record.state == ServerState::Running {
                Application::liveness(record)
            } else {
                ServerLiveness::Gone
            };
            let effective_status = if record.state != ServerState::Running {
                record.state.label()
            } else {
                match liveness {
                    ServerLiveness::Live => "running",
                    ServerLiveness::Unverifiable => "unverified",
                    ServerLiveness::Gone | ServerLiveness::Replaced => "dead",
                }
            };
            if status != "all" && status != effective_status {
                continue;
            }
            matching += 1;
            if lines.len() < limit {
                let observed =
                    record.state == ServerState::Running && liveness == ServerLiveness::Live;
                let (ports, descendants) = if observed {
                    (
                        Application::listening_ports(record),
                        Application::live_descendant_count(record),
                    )
                } else {
                    (Vec::new(), 0)
                };
                lines.push(render_server_line(record, liveness, &ports, descendants));
            }
        }

        if lines.is_empty() {
            return Ok(Self::success(format!(
                "{}No registered servers{} matching filters. Use status=all to include history.\n\n\
                 Long-running servers belong in the registry: \
                 `factory action=server_start command=\"npm run dev\" port=5173` \
                 (add shared=true when it must outlive the task). A raw `npm run dev &` is \
                 killed at worker teardown and is invisible here.",
                if status == "running" {
                    "No servers currently running.\n"
                } else {
                    ""
                },
                task_filter
                    .map(|t| format!(" for {}", compact_server_text(t, 64)))
                    .unwrap_or_default()
            )));
        }
        let heading = if status == "running" {
            "Running servers"
        } else {
            "Registered servers"
        };
        let mut out = format!("{heading} ({}):\n{}\n", lines.len(), lines.join("\n"));
        if matching > lines.len() {
            out.push_str(&format!("Showing {} of {matching} matches; refine status/task_id/owner or increase limit (max {MAX_SERVER_LIST_LIMIT}).\n", lines.len()));
        }
        Ok(Self::success(out))
    }
}

/// Name a server after its command when the caller did not name it, so
/// `server_list` reads as something other than a wall of ids.
pub(super) fn default_server_name(command: &str) -> String {
    let words = shell_words::split(command)
        .unwrap_or_else(|_| command.split_whitespace().map(str::to_string).collect());
    let assignment = |word: &str| {
        let Some((key, _)) = word.split_once('=') else {
            return false;
        };
        !key.is_empty()
            && key
                .bytes()
                .enumerate()
                .all(|(i, b)| b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit()))
    };
    let mut index = 0;
    while words.get(index).is_some_and(|w| assignment(w)) {
        index += 1;
    }
    if words.get(index).is_some_and(|w| {
        std::path::Path::new(w)
            .file_name()
            .is_some_and(|n| n == "env")
    }) {
        index += 1;
        while let Some(word) = words.get(index) {
            match word.as_str() {
                "--" => {
                    index += 1;
                    break;
                }
                "-u" | "--unset" | "-C" | "--chdir" => index += 2,
                _ if word.starts_with('-') || assignment(word) => index += 1,
                _ => break,
            }
        }
    }
    while words.get(index).is_some_and(|w| assignment(w)) {
        index += 1;
    }
    let stem = words
        .iter()
        .skip(index)
        .take(2)
        .cloned()
        .collect::<Vec<_>>()
        .join("-");
    let cleaned: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('-').to_string();
    if cleaned.is_empty() {
        "server".to_string()
    } else {
        cleaned
    }
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(not(test), allow(dead_code, unused_imports))]
#[path = "server_ops_tests.rs"]
pub mod tests;
