//! Bind MCP operations to the factory's live sessions and server registry.
//!
//! The host installs itself when this library loads, before `main` and
//! before any test thread, so no MCP caller sees the operations without it.

use std::{io, path::Path};

use super::factory::{SessionManager, server_registry};
use crate::mcp::tools::service::server_ops::{
    self, RegisteredServer, ServerLiveness, ServerRegistryHooks, ServerSpec, ServerState,
    StopOutcome,
};
use crate::mcp::tools::{HostValue, SupervisorBuildHooks};

struct Host;

static HOST: Host = Host;

/// Install this application as the MCP server registry and supervisor build
/// host. Loading the library already did.
pub(crate) fn install_server_ops_host() {
    server_ops::install(&HOST);
    crate::mcp::tools::install_supervisor_build_hooks(&HOST);
    #[cfg(test)]
    crate::mcp::tools::install_factory_test_hooks(&HOST);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod load_time_install {
    // The loader calls this before `main` and before the test harness starts
    // any test thread.
    #[used]
    #[cfg_attr(target_os = "linux", unsafe(link_section = ".init_array"))]
    #[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__mod_init_func"))]
    static INIT: extern "C" fn() = install;

    extern "C" fn install() {
        super::install_server_ops_host();
    }
}

/// Read back a host value this adapter stored. The target type is the
/// registry field it fills, so private registry types need no name here.
fn host_value<T: Clone + 'static>(value: &Option<HostValue>) -> Option<T> {
    value.as_ref().and_then(|value| value.get::<T>()).cloned()
}

fn state_from(state: server_registry::ServerState) -> ServerState {
    match state {
        server_registry::ServerState::Running => ServerState::Running,
        server_registry::ServerState::Stopped => ServerState::Stopped,
        server_registry::ServerState::Dead => ServerState::Dead,
    }
}

fn state_into(state: ServerState) -> server_registry::ServerState {
    match state {
        ServerState::Running => server_registry::ServerState::Running,
        ServerState::Stopped => server_registry::ServerState::Stopped,
        ServerState::Dead => server_registry::ServerState::Dead,
    }
}

fn liveness_from(liveness: server_registry::ServerLiveness) -> ServerLiveness {
    match liveness {
        server_registry::ServerLiveness::Live => ServerLiveness::Live,
        server_registry::ServerLiveness::Gone => ServerLiveness::Gone,
        server_registry::ServerLiveness::Replaced => ServerLiveness::Replaced,
        server_registry::ServerLiveness::Unverifiable => ServerLiveness::Unverifiable,
    }
}

fn record_from(record: server_registry::RegisteredServer) -> RegisteredServer {
    let server_registry::RegisteredServer {
        id,
        name,
        command,
        cwd,
        pid,
        pgid,
        process_group_scope,
        pid_starttime,
        expected_port,
        owner_task,
        owner_worker,
        owner_agent_id,
        factory_session,
        shared,
        cgroup,
        log_path,
        docker,
        started_at,
        state,
        ended_at,
        ended_detail,
    } = record;
    RegisteredServer {
        id,
        name,
        command,
        cwd,
        pid,
        pgid,
        process_group_scope,
        pid_starttime,
        expected_port,
        owner_task,
        owner_worker,
        owner_agent_id,
        factory_session,
        shared,
        cgroup,
        log_path,
        docker: docker.map(HostValue::new),
        started_at,
        state: state_from(state),
        ended_at,
        ended_detail,
    }
}

fn record_into(record: &RegisteredServer) -> server_registry::RegisteredServer {
    let RegisteredServer {
        id,
        name,
        command,
        cwd,
        pid,
        pgid,
        process_group_scope,
        pid_starttime,
        expected_port,
        owner_task,
        owner_worker,
        owner_agent_id,
        factory_session,
        shared,
        cgroup,
        log_path,
        docker,
        started_at,
        state,
        ended_at,
        ended_detail,
    } = record;
    server_registry::RegisteredServer {
        id: id.clone(),
        name: name.clone(),
        command: command.clone(),
        cwd: cwd.clone(),
        pid: *pid,
        pgid: *pgid,
        process_group_scope: *process_group_scope,
        pid_starttime: *pid_starttime,
        expected_port: *expected_port,
        owner_task: owner_task.clone(),
        owner_worker: owner_worker.clone(),
        owner_agent_id: owner_agent_id.clone(),
        factory_session: factory_session.clone(),
        shared: *shared,
        cgroup: cgroup.clone(),
        log_path: log_path.clone(),
        docker: host_value(docker),
        started_at: *started_at,
        state: state_into(*state),
        ended_at: *ended_at,
        ended_detail: ended_detail.clone(),
    }
}

