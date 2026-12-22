//! Which commits are a task's own: the ones Cassy recorded for it, the ones
//! that name it, and whether a delivery tip belongs to it.

use cas_types::Task;

use super::super::task_attribution::authorized_merge_parents;
use crate::git_evidence::git_commit_is_ancestor;

/// cas-9596 (GH #82): evidence that a commit belongs to one task, regardless
/// of which assignee produced it.
///
/// A task can span several workers and work cycles — worker 1 pushes WIP and
/// dies, the supervisor preserves it, worker 2 finishes. Commits from those
/// earlier cycles are still *this task's* work, so gates that ask "was this
/// pre-existing / foreign?" must be able to recognize them.
///
/// Empty (`default()`) means "attribution unavailable", which reproduces the
/// pre-cas-9596 behavior: nothing is recognized as the task's own.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskCommitIdentity {
    /// Exact side parents the supervisor approved for this work target.
    pub approved_merge_parents: Vec<String>,
    /// Validated start boundary. Backward receipt expansion must stop here;
    /// explicitly identified earlier-cycle work remains attributable.
    pub start_base: Option<String>,
    /// The task id, matched as a whole token against commit messages.
    pub task_id: Option<String>,
    /// Commit ids Cassy durably recorded for this task (active and historical
    /// parked factory anchors, worker delivery receipts, and exact approved
    /// verification delivery anchors), plus any server-validated current
    /// delivery tip supplied by the close path. Exact evidence that needs no
    /// commit-message convention.
    pub known_commits: Vec<String>,
    /// Exact unmerged commits transferred by a cancelled task's explicit
    /// successor link. Keep this authority distinct from ordinary WIP anchors.
    pub superseded_commits: Vec<String>,
}

impl TaskCommitIdentity {
    pub fn is_empty(&self) -> bool {
        self.task_id.is_none() && self.known_commits.is_empty() && self.superseded_commits.is_empty()
    }

    /// True when `commit` is one of the recorded task commits.
    ///
    /// Both sides are git object ids, so a prefix match in either direction is
    /// the same commit (Cassy records full ids; git may hand back an
    /// abbreviation).
    pub fn matches_known_commit(&self, commit: &str) -> bool {
        Self::matches_commit_in(&self.known_commits, commit) || self.matches_superseded_commit(commit)
    }

    pub fn matches_superseded_commit(&self, commit: &str) -> bool {
        Self::matches_commit_in(&self.superseded_commits, commit)
    }

    pub fn matches_commit_in(known_commits: &[String], commit: &str) -> bool {
        let commit = commit.trim().to_ascii_lowercase();
        if commit.is_empty() {
            return false;
        }
        known_commits.iter().any(|known| {
            let known = known.trim().to_ascii_lowercase();
            !known.is_empty() && (known.starts_with(&commit) || commit.starts_with(&known))
        })
    }
}

/// Collect every durable commit id Cassy recorded for this task, plus the task
/// id itself, into one attribution record.
///
/// `latest_delivery_commit` is the commit sha from the task's most recent
/// worker delivery receipt (the caller reads it from the delivery store).
pub fn task_commit_identity(
    task: &Task,
    latest_delivery_commit: Option<String>,
) -> TaskCommitIdentity {
    let mut known_commits = Vec::new();
    for commit in task
        .deliverables
        .factory_branch_anchor
        .iter()
        .cloned()
        .chain(
            task.deliverables
                .historical_factory_branch_anchors
                .iter()
                .cloned(),
        )
        .chain(latest_delivery_commit)
        .map(|commit| commit.trim().to_string())
        .filter(|commit| !commit.is_empty())
    {
        if !known_commits
            .iter()
            .any(|known: &String| known.eq_ignore_ascii_case(&commit))
        {
            known_commits.push(commit);
        }
    }
    TaskCommitIdentity {
        superseded_commits: Vec::new(),
        approved_merge_parents: authorized_merge_parents(task),
        start_base: None,
        task_id: Some(task.id.clone()),
        known_commits,
    }
}

/// True when `message` references `task_id` as a whole token.
///
/// Guards against prefix collisions: `cas-f1b12` must not be read as a
/// reference to `cas-f1b1`.
pub fn message_references_task(message: &str, task_id: &str) -> bool {
    if task_id.is_empty() {
        return false;
    }
    let haystack = message.to_ascii_lowercase();
    let needle = task_id.to_ascii_lowercase();
    let boundary = |character: Option<char>| {
        character.is_none_or(|character| !character.is_ascii_alphanumeric() && character != '-')
    };
    let mut offset = 0;
    while let Some(found) = haystack[offset..].find(&needle) {
        let start = offset + found;
        let end = start + needle.len();
        let before = haystack[..start].chars().next_back();
        let after = haystack[end..].chars().next();
        if boundary(before) && boundary(after) {
            return true;
        }
        offset = start + 1;
    }
    false
}

/// True when `commit` is attributable to the task described by `identity`.
///
/// Two independent signals, either sufficient: a durably recorded task commit
/// id, or a commit message that names the task. Returns false when attribution
/// evidence is unavailable — callers use this to *relax* a gate, so an unknown
/// commit must stay unattributed.
pub fn commit_is_task_attributable(
    repo_path: &std::path::Path,
    commit: &str,
    identity: &TaskCommitIdentity,
) -> bool {
    use crate::bounded_process::Command;

    if commit.is_empty() || commit.starts_with('-') || identity.is_empty() {
        return false;
    }
    if identity.matches_known_commit(commit) {
        return true;
    }
    let Some(task_id) = identity.task_id.as_deref() else {
        return false;
    };
    let message = Command::new("git")
        .args(["log", "-1", "--format=%B", commit, "--"])
        .current_dir(repo_path)
        .output();
    match message {
        Ok(output) if output.status.success() => {
            message_references_task(&String::from_utf8_lossy(&output.stdout), task_id)
        }
        _ => false,
    }
}

/// Two commit ids refer to the same commit when one is a prefix of the
/// other — `commit_receipt` accepts unambiguous abbreviations, so a literal
/// `==` would report a false discrepancy for `abc1234` vs its full SHA.
pub fn commit_ids_match(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim(), b.trim());
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let (long, short) = if a.len() >= b.len() { (a, b) } else { (b, a) };
    long.starts_with(short)
}

/// A reused worker lane is not task identity. The recorded start excludes
/// preceding work, including a prior task's tip at exactly that boundary.
/// Legacy tasks need a durable task anchor or an explicitly named commit.
pub fn delivery_tip_belongs_to_task(
    repo: &std::path::Path,
    task: &Task,
    branch: &str,
    tip: &str,
) -> bool {
    let branch = branch.strip_prefix("origin/").unwrap_or(branch);
    // Older release paths retained the preceding holder's start. Like close
    // attribution, ignore an unusable binding and require explicit task commit
    // identity below; a stale record cannot veto the new holder's own work.
    if let Some(start) = task.deliverables.factory_branch_start.as_ref().filter(|start| {
        task.assignee.as_deref() == Some(start.assignee.as_str())
            && task.deliverables.work_target.as_ref() == Some(&start.work_target)
            && branch == start.branch
    }) {
        return tip != start.base_sha
            && git_commit_is_ancestor(repo, &start.base_sha, tip);
    }
    let identity = task_commit_identity(task, None);
    commit_is_task_attributable(repo, tip, &identity)
        || identity.known_commits.iter().any(|anchor| {
            git_commit_is_ancestor(repo, anchor, tip)
        })
}

pub const CANDIDATE_COMMIT_PREFIX: &str = "CAS_PREMERGE_CANDIDATE_V1 ";

#[cfg(test)]
mod tests;
