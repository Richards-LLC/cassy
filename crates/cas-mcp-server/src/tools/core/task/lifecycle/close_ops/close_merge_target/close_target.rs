//! The repository and branch a close is measured against.

use std::path::Path;

use cas_types::Task;

use crate::git_evidence::resolve_branch_sha;

/// Resolve the git repository that owns `cas_root` for close-time enforcement.
///
/// A Cassy root is conventionally `<repo>/.cas`, but custom state layouts may
/// place it more deeply inside the checkout. Walking ancestors keeps those
/// layouts bound to the owning repository while refusing roots that are not
/// contained in a git checkout at all. A `.git` file is accepted as well as a
/// directory so linked worktrees use the same path.
pub fn resolve_close_gate_repo_root(
    cas_root: &std::path::Path,
) -> Result<std::path::PathBuf, String> {
    use crate::bounded_process::Command;

    // Like Git's own discovery, never move up into a GIT_CEILING_DIRECTORIES
    // entry: a fixture beneath an unrelated checkout must not bind to it.
    let canonical = |path: &std::path::Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let ceilings: Vec<std::path::PathBuf> = std::env::var_os("GIT_CEILING_DIRECTORIES")
        .map(|value| std::env::split_paths(&value)
            .filter(|path| path.is_absolute())
            .map(|path| canonical(&path))
            .collect())
        .unwrap_or_default();
    for (index, ancestor) in cas_root.ancestors().enumerate() {
        if index > 0 && ceilings.contains(&canonical(ancestor)) {
            break;
        }
        if !ancestor.join(".git").exists() {
            continue;
        }
        let output = Command::new("git")
            .args(["rev-parse", "--show-toplevel"])
            .current_dir(ancestor)
            .output();
        match output {
            Ok(output) if output.status.success() => {
                let root = String::from_utf8_lossy(&output.stdout).trim().to_string();
                if !root.is_empty() {
                    return Ok(std::path::PathBuf::from(root));
                }
            }
            _ => continue,
        }
    }

    Err(crate::gates::tag("G-38", format!(
        "⚠️ CLOSE GATE GIT REPOSITORY ERROR\n\n\
         Cannot resolve a git repository containing Cassy root {}. Close-time \
         merge enforcement refuses to proceed because git state would be \
         unknowable. Start Cassy from a project checkout or configure CAS_ROOT \
         beneath the intended repository, then retry.",
        cas_root.display()
    )))
}

/// The default branch for close-time merge enforcement, refusing under G-38.
pub fn resolve_close_gate_default_branch(repo_path: &std::path::Path) -> Result<String, String> {
    crate::tools::core::task::repo_context::resolve_default_branch(repo_path).map_err(|reason| {
        crate::gates::tag("G-38", format!("⚠️ CLOSE GATE DEFAULT BRANCH ERROR\n\n{reason}"))
    })
}

/// cas-cf64: resolve the real integration target for a non-epic task with
/// no parent-epic branch recorded.
///
/// cas-4b3f's original fix for BUG-close-guard-nonepic-task-targets-main
/// skipped the merge-state gate ENTIRELY in this case (treating the target
/// as unset) rather than guess `"main"`. That over-corrected: a standalone
/// task that commits real code to `factory/<assignee>` and never merges it
/// now closed cleanly with no backstop at all. The right target isn't
/// "skip" or "main" — it's whatever this repo's actual configured/detected
/// trunk is, exactly what epic-branch creation and worker-spawn base
/// resolution already agree on (cas-b082):
///
/// 1. `[factory] epic_base_branch` from `.cas/config.toml`, if configured.
/// 2. Otherwise the shared close-gate default resolver (remote HEAD →
///    existing `main` → existing `master`), which fails closed rather than
///    guessing from current HEAD.
///
/// Genuine review/docs/zero-commit standalone tasks are unaffected: when
/// `factory/<assignee>` has no commits beyond whatever this resolves to,
/// `count_unmerged_factory_commits` still naturally returns 0 → Proceed.
pub fn resolve_standalone_merge_target(repo_path: &std::path::Path) -> Result<String, String> {
    match crate::config::Config::configured_epic_base_branch(repo_path) {
        Some(branch) => Ok(branch),
        None => resolve_close_gate_default_branch(repo_path),
    }
}

/// Resolve the task-owned WorkTarget used by close-time repository binding.
///
/// A child created before it was attached to an epic can retain the epic's
/// original WorkTarget (usually the repository trunk). Treat that exact
/// parent-default value as implicit epic scope, matching task creation and
/// worker-spawn normalization, so a late parent link cannot leave close
/// checking the stale trunk. A distinct task target remains explicit
/// supervisor authority and is never overwritten.
pub fn effective_close_work_target(
    task: &Task,
    parent_epic: Option<&Task>,
) -> Option<cas_types::WorkTarget> {
    // A parked delivery's target is a recorded proof boundary. Normalizing
    // it against a later epic lane would measure a different delivery.
    if task.deliverables.parked_branch.is_some()
        && let Some(target) = task.deliverables.work_target.as_ref()
        && !parent_epic.is_some_and(|epic| {
            epic.branch.as_deref() == Some(target.target_branch.as_str())
                && epic.deliverables.work_target.as_ref()
                    .is_some_and(|current| current.target_branch != target.target_branch)
        })
    {
        return Some(target.clone());
    }
    crate::tools::core::task::repo_context::effective_task_work_target(task, parent_epic)
}

