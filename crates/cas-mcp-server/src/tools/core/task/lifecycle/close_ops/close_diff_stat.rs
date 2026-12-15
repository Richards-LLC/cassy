//! Close diff-stat rendering and target refs.
use super::*;

/// cas-e093: cap on the number of files listed in the close-time diff
/// stat. Even a legitimately huge task must not overflow the MCP
/// tool-result token limit — six closes in one session each spilled
/// ~110KB (BUG-task-close-returns-110kb-diffstat-overflowing-token-limit.md),
/// forcing an extra shell call every time just to confirm the close
/// (whose success line was buried at the top of the spill file) actually
/// landed.
pub(super) const DIFF_STAT_MAX_FILES: usize = 40;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TaskAttributedDiffStat {
    pub(super) stat: String,
    pub(super) target_ref: String,
    pub(super) basis: &'static str,
}

/// Prefer the remote-tracking integration target when it exists. Factory
/// worktrees do not advance their local target ref when a supervisor merges
/// elsewhere, so the bare ref is routinely stale at successful re-close.
pub(super) fn preferred_diff_target_ref(repo_path: &std::path::Path, parent_branch: &str) -> String {
    let origin_parent = format!("origin/{parent_branch}");
    if git_ref_exists(repo_path, &origin_parent) {
        origin_parent
    } else {
        parent_branch.to_string()
    }
}

pub(crate) fn preferred_diff_target_ref_for_delivery(
    repo_path: &std::path::Path,
    parent_branch: &str,
    delivery_mode: cas_types::DeliveryMode,
) -> String {
    if delivery_mode == cas_types::DeliveryMode::LocalMerge {
        parent_branch.to_string()
    } else {
        preferred_diff_target_ref(repo_path, parent_branch)
    }
}

/// Resolve the live target ref used by the pre-close context gate.
///
/// A worker checkout's local target branch can be stale after a supervisor
/// merges the delivery elsewhere. Prefer the refreshed remote-tracking ref
/// when it exists, while retaining a local-only fallback for repositories
/// without an origin ref (for example, an epic branch in a temporary fixture).
pub(super) fn preferred_live_target_ref(
    repo_path: &std::path::Path,
    parent_branch: &str,
) -> (String, &'static str) {
    let origin_parent = format!("origin/{parent_branch}");
    if git_ref_exists(repo_path, &origin_parent) {
        (origin_parent, "origin")
    } else {
        (parent_branch.to_string(), "local")
    }
}

pub(super) fn preferred_live_target_ref_for_delivery(
    repo_path: &std::path::Path,
    parent_branch: &str,
    delivery_mode: cas_types::DeliveryMode,
) -> (String, &'static str) {
    if delivery_mode == cas_types::DeliveryMode::LocalMerge {
        (parent_branch.to_string(), "local_merge")
    } else {
        preferred_live_target_ref(repo_path, parent_branch)
    }
}

/// The explicit ref keeps published epic proof independent of local branch
/// drift, while local_merge continues to use only the local integration tree.
pub(super) fn epic_live_branch_ref(
    repo: &std::path::Path,
    branch: &str,
    delivery_mode: cas_types::DeliveryMode,
) -> String {
    if delivery_mode != cas_types::DeliveryMode::LocalMerge
        && git_ref_exists(repo, &format!("refs/remotes/origin/{branch}"))
    {
        format!("refs/remotes/origin/{branch}")
    } else {
        format!("refs/heads/{branch}")
    }
}

/// A released epic may name the default-branch merge carrying its target tip.
/// The receipt must introduce the epic on the live default's first-parent
/// history: arbitrary commits, later merges and unpublished local merges cannot
/// authorize it. Return the immutable release commit for the review boundary.
pub(super) fn released_epic_merge_ref(
    repo: &std::path::Path,
    task: &Task,
    target_branch: &str,
    receipt: &str,
) -> Option<String> {
    if task.task_type != TaskType::Epic {
        return None;
    }
    let receipt = resolve_task_commit_receipt_sha(repo, receipt).ok()?;
    if git_commit_parent_count(repo, &receipt) < 2 {
        return None;
    }
    let epic_ref = epic_live_branch_ref(repo, target_branch, task.delivery_mode);
    let tip = resolve_branch_sha(repo, &epic_ref)?;
    if !git_commit_is_ancestor(repo, &tip, &receipt)
        || git_commit_is_ancestor(repo, &tip, &format!("{receipt}^1"))
    {
        return None;
    }
    let default = resolve_close_gate_default_branch(repo).ok()?;
    if task.delivery_mode != cas_types::DeliveryMode::LocalMerge {
        fetch_parent_branch_best_effort(repo, &default);
    }
    let default_ref = epic_live_branch_ref(repo, &default, task.delivery_mode);
    // The epic's ancestors cannot include its release merge. Excluding them
    // bounds the first-parent walk at the shared history instead of scanning
    // the repository back to its root on every close.
    let exclude_epic = format!("^{tip}");
    git_stdout_lines(repo, &["rev-list", "--first-parent", &default_ref, &exclude_epic])
        .ok()?
        .iter()
        .any(|commit| commit == &receipt)
        .then_some(receipt)
}

