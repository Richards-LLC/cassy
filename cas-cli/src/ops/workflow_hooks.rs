//! Bind worker and supervisor workflows to the live application.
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
use crate::supervisor_auto_clear::AutoClearHooks;
use crate::supervisor_branch_recovery::RecoveryHooks;
use crate::supervisor_continuity::ContinuityHooks;
use crate::supervisor_notices::NoticeHooks;
use crate::ui::factory::{OperatorReplyPayload, OperatorTurnKind};
use crate::worker_lifecycle::{Application, WorkerHooks};
use crate::worker_task_queue::{QueueHooks, QueueStartPrincipal, WorkerQueue, WorkflowContext};

impl WorkerHooks for Application {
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

impl QueueHooks for Application {
    type Core = CasCore;

    fn queue_context(&self, root: &Path) -> CasCore {
        CasCore::with_daemon(root.to_path_buf(), None, None)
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

    async fn start_queued(
        &self,
        id: &str,
        principal: QueueStartPrincipal<'_>,
    ) -> Result<bool, McpError> {
        let request = TaskStartRequest {
            id: id.into(),
            brief: Some(true),
            force: None,
        };
        let output = self.task_start_for_queue(request, principal).await?;
        Ok(!output.is_error.unwrap_or(false))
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

impl RecoveryHooks for Application {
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
}

impl NoticeHooks for Application {
    const GATE_HOLD_QUEUED: &'static str =
        crate::mcp::tools::core::workflow::gate_hold::GATE_HOLD_QUEUED;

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

    #[cfg(test)]
    fn operator_schema(&self, prompt: &str) -> serde_json::Result<u32> {
        serde_json::from_str::<OperatorReplyPayload>(prompt).map(|payload| payload.schema_version)
    }

    #[cfg(test)]
    fn cleanup_agent_leases(&self, root: &Path, agent: &str) {
        crate::hooks::handlers::cleanup_agent_leases(root, agent);
    }
}

impl AutoClearHooks for Application {
    type Usage = factory_ops::ContextUsage;

    fn occupancy(&self, usage: Self::Usage) -> (u64, Option<u64>) {
        (usage.input_tokens, usage.model_context_window)
    }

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

impl ContinuityHooks for Application {
    fn owned_by_project(&self, task: &Task, root: &Path, project: &str) -> bool {
        task_owned_by_project(task, root, Some(project))
    }

    fn merge_guard(&self, root: &Path) -> impl Fn(&dyn TaskStore, &Task) -> bool {
        let core = CasCore::with_daemon(root.to_path_buf(), None, None);
        move |tasks, task| {
            core.guard_direct_update_close_merge_state(tasks, task, None)
                .is_ok()
        }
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

#[cfg(test)]
mod test_hooks {
    use super::*;
    use crate::mcp::{CasService, daemon, tools::IdRequest};
    use crate::worker_lifecycle::{LifecycleTestHooks, TestCore, TestService};
    use crate::worker_sandbox_profile::SandboxTestHooks;
    use rmcp::{handler::server::wrapper::Parameters, model::CallToolResult};
    use serde_json::Value;

    impl LifecycleTestHooks for Application {
        fn test_core(&self, root: &Path, agent: &str) -> impl TestCore {
            let core = self.queue_context(root);
            core.set_agent_id_for_testing(agent.into());
            core
        }

        fn request_changes(
            &self,
            root: &Path,
            task: &Task,
            decision: &str,
            branch: &str,
        ) -> Result<i64, String> {
            supervisor_push::queue_request_changes_notice(root, task, decision, branch)
        }

        fn shutdown_guards(&self, root: &Path, worker: &str) -> Result<Vec<File>, String> {
            close_continuation::shutdown_guards(root, [worker])
        }
    }

    impl TestCore for CasCore {
        fn service(self) -> impl TestService {
            CasService::new(
                self,
                #[cfg(feature = "mcp-proxy")]
                None,
            )
        }

        async fn start(&self, id: &str) -> Result<CallToolResult, McpError> {
            self.cas_task_start(Parameters(IdRequest { id: id.into() }))
                .await
        }

        async fn close(&self, request: Value) -> Result<CallToolResult, McpError> {
            self.cas_task_close(Parameters(serde_json::from_value(request).unwrap()))
                .await
        }

        async fn advance_queue_after_delivery(&self, id: &str) -> Result<Option<String>, McpError> {
            CasCore::advance_queue_after_delivery(self, id).await
        }
    }

    impl TestService for CasService {
        async fn task_request(&self, request: Value) -> Result<CallToolResult, McpError> {
            self.task(Parameters(serde_json::from_value(request).unwrap()))
                .await
        }

        async fn factory_request(&self, request: Value) -> Result<CallToolResult, McpError> {
            self.factory(Parameters(serde_json::from_value(request).unwrap()))
                .await
        }
    }

    impl SandboxTestHooks for Application {
        fn spawn_spec_json(&self, cli: &str) -> Result<String, String> {
            factory_ops::build_spawn_spec_json(Some(cli), None, None)
        }

        fn apply_worker_metadata(&self, worker: &mut Agent) {
            daemon::apply_factory_worker_metadata(worker, None);
        }

        fn register_worker(
            &self,
            agents: &dyn AgentStore,
            worker: &Agent,
        ) -> cas_store::Result<Agent> {
            daemon::register_with_role_reconciliation(
                agents,
                worker,
                Some(cas_types::AgentRole::Worker),
            )
        }
    }
}
