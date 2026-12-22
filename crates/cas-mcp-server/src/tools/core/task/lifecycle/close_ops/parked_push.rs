//! cas-30c2: a worker's push to the branch of an `awaiting_merge` delivery is
//! followed by the daemon, so the supervisor learns of it without anyone
//! retrying a close. The follow reuses the close retry's guarded anchor advance
//! and the pre-merge verification pipeline; it adds no merge path.
use super::*;

pub use super::delivery_branch_resolution::{published_tip, pushed_continuation};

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
