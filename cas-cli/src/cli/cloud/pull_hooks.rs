use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use crate::artifacts::proof::take_published_proof_notes;
use crate::cloud::peer_mailbox::ClaimedPeerMessage;
use crate::cloud::syncer::pull::{PullHooks, TaskProofs};
use crate::cloud::{CloudConfig, CloudSyncerConfig, CloudWorkflowHooks, SyncQueue};
use crate::error::CasError;
use crate::git_evidence::detect_repo_root;
use crate::mcp::tools::core::task::repo_context::resolve_repo_context;
use crate::mcp::tools::service::{agent_liveness, factory_ops, mutation_receipt};
use crate::ops::workflow_host::Host;
use crate::qa_evidence::{bundle_citation_note, cited_bundle_path};
use crate::qa_pass;
use crate::store::TaskStore;
use crate::types::{DeliveryMode, Task};
use crate::worktree::GitOperations;

/// Cloud sync wrapper installing Cassy's task proof, QA receipt and parked-delivery hooks.
///
/// Wraps [`cas_cloud::CloudSyncer`] via [`std::ops::Deref`] so instance method calls
/// (`syncer.is_available()`, `syncer.sync(...)`, etc.) resolve automatically. Downstream code
/// referencing associated function paths (such as `CloudSyncer::is_available`) should migrate
/// to closures (`|syncer| syncer.is_available()`) or `cas_cloud::CloudSyncer::<method>`.
pub struct CloudSyncer(pub(crate) cas_cloud::CloudSyncer);

impl std::ops::Deref for CloudSyncer {
    type Target = cas_cloud::CloudSyncer;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

struct CliPullHooks;

impl CloudWorkflowHooks for Host {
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

    fn peer_legacy_approval(&self, message: &ClaimedPeerMessage) -> bool {
        crate::mcp::tools::core::workflow::premerge_verification::legacy_peer_approval(message)
    }

    fn peer_supervisor_is_live(&self, agent: &cas_types::Agent, stale_secs: i64) -> bool {
        agent_liveness::evaluate_supervision_liveness_with(
            agent,
            agent_liveness::agent_process_is_alive(agent),
            stale_secs,
        )
        .is_live()
    }

    fn peer_message_committed(&self, reference: &str) {
        mutation_receipt::message_ref_committed(reference)
    }

    fn peer_transcript(
        &self,
        agent: &cas_types::Agent,
        session: &str,
    ) -> Option<(std::path::PathBuf, cas_mux::SupervisorCli)> {
        let (cli, account_key) = if agent.role == cas_types::AgentRole::Worker {
            (
                factory_ops::worker_cli_from_agent(agent),
                "worker_account_dir",
            )
        } else {
            (
                factory_ops::supervisor_cli_from_agent(agent),
                "supervisor_account_dir",
            )
        };
        // Never match by shared cwd. Only this session can authorize a transcript.
        let path = factory_ops::resolve_worker_transcript_path_for_account(
            None,
            session,
            cli,
            agent.metadata.get(account_key).map(String::as_str),
        )?;
        Some((path, cli))
    }

    fn peer_redact_secrets(&self, text: String) -> String {
        crate::hooks::handlers::handlers_events::message_display::redact_secrets(text).0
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
