//! The branch that holds a task's delivery and the tip a worker published on it.

use cas_types::{Task, TaskStatus};

use super::super::commit_identity::commit_ids_match;
use crate::git_evidence::{git_commit_is_ancestor, git_ref_exists, is_safe_git_refname};

/// cas-e33f (GH #1004): agents that held this task before a transfer,
/// recovered from the audit notes the transfer path writes
/// (`Handoff from <agent> to …` and a supervisor force-transfer's
/// `released live lease from '<agent>'`). Legacy tasks transferred before
/// `handoff_branches` existed have only this record. Most recent first.
pub fn handoff_prior_holders(notes: &str) -> Vec<&str> {
    let mut holders = Vec::new();
    for line in notes.lines().rev() {
        let holder = if let Some((_, rest)) = line.split_once("] Handoff from ") {
            rest.split_once(" to ").map(|(holder, _)| holder)
        } else if let Some((_, rest)) = line.split_once("released live lease from '") {
            rest.split_once('\'').map(|(holder, _)| holder)
        } else {
            None
        };
        if let Some(holder) = holder.map(str::trim).filter(|holder| {
            !holder.is_empty() && !holder.contains(char::is_whitespace)
        }) {
            if !holders.contains(&holder) {
                holders.push(holder);
            }
        }
    }
    holders
}

/// cas-e33f (GH #1004): the branch that holds this task's commits.
///
/// Normally that is the assignee's own `factory/<assignee>`. After a
/// handoff (worker → supervisor) the new assignee has no such branch; the
/// commits live on the original worker's branch instead. Candidates, in
/// order: the commit-time `parked_branch`, the assignee's branches, recorded
/// handoff branches (most recent first), then branches named by transfer
/// audit notes — each checked locally, then as `origin/<branch>`. Returns
/// `None` when none of the recorded candidates resolves. A released task
/// retains its recorded delivery even though it no longer has an assignee.
pub fn task_delivery_branch(repo_path: &std::path::Path, task: &Task) -> Option<String> {
    let unique = task_delivery_branch_candidates(task);
    unique.into_iter().find_map(|branch| {
        [branch.clone(), format!("origin/{branch}")].into_iter()
            .find(|reference| git_ref_exists(repo_path, reference))
    })
}

/// The branch names that may hold `task`'s commits, in
/// [`task_delivery_branch`] order, deduplicated and refname-safe: the
/// recorded parked branch, the assignee's per-task and own branches, then
/// handoff branches and prior holders' branches.
pub fn task_delivery_branch_candidates(task: &Task) -> Vec<String> {
    let mut candidates = Vec::new();
    if task.status == TaskStatus::AwaitingMerge {
        candidates.extend(task.deliverables.parked_branch.clone());
    }
    if let Some(assignee) = task.assignee.as_deref() {
        candidates.push(crate::worktree::worker_task_branch(assignee, &task.id));
        candidates.extend(task.deliverables.factory_branch_start.as_ref()
            .filter(|start| start.assignee == assignee).map(|start| start.branch.clone()));
        candidates.push(format!("factory/{assignee}"));
    }
    candidates.extend(task.deliverables.parked_branch.clone());
    candidates.extend(task.deliverables.handoff_branches.iter().rev().cloned());
    candidates.extend(
        handoff_prior_holders(&task.notes)
            .into_iter()
            .map(|holder| format!("factory/{holder}")),
    );
    // cas-d9d38: an approved rebind records its lane only as the start
    // boundary (for example a `-redelivery` suffix). Last, so earlier
    // candidates keep their precedence.
    candidates.extend(task.deliverables.factory_branch_start.as_ref().map(|start| start.branch.clone()));
    let mut unique: Vec<String> = Vec::new();
    for candidate in candidates {
        if is_safe_git_refname(&candidate) && !unique.contains(&candidate) {
            unique.push(candidate);
        }
    }
    unique
}

/// cas-6c33: a branch spelled as its remote-tracking ref (`origin/<name>`) is
/// still the branch `<name>`. Fetching it, or building `origin/` around it,
/// as spelled names refs that do not exist.
pub fn remote_branch_name(branch: &str) -> &str {
    branch.strip_prefix("origin/").unwrap_or(branch)
}

/// Delivery spellings are matched against an already-authorized worker/task;
/// their suffix is never an authority for the worker identity (cas-4fe8).
pub fn task_delivery_branch_matches(branch: &str, worker: &str, task_id: &str) -> bool {
    if branch == format!("factory/{worker}") {
        return true;
    }
    let prefix = format!("factory/{worker}-");
    let Some(rest) = branch.strip_prefix(&prefix) else { return false; };
    let base = rest.strip_suffix("-fix")
        .or_else(|| rest.strip_suffix("-resume"))
        .or_else(|| rest.rsplit_once("-r").and_then(|(base, round)| {
            (!round.is_empty() && round.bytes().all(|b| b.is_ascii_digit())).then_some(base)
        }))
        .unwrap_or(rest);
    base == task_id || base.strip_prefix("cas-").is_some_and(|short| {
        short.len() >= 4 && short.bytes().all(|b| b.is_ascii_hexdigit())
            && task_id.strip_prefix("cas-").is_some_and(|full| full.starts_with(short))
    })
}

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

#[cfg(test)]
mod tests;
