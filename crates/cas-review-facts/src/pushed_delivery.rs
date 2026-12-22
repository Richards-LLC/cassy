//! Whether a tip is the worker's own pushed delivery.

use cas_landing::delivery_branch::task_delivery_branch_matches;
use cas_runtime::git_evidence::{git_commit_is_ancestor, resolve_branch_sha};
use cas_types::{Task, TaskType};

#[cfg(test)]
mod tests;

/// cas-46ea: the one definition of a pushed delivery tip, shared with
/// merge-on-green (cas-20d3). `tip` qualifies when it is on the assignee's own
/// delivery branch for this task and origin already holds it, so the merge
/// carries the worker's pushed work rather than a supervisor-authored commit.
///
/// cas-e9d6: factory agents share one Git author identity, so authorship
/// cannot tell a worker's commit from a supervisor's. The worker's own local
/// branch can: only the worker commits to `refs/heads/<branch>`, while a
/// commit pushed straight to origin by anyone else exists only on the
/// remote-tracking ref. The tip must be on both.
// gate[G-91 close-after-merge integrity]: Pushed delivery tip ownership (merge-on-green close)
pub fn pushed_delivery_tip(
    repo: &std::path::Path,
    task: &Task,
    branch: &str,
    tip: &str,
) -> Result<(), String> {
    if task.task_type == TaskType::Epic {
        return Err(crate::gates::tag("G-91", "an epic closes through epic verification"));
    }
    let Some(worker) = task.assignee.as_deref() else {
        return Err(crate::gates::tag("G-91", "the task has no assignee"));
    };
    let branch = branch.strip_prefix("origin/").unwrap_or(branch);
    if !task_delivery_branch_matches(
        branch, worker, &task.id,
    ) {
        return Err(crate::gates::tag("G-91", format!("{branch} is not {worker}'s delivery branch for {}", task.id)));
    }
    let Some(pushed) = resolve_branch_sha(repo, &format!("refs/remotes/origin/{branch}")) else {
        return Err(crate::gates::tag("G-91", format!("cached origin/{branch} does not resolve; live publication is unknown")));
    };
    if pushed != tip && !git_commit_is_ancestor(repo, tip, &pushed) {
        return Err(crate::gates::tag("G-91", format!("{tip} is absent from cached origin/{branch}; live publication is unknown")));
    }
    let local = resolve_branch_sha(repo, &format!("refs/heads/{branch}"));
    let remote = crate::store::find_cas_root_ignoring_env(repo).ok().is_some_and(|root|
        crate::cloud::peer_mailbox::train_parks::admitted(&root, task, branch, tip));
    if !local.is_some_and(|local| local == tip || git_commit_is_ancestor(repo, tip, &local)) && !remote {
        return Err(crate::gates::tag("G-91", format!(
            "{tip} is on cached origin/{branch} but not on {worker}'s local {branch}; this does not establish the worker's own delivery"
        )));
    }
    Ok(())
}
