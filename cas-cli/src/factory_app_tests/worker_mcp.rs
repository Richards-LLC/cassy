//! The MCP service the epic-worker tests call, one per agent.

use std::path::Path;

use cas_mcp::{CoordinationRequest, FactoryRequest, TaskRequest};
use cas_types::Agent;
use rmcp::handler::server::wrapper::Parameters;

use crate::mcp::tools::{IdRequest, TaskStartRequest, service};
use crate::mcp::{CasCore, CasService};
use crate::store::AgentStore;

type Reply = Result<rmcp::model::CallToolResult, rmcp::ErrorData>;

/// Keep a real service per agent across the worker takeover and recovery steps.
pub(super) struct WorkerMcp(CasService);

fn core(root: &Path, agent: &str) -> CasCore {
    let core = CasCore::with_daemon(root.to_owned(), None, None);
    core.set_agent_id_for_testing(agent.to_owned());
    core
}

impl WorkerMcp {
    pub(super) fn new(root: &Path, agent: &str) -> Self {
        Self(CasService::new(
            core(root, agent),
            #[cfg(feature = "mcp-proxy")]
            None,
        ))
    }

    pub(super) fn recover_worker_vanished(
        root: &Path,
        agents: &dyn AgentStore,
        agent: &Agent,
        tasks: &[String],
        reason: &str,
    ) {
        service::orphan_recovery::recover_worker_vanished(root, agents, agent, tasks, reason);
    }

    pub(super) fn project_syncer(
        cas_dir: &Path,
        config: crate::cloud::CloudConfig,
        project_id: &str,
    ) -> cas_cloud::CloudSyncer {
        let queue = std::sync::Arc::new(crate::cloud::SyncQueue::open(cas_dir).unwrap());
        queue.init().unwrap();
        crate::cloud::CloudSyncer::new_for_project(
            queue,
            config,
            crate::cloud::CloudSyncerConfig::default(),
            project_id.into(),
            cas_dir,
        )
        .0
    }

    pub(super) async fn start(root: &Path, agent: &str, task: &str, brief: Option<bool>) -> Reply {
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

    pub(super) async fn task(&self, request: Parameters<TaskRequest>) -> Reply {
        self.0.task(request).await
    }

    pub(super) async fn coordination(&self, request: Parameters<CoordinationRequest>) -> Reply {
        self.0.coordination(request).await
    }

    pub(super) async fn factory(&self, request: Parameters<CoordinationRequest>) -> Reply {
        self.0.factory(request).await
    }

    pub(super) async fn factory_request(&self, request: Parameters<FactoryRequest>) -> Reply {
        self.0.factory_request(request).await
    }
}