/// Resolve the code anchor for an Epic's declared pre-close hook when the
/// caller omits `commit_receipt`. Epic tasks do not have worker-owned
/// worktrees, so their own branch is the durable delivery boundary. Prefer
/// that branch tip when the live integration target contains it; otherwise
/// accept the target's first-parent merge commit whose second parent is the
/// epic tip. The latter keeps the hook executable when the target ref is the
/// only fresh view of a just-published merge.
pub(super) fn resolve_epic_close_anchor(
    repo_path: &std::path::Path,
    epic_branch: &str,
    target_branch: &str,
) -> Option<String> {
    if !is_safe_git_refname(epic_branch) || !is_safe_git_refname(target_branch) {
        return None;
    }
    let epic_ref = preferred_diff_target_ref(repo_path, epic_branch);
    let epic_tip = resolve_branch_sha(repo_path, &epic_ref)?;
    let target_ref = preferred_live_target_ref(repo_path, target_branch).0;
    if !git_ref_exists(repo_path, &target_ref) {
        return None;
    }
    if git_commit_is_ancestor(repo_path, &epic_tip, &target_ref) {
        return Some(epic_tip);
    }

    git_stdout_lines(
        repo_path,
        &["rev-list", "--first-parent", "--parents", &target_ref],
    )
    .ok()?
    .into_iter()
    .find_map(|line| {
        let commits = line.split_whitespace().collect::<Vec<_>>();
        (commits.len() >= 3 && commits[2] == epic_tip).then(|| commits[0].to_string())
    })
}

pub(super) fn render_close_diff_stat(
    repo_path: &std::path::Path,
    parent_branch: &str,
    window: Option<&TaskCommitReceiptWindow>,
    explicit_receipt: Option<&str>,
) -> String {
    // cas-0908: when an explicit commit_receipt is provided, use it to filter
    // and augment the identity's known_commits. This fixes the contaminated-
    // anchor bug where MERGE REQUIRED on a shared lane captures a sibling's
    // commit as the anchor. The receipt represents THIS task's delivery point;
    // any known_commit that is NOT an ancestor of (or equal to) the receipt is
    // contamination from a sibling's later work and must be excluded.
    //
    // The receipt also joins known_commits so that multi-commit tasks work
    // correctly: all commits attributable to this task (via task_id in message
    // OR via ancestry to the receipt) are included in the range.
    let augmented_window: Option<TaskCommitReceiptWindow>;
    let effective_window = if let (Some(window), Some(receipt)) = (window, explicit_receipt) {
        if let Ok(full_sha) = resolve_task_commit_receipt_sha(repo_path, receipt) {
            // Filter known_commits to only those that are ancestors of (or equal
            // to) the receipt. This removes sibling commits pushed after this
            // task's delivery.
            let filtered_commits: Vec<String> = window
                .identity
                .known_commits
                .iter()
                .chain(&window.identity.superseded_commits)
                .filter(|known| {
                    // Keep if it's the receipt itself or an ancestor of the receipt.
                    known.trim().eq_ignore_ascii_case(full_sha.trim())
                        || git_commit_is_ancestor(repo_path, known, &full_sha)
                })
                .cloned()
                .collect();
            // Add the receipt if not already present.
            let mut filtered_commits = filtered_commits;
            if !filtered_commits
                .iter()
                .any(|c| c.trim().eq_ignore_ascii_case(full_sha.trim()))
            {
                filtered_commits.push(full_sha);
            }
            augmented_window = Some(TaskCommitReceiptWindow {
                supervisor_override_reason: window.supervisor_override_reason.clone(),
                not_before: window.not_before,
                basis: "durable task commit identity across task lifetime",
                task_floor: window.task_floor,
                identity: TaskCommitIdentity {
                    superseded_commits: window.identity.superseded_commits.iter()
                        .filter(|sha| filtered_commits.contains(sha)).cloned().collect(),
                    approved_merge_parents: Vec::new(),
                    start_base: window.identity.start_base.clone(),
                    task_id: window.identity.task_id.clone(),
                    known_commits: filtered_commits,
                },
            });
            augmented_window.as_ref()
        } else {
            // Receipt resolution failed — use original window.
            Some(window)
        }
    } else {
        window
    };

    match effective_window.and_then(|window| {
        task_attribution::diff_stat(repo_path, parent_branch, window, explicit_receipt)
    }) {
        Some(measurement) if !measurement.stat.is_empty() => format!(
            "\n\n📊 Task-attributed committed diff stat (target {}; basis: {}):\n{}",
            measurement.target_ref, measurement.basis, measurement.stat
        ),
        Some(_) => String::new(),
        None => {
            // Attribution can be unknowable in legacy/corrupt Git state. If
            // branch context is still available, label it explicitly so it
            // cannot be mistaken for task authorship.
            let target_ref = preferred_diff_target_ref(repo_path, parent_branch);
            let stat = get_worker_diff_stat(repo_path, &target_ref);
            if stat.is_empty() {
                String::new()
            } else {
                format!(
                    "\n\n📊 Branch-wide committed context (vs {target_ref}; task attribution unavailable):\n{stat}"
                )
            }
        }
    }
}

