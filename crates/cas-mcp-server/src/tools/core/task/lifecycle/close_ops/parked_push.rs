//! cas-30c2: a worker's push to the branch of an `awaiting_merge` delivery is
//! followed by the daemon, so the supervisor learns of it without anyone
//! retrying a close. The follow reuses the close retry's guarded anchor advance
//! and the pre-merge verification pipeline; it adds no merge path.
use super::*;

/// The branch and tip a worker has published for `task`'s delivery. Read from
/// local refs (a worktree's push updates the project's `origin/<branch>`).
/// Discovery makes no network call; anchor advance separately observes live
/// origin before recording publication evidence. `None` while the lane's local
/// and published tips differ: the pre-merge verifier reads the local branch.
pub fn published_tip(repo: &std::path::Path, task: &Task) -> Option<(String, String)> {
    let lane = task_delivery_branch(repo, task)?;
    let branch = remote_branch_name(&lane);
    let published = if task.delivery_mode == cas_types::DeliveryMode::LocalMerge {
        format!("refs/heads/{branch}")
    } else {
        format!("refs/remotes/origin/{branch}")
    };
    let tip = crate::git_evidence::resolve_ref_commit_sha(repo, &published)?;
    (crate::git_evidence::resolve_ref_commit_sha(repo, &format!("refs/heads/{branch}")).as_deref()
        == Some(tip.as_str()))
    .then(|| (branch.to_string(), tip))
}

/// The branch and tip of a push that continues `task`'s parked delivery: a
/// published tip strictly ahead of the recorded anchor.
pub fn pushed_continuation(repo: &std::path::Path, task: &Task) -> Option<(String, String)> {
    let recorded = task.deliverables.factory_branch_anchor.as_deref()?;
    let (branch, tip) = published_tip(repo, task).filter(|_| task.status == TaskStatus::AwaitingMerge)?;
    (!commit_ids_match(recorded, &tip) && git_commit_is_ancestor(repo, recorded, &tip))
        .then_some((branch, tip))
}

impl CasCore {
    /// Move a parked task to the tip its worker pushed. `self` acts as that
    /// worker, so the supervisor is woken: a lifecycle push is never sent to
    /// the supervisor that made the change itself. The guarded anchor advance
    /// re-arms the delivery's CI and containment watches and sends the one wake
    /// naming the new tip; then, when a review already exists, `supervisor`
    /// puts that tip through the pre-merge pipeline (patch-id carry keeps an
    /// approval for an equivalent change). `false` when the push is not
    /// provably this task's own continuation, the supervisor owes a ruling on
    /// its approach, or the advance did not land.
    pub(crate) fn follow_parked_push(
        &self,
        supervisor: &CasCore,
        tasks: &dyn cas_store::TaskStore,
        task: &Task,
        repo: &std::path::Path,
        target: &str,
        branch: &str,
        tip: &str,
    ) -> bool {
        let Some(recorded) = task.deliverables.factory_branch_anchor.as_deref() else {
            return false;
        };
        // A parked task is judged as the active lane it was, as for a reviewed
        // correction: sibling leases and foreign task commits still stop it.
        let mut lane = task.clone();
        lane.status = TaskStatus::InProgress;
        if !self.tip_is_own_task_lineage(tasks, &lane, repo, Some(branch), recorded, Some(tip))
            || !parked_anchor_advance_with_target_is_attributable(
                repo,
                recorded,
                tip,
                &task.id,
                self.sibling_lease_boundary(tasks, task),
                target,
            )
        {
            return false;
        }
        match crate::tools::core::task::repeat_review::holds_pushed_version(&self.cas_root, task) {
            Ok(false) => {}
            Ok(true) => return false,
            Err(error) => {
                tracing::warn!(task_id = %task.id, %error, "parked push not followed: rejections unreadable");
                return false;
            }
        }
        if let Err(error) = self.advance_awaiting_merge_anchor(tasks, task, repo, target, Some(tip)) {
            tracing::warn!(task_id = %task.id, %error, "parked push not followed");
            return false;
        }
        let Ok(advanced) = tasks.get(&task.id) else {
            return false;
        };
        if advanced.deliverables.factory_branch_anchor.as_deref() != Some(tip) {
            return false;
        }
        if cas_store::get_latest_verification_dispatch(&self.cas_root, &task.id)
            .ok()
            .flatten()
            .is_some()
            && let Err(held) = supervisor.prepare_premerge_verification(&advanced, repo, branch, target)
        {
            tracing::info!(task_id = %task.id, %tip, error = %held.message, "parked push: pre-merge review held");
        }
        true
    }
}
