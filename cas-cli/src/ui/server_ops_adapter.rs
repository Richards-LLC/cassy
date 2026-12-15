//! Bind MCP operations to the factory's live sessions and server registry.

use std::{io, path::Path};

use super::factory::{SessionManager, server_registry};
use crate::mcp::tools::service::server_ops::ServerRegistryHooks;
use crate::mcp::tools::{Application, SupervisorBuildHooks};

impl ServerRegistryHooks for Application {
    type Record = server_registry::RegisteredServer;
    type Spec = server_registry::ServerSpec;
    type State = server_registry::ServerState;
    type Liveness = server_registry::ServerLiveness;
    type StopOutcome = server_registry::StopOutcome;

    fn find(root: &Path, handle: &str) -> io::Result<Option<Self::Record>> {
        server_registry::find(root, handle)
    }

    fn list(root: &Path) -> io::Result<Vec<Self::Record>> {
        server_registry::list(root)
    }

    fn refresh(root: &Path) -> io::Result<Vec<Self::Record>> {
        server_registry::refresh(root)
    }

    fn prune_history(root: &Path, records: &[Self::Record]) -> io::Result<usize> {
        server_registry::prune_history(root, records)
    }

    fn start(root: &Path, spec: &Self::Spec) -> io::Result<Self::Record> {
        server_registry::start(root, spec)
    }

    fn stop(root: &Path, record: &Self::Record) -> io::Result<Self::StopOutcome> {
        server_registry::stop(root, record)
    }

    fn liveness(record: &Self::Record) -> Self::Liveness {
        server_registry::liveness(record)
    }

    fn listening_ports(record: &Self::Record) -> Vec<u16> {
        server_registry::listening_ports(record)
    }

    fn live_descendant_count(record: &Self::Record) -> usize {
        server_registry::live_descendant_count(record)
    }

    #[cfg(test)]
    fn write_record(root: &Path, record: &Self::Record) -> io::Result<()> {
        server_registry::write_record(root, record)
    }
}

impl SupervisorBuildHooks for Application {
    fn supervisor_build(root: &Path, session: &str, name: &str) -> Option<String> {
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
impl crate::mcp::tools::FactoryTestHooks for Application {
    const WORKER_PRE_PUSH_HOOK: &'static str =
        super::factory::daemon::runtime::teams::TeamsManager::WORKER_PRE_PUSH_HOOK;

    fn assert_blocker_wake(prompt: &cas_store::QueuedPrompt, name: &str) {
        use super::factory::daemon::{FactoryDaemon, runtime::queue_and_events::SupervisorWakeClass};

        let sender = FactoryDaemon::wake_sender_from_origin(prompt.origin.as_ref(), None);
        assert_eq!(
            FactoryDaemon::supervisor_wake_class(&sender, name, &prompt.source, &prompt.prompt),
            Some(SupervisorWakeClass::Blocker),
        );
    }

    fn assign_worker(root: &Path, task_id: &str, worker: &str) {
        super::factory::assign_task_to_new_worker_with_review(root, task_id, worker).unwrap();
    }

    fn settle_shutdown(
        root: &Path,
        agents: &dyn cas_store::AgentStore,
        agent: &cas_types::Agent,
    ) -> usize {
        use super::factory::{WorkerRetirement, settle_retired_worker_bindings};

        settle_retired_worker_bindings(root, agents, agent, &[], WorkerRetirement::Shutdown)
    }
}
