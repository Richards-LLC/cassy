//! Whether a commit, or a squash carrying its tree, is already on a branch.

use crate::git_evidence::git_ref_exists;

/// cas-127f: true when `commit_ish` is an ancestor of the authoritative
/// parent view. This is deliberately a topology predicate: callers that
/// authorize delivery must additionally use [`delivery_is_proven_on_parent`].
///
/// Used to distinguish "never committed" from "committed, MERGE REQUIRED
/// parked an anchor, supervisor already integrated those commits" — after
/// a successful merge, `count_worker_branch_commits` is 0 even though real
/// work landed on the parent. Fail closed on any git error.
pub fn commit_is_merged_into_parent(
    repo_path: &std::path::Path,
    commit_ish: &str,
    parent_branch: &str,
) -> bool {
    crate::git_evidence::landed(repo_path, commit_ish, parent_branch).is_some()
}

/// Find a commit already on the target whose complete tree equals the
/// submitted branch tip. This is the exact shape produced by a squash merge:
/// the original commit is not an ancestor, but the resulting snapshot is.
pub fn find_squash_tree_match(
    repo_path: &std::path::Path,
    source_commit: &str,
    parent_branch: &str,
) -> Option<String> {
    use crate::bounded_process::Command;

    let source_tree = Command::new("git")
        .args(["show", "-s", "--format=%T", source_commit, "--"])
        .current_dir(repo_path)
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let source_tree = String::from_utf8_lossy(&source_tree.stdout)
        .trim()
        .to_string();
    if source_tree.is_empty() {
        return None;
    }
    for target in [parent_branch.to_string(), format!("origin/{parent_branch}")] {
        if !git_ref_exists(repo_path, &target) {
            continue;
        }
        let history = Command::new("git")
            .args(["log", "--format=%H %T", &target, "--"])
            .current_dir(repo_path)
            .output()
            .ok()?;
        if !history.status.success() {
            continue;
        }
        if let Some(sha) = String::from_utf8_lossy(&history.stdout)
            .lines()
            .filter_map(|line| line.split_once(' '))
            .find_map(|(sha, tree)| (tree == source_tree).then(|| sha.to_string()))
        {
            return Some(sha);
        }
    }
    None
}

#[cfg(test)]
mod tests;
