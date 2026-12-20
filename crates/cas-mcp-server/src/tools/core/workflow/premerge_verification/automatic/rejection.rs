use super::{Candidate, CasCore, Path, VerificationDispatch};

pub(super) fn outcome(
    core: &CasCore,
    dispatch: &VerificationDispatch,
    candidate: Option<&Candidate>,
) -> String {
    let delivery = core.open_task_store().ok().and_then(|tasks| tasks.get(&dispatch.task_id).ok())
        .map(|task| task.deliverables);

    // Returning a rejected delivery clears green_merge_commit. The dispatch
    // still binds the reviewed target head and its delivered commits.
    if let (Some(proof), Some(delivery)) = (&dispatch.repository, &delivery)
        && (delivery.green_merge_commit.as_ref() == Some(&proof.head_commit)
            || delivery.work_target.as_ref().is_some_and(|target| {
                proof.target_branch.as_ref() == Some(&target.target_branch)
            }))
        && !proof.anchor_commits.is_empty()
        && proof.anchor_commits.iter().all(|anchor| {
            crate::git_evidence::git_commit_is_ancestor(
                Path::new(&proof.repository_root), anchor, &proof.head_commit,
            )
        })
    {
        return format!(
            "The delivery had already landed by {:.12}. Make a forward repair in a new commit.",
            proof.head_commit
        );
    }

    let repairing = delivery.and_then(|delivery| delivery.premerge_repair)
        .is_some_and(|repair| repair.dispatch_id == dispatch.id);
    if candidate.is_none() && !repairing {
        return "Check whether the delivery landed before choosing a repair.".into();
    }
    let repair = if repairing { " Cassy returned it to its worker for one automatic repair." } else { "" };
    format!("Its queued merge was dropped.{repair} Its next park gets a new review. No merge retry is needed.")
}
