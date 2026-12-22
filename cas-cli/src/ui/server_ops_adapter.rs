//! Bind the MCP server operations that start and stop a server.
//!
//! The host installs itself when this library loads, before `main` and
//! before any test thread, so no MCP caller sees the operations without it.

use std::{io, path::Path};

use super::factory::server_registry;
use crate::mcp::tools::service::server_ops::{
    self, RegisteredServer, ServerRegistryHooks, ServerSpec, StopOutcome,
};

struct Host;

static HOST: Host = Host;

/// Install this application as the MCP server registry host. Loading the library already did.
pub(crate) fn install_server_ops_host() {
    server_ops::install(&HOST);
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

impl ServerRegistryHooks for Host {
    fn start(&self, root: &Path, spec: &ServerSpec) -> io::Result<RegisteredServer> {
        server_registry::start(root, &spec_into(spec))
    }

    fn stop(&self, root: &Path, record: &RegisteredServer) -> io::Result<StopOutcome> {
        Ok(match server_registry::stop(root, record)? {
            server_registry::StopOutcome::Stopped { pid, ports } => {
                StopOutcome::Stopped { pid, ports }
            }
            server_registry::StopOutcome::AlreadyGone => StopOutcome::AlreadyGone,
            server_registry::StopOutcome::RefusedUnverified(liveness) => {
                StopOutcome::RefusedUnverified(liveness)
            }
        })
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
