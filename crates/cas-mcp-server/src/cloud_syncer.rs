//! Cloud sync with Cassy's task proof, QA receipt and parked-delivery hooks.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use crate::artifacts::proof::take_published_proof_notes;
use crate::cloud::syncer::pull::{PullHooks, TaskProofs};
use crate::cloud::{CloudConfig, CloudSyncerConfig, SyncQueue};
use crate::error::CasError;
use crate::git_evidence::detect_repo_root;
use crate::qa_evidence::{bundle_citation_note, cited_bundle_path};
use crate::qa_pass;
use crate::store::TaskStore;
use crate::tools::core::task::repo_context::resolve_repo_context;
use crate::types::{DeliveryMode, Task};
use crate::worktree::GitOperations;

/// Cloud sync wrapper installing Cassy's task proof, QA receipt and parked-delivery hooks.
///
/// Wraps [`cas_cloud::CloudSyncer`] via [`std::ops::Deref`] so instance method calls
/// (`syncer.is_available()`, `syncer.sync(...)`, etc.) resolve automatically. Downstream code
/// referencing associated function paths (such as `CloudSyncer::is_available`) should migrate
/// to closures (`|syncer| syncer.is_available()`) or `cas_cloud::CloudSyncer::<method>`.
pub struct CloudSyncer(pub cas_cloud::CloudSyncer);

impl std::ops::Deref for CloudSyncer {
    type Target = cas_cloud::CloudSyncer;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

struct TaskPullHooks;

impl CloudSyncer {
    /// Create a syncer for the project that owns the queue.
    pub fn new(queue: Arc<SyncQueue>, cloud_config: CloudConfig, config: CloudSyncerConfig) -> Self {
        Self(cas_cloud::CloudSyncer::new_with_pull_hooks(queue, cloud_config, config, None, &TaskPullHooks))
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
            &TaskPullHooks,
        ))
    }
}

impl PullHooks for TaskPullHooks {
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
            qa_pass::sync::import(root, remote, receipts).map_err(|error| {
                match error.downcast::<cas_store::StoreError>() {
                    Ok(error) => CasError::from(error),
                    Err(error) => CasError::Other(format!("QA snapshot import failed: {error}")),
                }
            })?;
        }
        Ok(())
    }

    fn verify_live_parked_source(&self, root: &Path, task: &Task) -> anyhow::Result<()> {
        verify_live_parked_source(root, task)
    }
}

pub fn verify_live_parked_source(cas_root: &Path, task: &Task) -> anyhow::Result<()> {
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
