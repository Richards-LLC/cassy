//! Whether a commit is another task's work, and which merge sources a
//! supervisor granted this one.

use std::path::Path;

use cas_types::Task;

use super::super::commit_identity::{TaskCommitIdentity, message_references_task};
use super::super::delivery_git::text as git_text;
use crate::git_evidence::{git_commit_is_ancestor, is_safe_git_refname};

pub fn references_foreign_task(message: &str, identity: &TaskCommitIdentity) -> bool {
    message
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
        .any(|word| {
            word.get(..4)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("cas-"))
                && word.get(4..).is_some_and(|id| {
                    (4..=8).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_hexdigit())
                })
                && identity.task_id.as_deref() != Some(word)
        })
}

/// cas-f38ca / cas-f2eb: the subject line names the task that owns a
/// commit. One whose subject claims another task, and not this one, is that
/// task's work even when its body mentions this task as context ("workers on
/// cas-940f base on this").
pub fn subject_claims_another_task(message: &str, identity: &TaskCommitIdentity) -> bool {
    let subject = message.trim().lines().next().unwrap_or("");
    // Conventional task scopes/prefixes and trailing task annotations claim
    // ownership; a task named in explanatory prose after ':' is context.
    let prefix = subject.split_once(':').map_or(subject, |(prefix, _)| prefix);
    let mut trailing = subject.trim_end();
    let mut foreign_annotation = false;
    while let Some((rest, annotation)) = trailing.strip_suffix(')')
        .and_then(|text| text.rsplit_once('('))
        .or_else(|| trailing.strip_suffix(']').and_then(|text| text.rsplit_once('[')))
    {
        foreign_annotation |= references_foreign_task(annotation, identity);
        trailing = rest.trim_end();
    }
    !identity
        .task_id
        .as_deref()
        .is_some_and(|id| message_references_task(subject, id))
        && (references_foreign_task(prefix, identity)
            || foreign_annotation)
}

/// GH #1151: whether `commit` is another task's work under the subject rule
/// above. An unreadable commit is not shown to be foreign.
pub fn commit_claims_another_task(
    repo: &Path,
    commit: &str,
    identity: &TaskCommitIdentity,
) -> bool {
    is_safe_git_refname(commit)
        && git_text(repo, &["log", "-1", "--format=%B", commit, "--"])
            .is_some_and(|message| claims_another_task(repo, commit, &message, identity))
}

/// The subject rule yields to explicit authority: a cancelled predecessor's
/// successor link (cas-aacc) or a supervisor's `merge_source` grant. cas-8144:
/// the grant adopts the named commit and its ancestors whether they arrived by
/// merge or by fast-forward, so a lane moved onto a commit whose subject names
/// another task needs no rewrite or cancel-and-recreate. Descendants of the
/// grant are still judged by the subject rule.
pub fn claims_another_task(repo: &Path, sha: &str, message: &str, identity: &TaskCommitIdentity) -> bool {
    // cas-f45f: a commit Cassy recorded for this task is never another task's.
    !identity.matches_known_commit(sha)
        && subject_claims_another_task(message, identity)
        && !identity
            .approved_merge_parents
            .iter()
            .any(|source| git_commit_is_ancestor(repo, sha, source))
}

pub fn authorized_merge_parents(task: &Task) -> Vec<String> {
    task.deliverables.authorized_merge_sources.iter().filter(|source| {
        Some(&source.work_target) == task.deliverables.work_target.as_ref()
            && !source.supervisor_id.trim().is_empty()
            && matches!(source.commit.len(), 40 | 64)
            && source.commit.bytes().all(|byte| byte.is_ascii_hexdigit())
    }).map(|source| source.commit.to_ascii_lowercase()).collect()
}