fn spec_into(spec: &ServerSpec) -> server_registry::ServerSpec {
    let ServerSpec {
        name,
        command,
        cwd,
        expected_port,
        owner_task,
        owner_worker,
        factory_session,
        owner_agent_id,
        shared,
    } = spec;
    server_registry::ServerSpec {
        name: name.clone(),
        command: command.clone(),
        cwd: cwd.clone(),
        expected_port: *expected_port,
        owner_task: owner_task.clone(),
        owner_worker: owner_worker.clone(),
        factory_session: factory_session.clone(),
        owner_agent_id: owner_agent_id.clone(),
        shared: *shared,
    }
}

fn records_from(records: Vec<server_registry::RegisteredServer>) -> Vec<RegisteredServer> {
    records.into_iter().map(record_from).collect()
}

impl ServerRegistryHooks for Host {
    fn find(&self, root: &Path, handle: &str) -> io::Result<Option<RegisteredServer>> {
        server_registry::find(root, handle).map(|record| record.map(record_from))
    }

    fn list(&self, root: &Path) -> io::Result<Vec<RegisteredServer>> {
        server_registry::list(root).map(records_from)
    }

    fn refresh(&self, root: &Path) -> io::Result<Vec<RegisteredServer>> {
        server_registry::refresh(root).map(records_from)
    }

    fn prune_history(&self, root: &Path, records: &[RegisteredServer]) -> io::Result<usize> {
        let records: Vec<_> = records.iter().map(record_into).collect();
        server_registry::prune_history(root, &records)
    }

    fn start(&self, root: &Path, spec: &ServerSpec) -> io::Result<RegisteredServer> {
        server_registry::start(root, &spec_into(spec)).map(record_from)
    }

    fn stop(&self, root: &Path, record: &RegisteredServer) -> io::Result<StopOutcome> {
        Ok(match server_registry::stop(root, &record_into(record))? {
            server_registry::StopOutcome::Stopped { pid, ports } => {
                StopOutcome::Stopped { pid, ports }
            }
            server_registry::StopOutcome::AlreadyGone => StopOutcome::AlreadyGone,
            server_registry::StopOutcome::RefusedUnverified(liveness) => {
                StopOutcome::RefusedUnverified(liveness_from(liveness))
            }
        })
    }

    fn liveness(&self, record: &RegisteredServer) -> ServerLiveness {
        liveness_from(server_registry::liveness(&record_into(record)))
    }

    fn listening_ports(&self, record: &RegisteredServer) -> Vec<u16> {
        server_registry::listening_ports(&record_into(record))
    }

    fn live_descendant_count(&self, record: &RegisteredServer) -> usize {
        server_registry::live_descendant_count(&record_into(record))
    }

    #[cfg(test)]
    fn write_record(&self, root: &Path, record: &RegisteredServer) -> io::Result<()> {
        server_registry::write_record(root, &record_into(record))
    }
}

impl SupervisorBuildHooks for Host {
    fn supervisor_build(&self, root: &Path, session: &str, name: &str) -> Option<String> {
        use crate::factory_binary_skew::{snapshot_with_installed, supervisor_runtime};

        let metadata = SessionManager::new()
            .live_metadata(session)
            .filter(|metadata| metadata.supervisor.name == name)?;
        let snapshot = snapshot_with_installed(root, "unknown", chrono::Utc::now()).ok();
        let matches = snapshot
            .as_ref()
            .map_or_else(Vec::new, |snapshot| snapshot.supervisor_servers(session, name));
        let server = match matches.as_slice() {
            [server] => Some(*server),
            _ => None,
        };
        Some(supervisor_runtime(root, &metadata, server).render())
    }
}

#[cfg(test)]
impl crate::mcp::tools::FactoryTestHooks for Host {
    fn worker_pre_push_hook(&self) -> &'static str {
        super::factory::daemon::runtime::teams::TeamsManager::WORKER_PRE_PUSH_HOOK
    }

    fn assert_blocker_wake(&self, prompt: &cas_store::QueuedPrompt, name: &str) {
        use super::factory::daemon::{FactoryDaemon, runtime::queue_and_events::SupervisorWakeClass};

        let sender = FactoryDaemon::wake_sender_from_origin(prompt.origin.as_ref(), None);
        assert_eq!(
            FactoryDaemon::supervisor_wake_class(&sender, name, &prompt.source, &prompt.prompt),
            Some(SupervisorWakeClass::Blocker),
        );
    }

    fn assign_worker(&self, root: &Path, task_id: &str, worker: &str) {
        super::factory::assign_task_to_new_worker_with_review(root, task_id, worker).unwrap();
    }

    fn settle_shutdown(
        &self,
        root: &Path,
        agents: &dyn cas_store::AgentStore,
        agent: &cas_types::Agent,
    ) -> usize {
        use super::factory::{WorkerRetirement, settle_retired_worker_bindings};

        settle_retired_worker_bindings(root, agents, agent, &[], WorkerRetirement::Shutdown)
    }
}
