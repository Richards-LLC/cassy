//! Bind worker and supervisor workflows to the live application.
use std::any::Any;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use cas_store::{AgentStore, TaskStore};
use cas_types::{Agent, Task, WorkTarget};
use chrono::{DateTime, Utc};
use rmcp::ErrorData as McpError;

use crate::mcp::CasCore;
use crate::mcp::tools::TaskStartRequest;
use crate::mcp::tools::core::task::{
    lifecycle::{review_tier, supervisor_push},
    repeat_review, repo_context, task_owned_by_project,
};
use crate::mcp::tools::service::{close_continuation, factory_ops};
use crate::ops::workflow_host::Host;
use crate::supervisor_auto_clear::{AutoClearHooks, ContextOccupancy};
use crate::supervisor_continuity::ContinuityHooks;
use crate::supervisor_notices::NoticeHooks;
use crate::ui::factory::{OperatorReplyPayload, OperatorTurnKind};
use crate::worker_lifecycle::WorkerHooks;
use crate::worker_task_queue::{
    QueueHooks, QueueStartPrincipal, QueuedStart, WorkerQueue, WorkflowContext,
};

impl WorkerHooks for Host {
    fn try_shutdown_guard(&self, root: &Path, worker: &str) -> Result<Option<File>, String> {
        close_continuation::try_shutdown_guard(root, worker)
    }

    fn transcript_path(&self, root: &Path, worker: &Agent) -> Option<PathBuf> {
        factory_ops::worker_transcript_path_for_agent(root, worker)
    }

    fn worker_cli(&self, worker: &Agent) -> cas_mux::SupervisorCli {
        factory_ops::worker_cli_from_agent(worker)
    }

    fn input_tokens(&self, root: &Path, worker: &Agent, path: &Path) -> Option<u64> {
        factory_ops::worker_context_usage(root, worker, path).map(|usage| usage.input_tokens)
    }

    fn relaunch_spec(
        &self,
        worker: &Agent,
    ) -> Result<cas_mux::WorkerSpec, cas_factory::RoutingError> {
        factory_ops::resolve_worker_relaunch_spec(worker)
    }
}

impl QueueHooks for Host {
    fn queue_context(&self, root: &Path) -> Box<dyn WorkflowContext> {
        Box::new(CasCore::with_daemon(root.to_path_buf(), None, None))
    }

    fn supervisor_id(&self, agents: &dyn AgentStore, session: &str) -> Option<String> {
        supervisor_push::resolve_worker_supervisor(agents, Some(session))
            .map(|owner| owner.agent_id)
    }

    fn lease_claim_error(&self, cause: cas_store::StoreError) -> McpError {
        repeat_review::lease_claim_error(cause, |e| McpError::invalid_params(e.to_string(), None))
    }

    fn mismatch_brief(&self, artifact: &str) -> String {
        repeat_review::mismatch_brief(artifact)
    }

    fn is_repair_hold(&self, cause: &McpError) -> bool {
        repeat_review::is_repair_hold(cause)
    }
}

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
    pub(crate) fn inspect_worker_task_queue(&self, name: &str) -> Result<String, McpError> {
        WorkerQueue(self).inspect_worker_task_queue(name)
    }

    pub(crate) async fn advance_queue_after_delivery(
        &self,
        id: &str,
    ) -> Result<Option<String>, McpError> {
        WorkerQueue(self).advance_queue_after_delivery(id).await
    }

    pub(crate) async fn drop_released_from_queue(
        &self,
        id: &str,
        worker: &str,
    ) -> Result<Option<String>, McpError> {
        WorkerQueue(self).drop_released_from_queue(id, worker).await
    }

    pub(crate) async fn lock_assignment_queue(
        &self,
        worker: &str,
    ) -> Result<Option<(Agent, File)>, McpError> {
        WorkerQueue(self).lock_assignment_queue(worker).await
    }

    pub(crate) async fn drop_from_locked_queue(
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

impl cas_delivery::supervisor_branch_recovery::RecoveryHooks for crate::ops::delivery_host::Host {
    fn repo_root(&self, root: &Path, target: &WorkTarget) -> anyhow::Result<PathBuf> {
        repo_context::resolve_repo_context(root, target)
            .map(|context| context.repo_root)
            .map_err(anyhow::Error::msg)
    }

    fn install_worker_pre_commit_hook(&self, path: &Path) -> anyhow::Result<()> {
        crate::ui::factory::daemon::runtime::teams::TeamsManager::install_worker_pre_commit_hook(
            path,
        )
    }

    fn recovery_context<'a>(&self, core: &'a dyn Any) -> Option<&'a dyn WorkflowContext> {
        core.downcast_ref::<CasCore>().map(|core| core as &dyn WorkflowContext)
    }
}

impl NoticeHooks for Host {
    fn gate_hold_queued(&self) -> &'static str {
        crate::mcp::tools::core::workflow::gate_hold::GATE_HOLD_QUEUED
    }

    fn wake_daemon(&self, root: &Path) {
        crate::ui::factory::daemon::runtime::delivery::wake_daemon_after_enqueue(root);
    }

    fn operator_blocker(&self, message: &str, summary: &str) -> serde_json::Result<String> {
        serde_json::to_string(&OperatorReplyPayload {
            schema_version: 2,
            reply_to: None,
            message: message.to_string(),
            summary: summary.to_string(),
            device_id: "*".into(),
            operator_label: None,
            kind: OperatorTurnKind::Blocker,
            options: Vec::new(),
            attachments: Vec::new(),
            reply_to_session: None,
            task_id: None,
        })
    }

    fn inherited_target(&self, epic: &Task) -> Option<WorkTarget> {
        repo_context::inherited_work_target_from_epic(epic)
    }
}

/// A recorded supervisor turn's latest-call occupancy, as auto-clear reads it.
impl From<factory_ops::ContextUsage> for ContextOccupancy {
    fn from(usage: factory_ops::ContextUsage) -> Self {
        ContextOccupancy {
            input_tokens: usage.input_tokens,
            model_context_window: usage.model_context_window,
        }
    }
}

impl AutoClearHooks for Host {
    fn worker_states(
        &self,
        root: &Path,
        store: &dyn AgentStore,
        session: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<Vec<(String, &'static str)>, String> {
        let rows = factory_ops::worker_liveness_rows(root, store, session, now)?;
        Ok(rows
            .into_iter()
            .map(|(name, observation)| (name, observation.state.as_str()))
            .collect())
    }
}

impl ContinuityHooks for Host {
    fn owned_by_project(&self, task: &Task, root: &Path, project: &str) -> bool {
        task_owned_by_project(task, root, Some(project))
    }

    fn merge_guard(&self, root: &Path) -> Box<dyn Fn(&dyn TaskStore, &Task) -> bool> {
        let core = CasCore::with_daemon(root.to_path_buf(), None, None);
        Box::new(move |tasks: &dyn TaskStore, task: &Task| {
            core.guard_direct_update_close_merge_state(tasks, task, None)
                .is_ok()
        })
    }

    fn review_path(&self, task: &Task, repo: &Path) -> &'static str {
        match review_tier::tier_for_delivery(task, repo).map(|decision| decision.tier) {
            Some(review_tier::VerificationTier::Mechanical) => "mechanical close gates",
            Some(review_tier::VerificationTier::Adversarial) => {
                "dedicated verifier and adversarial probe"
            }
            _ => "dedicated verifier",
        }
    }
}