/// Return a `git diff --stat` summary for commits on `HEAD` beyond
/// `parent_branch`, running inside `worker_worktree_path`.
///
/// Included verbatim in the `task.close` success message so supervisors
/// see the actual code delta without inspecting the worktree manually.
///
/// Returns an empty string on any git failure or when there are no commits
/// beyond the parent (an empty stat is the correct representation there).
///
/// cas-e093: bounded to [`DIFF_STAT_MAX_FILES`] files via git's own
/// `--stat-count`, so git does the truncation work rather than this
/// function reading an unbounded stat into memory first. When the diff is
/// wider than the cap, the truncated file list gets an explicit
/// "… and M more files" line (derived from git's own trailing "N files
/// changed" summary) in place of git's bare "..." marker.
pub(crate) fn get_worker_diff_stat(
    worker_worktree_path: &std::path::Path,
    parent_branch: &str,
) -> String {
    use crate::bounded_process::Command;

    let merge_base_out = Command::new("git")
        .args(["merge-base", "HEAD", parent_branch])
        .current_dir(worker_worktree_path)
        .output();
    let merge_base = match merge_base_out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        _ => return String::new(),
    };
    if merge_base.is_empty() {
        return String::new();
    }

    get_diff_stat_for_range(worker_worktree_path, &merge_base, "HEAD")
}

pub(super) fn get_diff_stat_for_range(repo_path: &std::path::Path, base: &str, tip: &str) -> String {
    use crate::bounded_process::Command;

    let stat_out = Command::new("git")
        .args([
            "diff",
            "--stat",
            &format!("--stat-count={DIFF_STAT_MAX_FILES}"),
            &format!("{base}..{tip}"),
        ])
        .current_dir(repo_path)
        .output();
    let raw = match stat_out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        _ => return String::new(),
    };
    cap_diff_stat_output(&raw, DIFF_STAT_MAX_FILES)
}

/// Post-process a `git diff --stat --stat-count=<max_files>` result.
///
/// When the true file count (parsed from git's own trailing "N files
/// changed" summary line) exceeds `max_files`, git has already truncated
/// the file listing and left a bare "..." marker line — replace that with
/// an explicit "… and M more files" count. Below the cap, or if the
/// summary line can't be parsed (unexpected git output shape), returns
/// `raw` unchanged.
pub(super) fn cap_diff_stat_output(raw: &str, max_files: usize) -> String {
    let lines: Vec<&str> = raw.lines().collect();
    let Some((summary_line, body_lines)) = lines.split_last() else {
        return raw.to_string();
    };
    let Some(total_files) = parse_files_changed(summary_line) else {
        return raw.to_string();
    };
    if total_files <= max_files {
        return raw.to_string();
    }
    let more = total_files - max_files;
    let body: Vec<&str> = body_lines
        .iter()
        .copied()
        .filter(|line| line.trim() != "...")
        .collect();
    format!(
        "{}\n … and {more} more files\n{summary_line}",
        body.join("\n")
    )
}

/// Parse the leading file count from a `git diff --stat` summary line,
/// e.g. " 1700 files changed, 42 insertions(+)" -> `Some(1700)`.
pub(super) fn parse_files_changed(summary_line: &str) -> Option<usize> {
    summary_line.trim().split_whitespace().next()?.parse().ok()
}