/// cas-7efe: the single, authoritative parent-branch resolution policy for
/// every close-time gate in `cas_task_close` (merge gate, commit-claim
/// gate, additive-only gate, zero-commit gate, diff stat).
///
/// Before this fix, four of the five gates resolved the parent branch via
/// `task.worktree_id -> worktree_store.get(..).parent_branch`, falling back
/// to a hardcoded `.unwrap_or_else(|| "main".to_string())` whenever
/// `worktree_id` was unset (the common System-B factory-isolation case —
/// see `resolve_worker_worktree_path`) or the worktree-store lookup failed.
/// On an epic based on a non-`main` branch (e.g. `staging`), that silently
/// evaluated every downstream gate against the wrong branch:
///
/// - `check_zero_commit_close`'s cas-127f merge-satisfied path calls
///   `commit_is_merged_into_parent(anchor, "main")`. The anchor was merged
///   into the epic, not `main` -> `false` -> an ambiguous ZERO-COMMIT
///   rejection immediately after the supervisor did exactly what the prior
///   MERGE REQUIRED rejection demanded (the catch-22 documented in
///   BUG-zero-commit-close-gate-catch22.md).
/// - `get_worker_diff_stat(wt, "main")` diffs across the *entire*
///   staging/main divergence instead of the task's own contribution,
///   producing a ~110KB result that overflows the MCP tool-result token
///   limit (BUG-task-close-returns-110kb-diffstat-overflowing-token-limit.md).
///
/// Resolution order (first `Some` wins):
///
/// 1. `worktree_parent_branch` — the `WorktreeStore` row's recorded parent
///    for `task.worktree_id` (System A). Most specific when present: it's
///    the actual recorded parent of this task's own worktree.
/// 2. `epic_branch` — `task_store.get_parent_epic(task_id).branch`. Covers
///    System-B isolated workers (`spawn_workers isolate=true`), which are
///    the day-to-day factory path and almost never set `worktree_id`.
/// 3. `epic_work_target_branch` — the parent epic's durable WorkTarget when
///    no live legacy branch is recorded. This is the authoritative fallback
///    for legacy children and staging-first epics whose branch field is absent.
/// 4. [`resolve_standalone_merge_target`] — configured `epic_base_branch`,
///    falling back to git's own detected default branch. Used only when
///    neither tier above resolves (a standalone task with no parent epic).
///
/// Never a bare `"main"` literal: tier 3 is a real resolution (configured
/// value or git-detected default), not a guess, so this function always
/// returns a genuine answer rather than silently guessing.
pub fn resolve_close_parent_branch(
    worktree_parent_branch: Option<String>,
    epic_branch: Option<String>,
    epic_work_target_branch: Option<String>,
    repo_path: &std::path::Path,
) -> Result<String, String> {
    match worktree_parent_branch
        .or(epic_branch)
        .or(epic_work_target_branch)
    {
        Some(branch) => Ok(branch),
        None => resolve_standalone_merge_target(repo_path).map_err(|error| {
            format!(
                "close target could not be resolved: declare target_branch or attach an epic ({error})"
            )
        }),
    }
}

fn is_ancestor(repo: &Path, commit: &str, target: &str) -> bool {
    crate::bounded_process::Command::new("git")
        .args(["merge-base", "--is-ancestor", commit, target])
        .current_dir(repo)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// The target ref to classify a delivery against (cas-3760, GH #1066): the
/// fresher of the local branch and `origin/<target>`. A stale local target
/// puts the merge-base before commits the delivery already absorbed, so an
/// unrelated `.scss` change on the target counted as this task's and marked a
/// CI-only delivery user-facing. The close gate reads origin the same way
/// (`live_target_ref`); a local target ahead of origin (merged here, not yet
/// pushed) is kept, so neither side's newer history is lost.
pub fn freshest_target_ref(repo: &Path, target_branch: &str) -> String {
    let origin = format!("origin/{target_branch}");
    let Some(origin_sha) = resolve_branch_sha(repo, &origin) else {
        return target_branch.to_string();
    };
    match resolve_branch_sha(repo, target_branch) {
        Some(local_sha) if is_ancestor(repo, &origin_sha, &local_sha) => target_branch.to_string(),
        _ => origin,
    }
}

#[cfg(test)]
mod tests;
