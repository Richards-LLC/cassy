//! Git facts shown beside a worker, and how recently its checkout changed.

use std::path::Path;
use std::time::{Duration, SystemTime};

use crate::transcript_evidence::transcript_mtime_age;

/// Truncate a stored full-width SHA to a human-readable prefix for display.
///
/// cas-ea51: `WorkerGitStatus.head_sha` is stored full-width (40 chars) so it
/// is an exact join key, but a 40-char SHA in a status line is noise. This
/// keeps the pre-existing 8-char visual width. Length-safe by construction, so
/// the `"?"` error sentinel passes through unchanged rather than panicking on a
/// slice out of bounds.
pub fn head_sha_for_display(sha: &str) -> &str {
    &sha[..sha.len().min(8)]
}

pub fn run_git(path: &std::path::Path, args: &[&str]) -> std::result::Result<String, String> {
    let output = cas_runtime::bounded_process::Command::new("git")
        .args(args)
        .current_dir(path)
        .output()
        .map_err(|e| format!("git {} failed to start: {}", args.join(" "), e))?;

    if !output.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Paths that belong to the worker's own scope signal.
///
/// Ordinarily this is exactly the path list from `git status --porcelain`.
/// During an unresolved merge, though, Git stages every cleanly merged
/// incoming path in the index. Those paths belong to the branch being merged
/// *into* the worker, not to the worker's contribution; treating that index
/// residue as worker drift caused the cas-7a21 false merge block. In that
/// state, use the worker branch's committed range from the common merge base
/// to `HEAD` instead. The index is deliberately not consulted.
///
/// This is only a status/drift classifier. Operational safety checks that
/// decide whether to stash, rebase, or remove a worktree intentionally keep
/// reading the raw index, because an unfinished merge must never be treated as
/// safe for those destructive actions.
pub fn worker_scope_paths(
    path: &std::path::Path,
) -> std::result::Result<Vec<String>, String> {
    let merge_head_present = run_git(path, &["rev-parse", "--verify", "-q", "MERGE_HEAD"]).is_ok();
    if merge_head_present {
        let merge_base = run_git(path, &["merge-base", "HEAD", "MERGE_HEAD"])?;
        let range = format!("{merge_base}..HEAD");
        let diff = run_git(path, &["diff", "--name-only", &range])?;
        return Ok(diff
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(ToOwned::to_owned)
            .collect());
    }

    // `run_git` intentionally trims its text result for scalar Git replies.
    // Porcelain's leading space is itself a status column, so retain raw stdout
    // here rather than shifting an unstaged path one byte left.
    let output = cas_runtime::bounded_process::Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(path)
        .output()
        .map_err(|error| format!("git status --porcelain failed to start: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "git status --porcelain failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let status = String::from_utf8_lossy(&output.stdout);
    Ok(status
        .lines()
        .filter_map(|line| {
            // `git status --porcelain` has two state columns, one separator,
            // then the path. For a rename, retain the destination path.
            line.get(3..)
                .map(|path| path.rsplit(" -> ").next().unwrap_or(path).trim().to_owned())
        })
        .filter(|path| !path.is_empty())
        .collect())
}

/// Age since the most recently modified path in the worker's scope — the "is
/// this worktree actively being edited" signal (cas-f781 AC c, third
/// corroborating signal alongside pid liveness and transcript mtime). Normal
/// worktrees use `git status --porcelain`; while `MERGE_HEAD` exists the shared
/// probe uses the branch's merge-base..HEAD contribution paths, so staged
/// incoming merge files cannot masquerade as this worker's activity/drift.
/// `.git/objects` and `target/` churn constantly regardless of real edits and
/// are never considered.
///
/// cas-c655: also considers the current branch tip (`git log -1 --format=%ct`)
/// so a worker that just committed/pushed (clean tree, fresh HEAD) still
/// counts as active. Takes the freshest (minimum age) of dirty-file mtime
/// and HEAD commit age.
///
/// `None` when `clone_path` isn't a git worktree, git isn't on `PATH`, and
/// neither dirty files nor HEAD resolve — callers must treat `None` as
/// "no signal", never as "confirmed clean".
pub fn worktree_recent_edit_age(clone_path: &Path) -> Option<Duration> {
    let dirty = worktree_dirty_file_age(clone_path);
    let tip = worktree_branch_tip_age(clone_path);
    match (dirty, tip) {
        (Some(d), Some(t)) => Some(d.min(t)),
        (Some(d), None) => Some(d),
        (None, Some(t)) => Some(t),
        (None, None) => None,
    }
}

pub fn worktree_dirty_file_age(clone_path: &Path) -> Option<Duration> {
    let mut newest: Option<Duration> = None;
    for rel in worker_scope_paths(clone_path).ok()? {
        if let Some(age) = transcript_mtime_age(&clone_path.join(rel)) {
            newest = Some(newest.map_or(age, |cur: Duration| cur.min(age)));
        }
    }
    newest
}

/// Age of `HEAD` on the worktree's current branch (`git log -1 --format=%ct`).
/// Used so a just-committed clean tree still counts as active (cas-c655).
pub fn worktree_branch_tip_age(clone_path: &Path) -> Option<Duration> {
    let output = cas_runtime::bounded_process::Command::new("git")
        .arg("-C")
        .arg(clone_path)
        .arg("log")
        .arg("-1")
        .arg("--format=%ct")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let ts: u64 = String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .ok()?;
    let commit_time = SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(ts))?;
    SystemTime::now().duration_since(commit_time).ok()
}

#[cfg(test)]
mod tests;
