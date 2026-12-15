use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use crate::artifacts::proof::take_published_proof_notes;
use crate::cloud::syncer::pull::{PullHooks, TaskProofs};
use crate::cloud::{
    Application, CloudConfig, CloudSyncer, CloudSyncerConfig, CloudWorkflowHooks, SyncQueue,
};
use crate::error::CasError;
use crate::git_evidence::detect_repo_root;
use crate::mcp::tools::core::task::repo_context::resolve_repo_context;
use crate::qa_evidence::{bundle_citation_note, cited_bundle_path};
use crate::qa_pass;
use crate::store::TaskStore;
use crate::types::{DeliveryMode, Task};
use crate::worktree::GitOperations;

struct CliPullHooks;

impl CloudWorkflowHooks for Application {
    fn is_slack_source(&self, source: &str) -> bool {
        crate::mcp::tools::core::task::source_claim::is_slack_source(source)
    }

    fn truncate_str(&self, text: &str, max_len: usize) -> String {
        crate::mcp::tools::truncate_str(text, max_len)
    }

    fn caller_prefix(&self) -> &'static str {
        crate::mcp::tools::core::guidance::caller_prefix()
    }

    fn supervisor_name(
        &self,
        agents: &dyn cas_store::AgentStore,
        session: Option<&str>,
    ) -> Option<String> {
        crate::mcp::tools::core::task::lifecycle::supervisor_push::resolve_worker_supervisor(
            agents, session,
        )
        .map(|owner| owner.name)
    }

    fn preferred_epic_id(&self, session: &str) -> Option<String> {
        crate::ui::factory::preferred_epic_id_from_session_metadata_named(session)
    }

    fn supervisor_auth_failure_message(&self, root: &Path, agent: &cas_types::Agent) -> String {
        match crate::mcp::tools::service::factory_ops::supervisor_auth_failure_evidence(root, agent) {
            crate::factory_auth_health::AuthFailureEvidence::Failed { message, .. } => message,
            _ => String::new(),
        }
    }

    #[cfg(test)]
    const SESSION_START_BUDGET_BYTES: usize =
        crate::hooks::handlers::session_budget::SESSION_START_BUDGET_BYTES;

    #[cfg(test)]
    fn task_resetter(&self, root: &Path) -> impl AsyncFn(&str) -> Result<(), String> {
        use crate::mcp::tools::TaskReleaseRequest;
        use rmcp::handler::server::wrapper::Parameters;

        let core = crate::mcp::CasCore::with_daemon(root.to_path_buf(), None, None);
        async move |task_id: &str| {
            core.cas_task_reset(Parameters(TaskReleaseRequest {
                task_id: task_id.into(),
                force: None,
            }))
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
        }
    }

    #[cfg(test)]
    fn branch_status(&self, task: &Task, parent: &str, repo: &Path) -> (Option<String>, u32) {
        use crate::mcp::tools::core::task::lifecycle::close_ops::collect_epic_branch_statuses;

        let row = collect_epic_branch_statuses(std::slice::from_ref(task), parent, repo).remove(0);
        (row.factory_branch, row.unmerged_count)
    }
}

impl CloudSyncer {
    /// Create a syncer for the project that owns the queue.
    pub fn new(queue: Arc<SyncQueue>, cloud_config: CloudConfig, config: CloudSyncerConfig) -> Self {
        Self(cas_cloud::CloudSyncer::new_with_pull_hooks(queue, cloud_config, config, None, &CliPullHooks))
    }

    /// Pin personal pushes to the project that owns the queue and config.
    pub fn new_for_project(
        queue: Arc<SyncQueue>,
        cloud_config: CloudConfig,
        config: CloudSyncerConfig,
        project_canonical_id: String,
        cas_root: &Path,
    ) -> Self {
        Self(cas_cloud::CloudSyncer::new_with_pull_hooks(
            queue,
            cloud_config,
            config,
            Some((project_canonical_id, cas_root)),
            &CliPullHooks,
        ))
    }
}

impl PullHooks for CliPullHooks {
    fn take_task_proofs(&self, task: &mut Task) -> TaskProofs {
        TaskProofs {
            published: take_published_proof_notes(&mut task.notes, &task.id),
            qa_receipts: qa_pass::sync::take(&mut task.notes, &task.id),
        }
    }

    fn restore_task_qa(
        &self,
        root: Option<&Path>,
        store: &dyn TaskStore,
        local: &Task,
        remote: &Task,
        receipts: &[String],
    ) -> Result<(), CasError> {
        if cited_bundle_path(&local.notes).is_none()
            && let Some(cited) = cited_bundle_path(&remote.notes)
        {
            store.append_note(&remote.id, &bundle_citation_note(&cited))?;
        }
        if let Some(root) = root {
            qa_pass::sync::import(root, remote, receipts)
                .map_err(|error| CasError::Other(format!("QA snapshot import failed: {error}")))?;
        }
        Ok(())
    }

    fn verify_live_parked_source(&self, root: &Path, task: &Task) -> anyhow::Result<()> {
        verify_live_parked_source(root, task)
    }
}

pub(super) fn verify_live_parked_source(cas_root: &Path, task: &Task) -> anyhow::Result<()> {
    let delivery = &task.deliverables;
    let target = delivery
        .work_target
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("No work target"))?;
    let branch = delivery
        .parked_branch
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("No parked branch"))?;
    let anchor = delivery
        .factory_branch_anchor
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("No parked commit"))?;
    let context = resolve_repo_context(cas_root, target).map_err(anyhow::Error::msg)?;
    let git = GitOperations::new(detect_repo_root(&context.repo_root)?);
    let live_tip = if task.delivery_mode == DeliveryMode::LocalMerge {
        git.resolve_commit(&format!("refs/heads/{branch}"))
    } else {
        git.origin_branch_tip(branch, Duration::from_secs(10))?
    };
    anyhow::ensure!(
        live_tip.as_deref() == Some(anchor),
        "The live tip of {branch} does not match parked commit {anchor}"
    );
    Ok(())
}
