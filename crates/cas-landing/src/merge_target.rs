//! The branch a task declares its delivery lands on, and whether only the lead
//! may merge there.

use std::path::Path;

/// Resolve the parent branch a System B worker's branch should merge into
/// (cas-0938, tightened cas-0b32, authorized cas-bd5f).
///
/// History:
/// - Pre-cas-0938: System-B always merged to trunk → silent wrong-target.
/// - cas-0938: when `task_id` is set, use the task's parent epic branch.
/// - Pre-cas-0b32 residual: **no `task_id` still fell through to trunk** with
///   reason "no task_id given". Live incident 2026-07-11: supervisor merged
///   `hv-director` to main while epic cas-0e22 was focused and the worker's
///   task belonged to that epic.
/// - Pre-cas-bd5f residual: explicit `task_id` resolved parent epic without
///   verifying the task belongs to the worker being merged — a caller could
///   pair worker A with task B and redirect A's branch into B's epic.
///
/// Resolution order (cas-0b32 + cas-bd5f + cas-b86e):
/// 1. Explicit `task_id` → **authorize worker ownership** (assignee/lease), then
///    task WorkTarget → recorded parent-epic branch → parent-epic WorkTarget.
///    Only a missing target falls back to trunk and requires `allow_trunk`.
/// 2. Else resolve the assignee's non-closed tasks. A unique epic target wins;
///    a unique standalone task may use trunk only with `allow_trunk`; mixed or
///    multiple task targets reject as ambiguous.
/// 3. Else trunk only when `allow_trunk` explicitly authorizes it.
/// 4. Else reject with remediation — **never** silent trunk default.
///
/// Session `focus_epic` is deliberately absent: it is a TUI attention hint,
/// not merge authority. Any closed parent epic is rejected before git mutation.
///
/// Always returns a human-readable reason on success.
pub struct ResolvedSystemBMergeTarget {
    pub branch: String,
    pub reason: String,
    pub trunk_fallback: bool,
    /// True only when `branch` is the parent epic's own delivery lane (its
    /// recorded branch or WorkTarget), never a task-declared target. Receipts
    /// may say "epic branch" only for these (cas-c85e).
    pub epic_lane: bool,
}

/// Resolve the declared delivery authority shared by worker spawn and
/// System-B merge. `epic.branch` is a live coordination lane only when it is
/// actually recorded; callers must not synthesize a title slug here because
/// MCP maintains WorkTargets, not that legacy field.
///
/// Precedence is deliberately identical to the spawn path:
/// task WorkTarget → recorded parent-epic branch → parent-epic WorkTarget.
pub fn declared_system_b_merge_target(
    task: &cas_types::Task,
    epic: Option<&cas_types::Task>,
    task_id: &str,
) -> Option<ResolvedSystemBMergeTarget> {
    let target = task
        .deliverables
        .work_target
        .as_ref()
        .filter(|target| !target.target_branch.trim().is_empty());
    // cas-d22d (GH #625): task creation historically stamped the repository's
    // default branch onto a child even when it was created under an epic. If
    // that target is exactly the parent epic's own default, it is implicit
    // epic scope rather than a deliberate task lane. The live epic branch
    // must therefore win for merge just as it does for task creation/spawn.
    let target_is_epic_default = epic.is_some_and(|epic| {
        cas_repo_facts::repo_context::default_child_work_target_from_epic(task, epic)
            .is_some()
    });
    if let Some(target) = target.filter(|_| !target_is_epic_default) {
        return Some(ResolvedSystemBMergeTarget {
            branch: target.target_branch.clone(),
            reason: format!(
                "task WorkTarget {} branch {} (task {task_id}; declared delivery authority)",
                target.repo_selector, target.target_branch
            ),
            trunk_fallback: false,
            epic_lane: false,
        });
    }

    let epic = epic?;
    if let Some(branch) = cas_repo_facts::repo_context::effective_epic_branch(epic)
        .filter(|_| epic.branch.as_deref().is_some_and(|branch| !branch.trim().is_empty()))
    {
        return Some(ResolvedSystemBMergeTarget {
            branch: branch.to_string(),
            reason: format!(
                "epic branch {branch} (task {task_id}'s parent epic {}; authorized delivery lane)",
                epic.id
            ),
            trunk_fallback: false,
            epic_lane: true,
        });
    }
    let target = epic
        .deliverables
        .work_target
        .as_ref()
        .filter(|target| !target.target_branch.trim().is_empty())?;
    let (reason, epic_lane) = if epic.is_tracking_only_epic() {
        (
            format!(
                "tracking-only parent epic {} WorkTarget {} branch {} (task {task_id}; delivers directly to target)",
                epic.id, target.repo_selector, target.target_branch
            ),
            false,
        )
    } else {
        (
            format!(
                "parent epic {} WorkTarget {} branch {} (task {task_id}; legacy epic.branch absent)",
                epic.id, target.repo_selector, target.target_branch
            ),
            true,
        )
    };
    Some(ResolvedSystemBMergeTarget {
        branch: target.target_branch.clone(),
        reason,
        trunk_fallback: false,
        epic_lane,
    })
}

/// cas-25ad: whether a merge into `branch` of the repository `git` operates on
/// is lead-only (G-177): the repository's default branch.
pub fn lead_only_branch(git: &crate::worktree::GitOperations, branch: &str) -> Result<bool, crate::worktree::GitError> {
    Ok(branch == git.default_branch()?)
}

/// cas-25ad: the branch `task`'s delivery merges into when that merge is
/// lead-only, resolved as `worktree_merge` resolves it: the declared target or
/// epic lane, else the trunk fallback, in the task's work repository.
pub fn lead_only_merge_target(
    cas_root: &Path,
    task_store: &dyn cas_store::TaskStore,
    task: &cas_types::Task,
) -> Option<String> {
    use cas_repo_facts::repo_context;
    let session = cas_root.parent().unwrap_or(cas_root).to_path_buf();
    let repo = match task.deliverables.work_target.as_ref() {
        Some(target) if !repo_context::repo_answers_to(&session, &target.repo_selector) => {
            repo_context::resolve_repo_context(cas_root, target).map_or(session, |context| context.repo_root)
        }
        _ => session,
    };
    let git = crate::worktree::GitOperations::new(repo.clone());
    let epic = match task.task_type {
        cas_types::TaskType::Epic => Some(task.clone()),
        _ => task_store.get_parent_epic(&task.id).ok()?,
    };
    let branch = declared_system_b_merge_target(task, epic.as_ref(), &task.id)
        .map(|target| target.branch)
        .or_else(|| crate::config::Config::configured_epic_base_branch(&repo))
        .or_else(|| git.default_branch().ok())?;
    let branch = crate::task_target::effective_epic_ref(cas_root, &branch);
    lead_only_branch(&git, &branch).ok()?.then_some(branch)
}

#[cfg(test)]
mod tests;
