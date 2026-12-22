//! A supervisor who only moved a stranded branch is not its author (cas-f739).
use super::{ancestor, commit};
use crate::bounded_process::Command;
use cas_types::Task;
use std::path::Path;

pub(super) struct Recovery {
    pub agent_id: String,
    name: String,
    /// The branch the recovery created and parked the task on.
    pub branch: String,
    pub head: String,
}

impl Recovery {
    pub fn names(&self, actor: &str) -> bool {
        actor == self.agent_id || actor == self.name
    }
}

/// The task's completed branch recovery, when the delivery still holds nothing
/// beyond the recovered head except clean merges of its target. `None` keeps
/// the recovering agent in the lineage, so every missing fact refuses.
pub(super) fn unchanged(root: &Path, task: &Task, repo: &Path) -> Option<Recovery> {
    let record = cas_store::branch_recovery(root, &task.id).ok()??;
    let name = crate::store::open_agent_store(root).ok()?.get(&record.agent_id).ok()?.name;
    let branch = crate::factory_isolation::worker_task_branch(&name, &task.id);
    let recovery = Recovery { head: commit(repo, &record.head)?, agent_id: record.agent_id, name, branch };
    let d = &task.deliverables;
    let parked = d.parked_branch.as_deref()?;
    // A legacy record does not say the recovery finished; only a finished one
    // rebinds the task to the recovering agent and its branch.
    let rebound = parked == recovery.branch
        && task.assignee.as_deref().is_some_and(|assignee| recovery.names(assignee))
        && !d.handoff_branches.is_empty();
    if record.legacy && !rebound {
        return None;
    }
    // The live branch shows a commit made after the recorded anchor. Once it is
    // deleted, the tip observed on origin at park stands in for it.
    let mut tips: Vec<String> = [format!("refs/heads/{parked}"), format!("refs/remotes/origin/{parked}")]
        .iter().filter_map(|branch| commit(repo, branch)).collect();
    if tips.is_empty() && d.published_delivery.as_ref().is_none_or(|published| published.branch != parked) {
        return None;
    }
    let recorded = d.factory_branch_anchor.iter()
        .chain(&d.historical_factory_branch_anchors)
        .chain(d.declined_factory_branch_anchors.iter().flatten())
        .chain(d.published_delivery.iter().map(|published| &published.commit));
    for tip in recorded {
        tips.push(commit(repo, tip)?);
    }
    let target = d.work_target.as_ref().map(|target| target.target_branch.as_str());
    tips.iter().all(|tip| only_target_merges(repo, tip, &recovery.head, target)).then_some(recovery)
}

/// Whether `tip` reaches `head` through nothing but clean merges of `target`.
fn only_target_merges(repo: &Path, tip: &str, head: &str, target: Option<&str>) -> bool {
    let mut current = tip.to_owned();
    loop {
        match ancestor(repo, &current, head) {
            Some(true) => return true,
            Some(false) => {}
            None => return false,
        }
        let Some(first) = target.and_then(|target| clean_target_merge(repo, &current, target)) else {
            return false;
        };
        current = first;
    }
}

/// The first parent of `merge`, when its second parent was a tip of `target`
/// and its tree is exactly what Git merges without help. Reachability from the
/// target proves nothing: once shipped, added work is reachable too.
fn clean_target_merge(repo: &Path, merge: &str, target: &str) -> Option<String> {
    let git = |args: &[&str]| {
        let out = Command::new("git").args(args).current_dir(repo).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    let parents = git(&["show", "-s", "--format=%P", merge])?;
    let (first, second) = parents.split_once(' ').filter(|(_, second)| !second.contains(' '))?;
    let target = commit(repo, &format!("refs/remotes/origin/{target}"))
        .or_else(|| commit(repo, &format!("refs/heads/{target}")))?;
    if !git(&["rev-list", "--first-parent", &target])?.lines().any(|tip| tip == second) {
        return None;
    }
    // A conflict exits nonzero, so a hand-resolved merge never matches.
    let merged = git(&["merge-tree", "--write-tree", first, second])?;
    (git(&["rev-parse", &format!("{merge}^{{tree}}")])? == merged).then(|| first.to_owned())
}
