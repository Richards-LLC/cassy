//! Bind the worker task queue to the MCP core.
use std::path::Path;
use std::sync::Arc;

use cas_store::{AgentStore, TaskStore};
use cas_types::{Agent, Task};
use rmcp::ErrorData as McpError;

use crate::CasCore;
use crate::tools::TaskStartRequest;
use crate::worker_task_queue::{QueueStartPrincipal, QueuedStart, WorkerQueue, WorkflowContext};

impl WorkflowContext for CasCore {
    fn root(&self) -> &Path {
        &self.cas_root
    }

    fn agents(&self) -> Result<Arc<dyn AgentStore>, McpError> {
        self.open_agent_store()
    }

    fn tasks(&self) -> Result<Arc<dyn TaskStore>, McpError> {
        self.open_task_store()
    }

    fn supervisor(&self) -> Option<Agent> {
        self.resolve_live_supervisor_authority().ok()
    }

    fn config(&self) -> crate::config::Config {
        self.load_config()
    }

    fn validate_assignee(
        &self,
        tasks: &dyn TaskStore,
        task: &Task,
        worker: &str,
    ) -> Result<String, String> {
        self.validate_task_assignee(
            tasks,
            task,
            worker,
            cas_types::TaskStatus::Open,
            false,
            None,
            &mut None,
            &mut Vec::new(),
        )
    }

    fn spawn_ordered<'a>(&'a self, session: &'a str, id: &'a str) -> QueuedStart<'a> {
        Box::pin(async move {
            // The original queue owns order. Ordinary preassignment and the
            // worker's start lease own execution, including across transfer.
            let request = serde_json::from_value(serde_json::json!({
                "action": "spawn_workers", "task_id": id, "isolate": true, "lane": "standard",
            })).map_err(|e| McpError::invalid_params(e.to_string(), None))?;
            let ctx = crate::fleet::FleetContext {
                factory_session: Some(session.into()),
                ..Default::default()
            };
            let service = crate::CasService::new(
                CasCore::with_daemon(self.cas_root.clone(), None, None),
                #[cfg(feature = "mcp-proxy")]
                None,
            );
            let output = service.factory_spawn_workers_in(&ctx, request).await?;
            Ok(!output.is_error.unwrap_or(false))
        })
    }

    fn start_queued<'a>(
        &'a self,
        id: &'a str,
        principal: QueueStartPrincipal<'a>,
    ) -> QueuedStart<'a> {
        Box::pin(async move {
            let request = TaskStartRequest {
                id: id.into(),
                brief: Some(true),
                force: None,
            };
            let output = self.task_start_for_queue(request, principal).await?;
            Ok(!output.is_error.unwrap_or(false))
        })
    }
}

impl CasCore {
    pub fn inspect_worker_task_queue(&self, name: &str) -> Result<String, McpError> {
        WorkerQueue(self).inspect_worker_task_queue(name)
    }

    pub async fn advance_queue_after_delivery(&self, id: &str) -> Result<Option<String>, McpError> {
        WorkerQueue(self).advance_queue_after_delivery(id).await
    }

    pub async fn lock_task_queues(&self, id: &str) -> Result<crate::worker_task_queue::TaskQueues, McpError> {
        crate::worker_task_queue::TaskQueues::lock(&self.cas_root, id).await
    }

    pub(crate) fn record_queue_start(&self, id: &str) -> Result<(), McpError> {
        cas_store::worker_task_queue_store::SqliteWorkerTaskQueueStore::open(&self.cas_root)
            .and_then(|queues| queues.mark_started(id))
            .map_err(|e| McpError::internal_error(
                format!("Task {id} started but recording its queue position failed: {e}"), None,
            ))
    }

    pub fn settle_task_queues(
        &self,
        queues: crate::worker_task_queue::TaskQueues,
        task: &Task,
    ) -> Result<(), McpError> {
        WorkerQueue(self).settle_task_queues(queues, task)
    }
}
