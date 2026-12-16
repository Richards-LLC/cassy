//! Bind the worker task queue and auto-clear occupancy to the MCP core.
use std::fs::File;
use std::path::Path;
use std::sync::Arc;

use cas_store::{AgentStore, TaskStore};
use cas_types::{Agent, Task};
use rmcp::ErrorData as McpError;

use crate::CasCore;
use cas_workflow::supervisor_auto_clear::ContextOccupancy;
use crate::tools::TaskStartRequest;
use crate::tools::service::factory_ops::ContextUsage;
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

    fn caller_id(&self) -> Result<String, McpError> {
        self.get_registered_agent_id_read_only()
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

// Preserve the existing entry points and the exact core bound to each caller.
impl CasCore {
    pub fn inspect_worker_task_queue(&self, name: &str) -> Result<String, McpError> {
        WorkerQueue(self).inspect_worker_task_queue(name)
    }

    pub async fn advance_queue_after_delivery(&self, id: &str) -> Result<Option<String>, McpError> {
        WorkerQueue(self).advance_queue_after_delivery(id).await
    }

    pub async fn drop_released_from_queue(
        &self,
        id: &str,
        worker: &str,
    ) -> Result<Option<String>, McpError> {
        WorkerQueue(self).drop_released_from_queue(id, worker).await
    }

    pub async fn lock_assignment_queue(
        &self,
        worker: &str,
    ) -> Result<Option<(Agent, File)>, McpError> {
        WorkerQueue(self).lock_assignment_queue(worker).await
    }

    pub async fn drop_from_locked_queue(
        &self,
        id: &str,
        registration: Agent,
        lock: File,
        reason: &str,
    ) -> Result<Option<String>, McpError> {
        WorkerQueue(self)
            .drop_from_locked_queue(id, registration, lock, reason)
            .await
    }
}

/// A recorded supervisor turn's latest-call occupancy, as auto-clear reads it.
impl From<ContextUsage> for ContextOccupancy {
    fn from(usage: ContextUsage) -> Self {
        ContextOccupancy {
            input_tokens: usage.input_tokens,
            model_context_window: usage.model_context_window,
        }
    }
}
