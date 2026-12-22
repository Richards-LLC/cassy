//! System B merge authorization and target resolution: which worker, task and
//! factory worktree a merge names, and the branch it lands on.

use super::*;

pub(super) fn run_git(dir: &Path, args: &[&str]) -> Result<(), String> {
    let output = crate::bounded_process::Command::new("git").args(args).current_dir(dir).output()
        .map_err(|error| format!("git {}: {error}", args.join(" ")))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!("git {}: {}", args.join(" "), String::from_utf8_lossy(&output.stderr).trim()))
    }
}

/// A branch-only merge request can name its task through the canonical
/// `factory/<worker>-<task-id>` suffix: every `(worker, task ref)` split the
/// shared task-ref grammar accepts (cas-dc08; any task prefix, not only
/// `cas-`). The task row, assigned to that worker, still authorizes it.
pub(super) fn per_task_merge_identities(id: &str) -> impl Iterator<Item = (&str, &str)> {
    let token = id.strip_prefix("factory/").unwrap_or_default();
    token.match_indices('-').filter_map(move |(at, _)| {
        let worker = &token[..at];
        crate::factory_isolation::own_task_branch_task_id(worker, id).map(|task| (worker, task))
    })
}

/// Resolve whether an identity token (assignee field or agent id/name) belongs
/// to the System-B worker being merged (cas-bd5f).
pub(super) fn identity_belongs_to_worker(
    token: &str,
    worker: &str,
    agent_store: &dyn cas_store::AgentStore,
) -> bool {
    if worker_name_token_matches(token, worker) {
        return true;
    }
    // Assignee may be an agent id — resolve and match on name.
    if let Ok(agent) = agent_store.get(token) {
        return worker_name_token_matches(&agent.name, worker) || agent.id == worker;
    }
    // Or a name that maps to a registered agent whose id equals worker
    // (rare; worker is almost always a display name).
    if let Ok(agents) = agent_store.list(None) {
        return agents.iter().any(|a| {
            cas_types::task_assignee_matches(Some(token), &a.id, &a.name)
                && (worker_name_token_matches(&a.name, worker) || a.id == worker)
        });
    }
    false
}

/// Authorize that an explicit `task_id` belongs to the System-B worker whose
/// branch is being merged (cas-bd5f).
///
/// Pre-cas-bd5f gap: `resolve_system_b_merge_target` used the task's parent
/// epic whenever `task_id` was supplied, without checking that the task's
/// assignee / active lease matched the worktree worker. A caller could pair
/// worker A with task B and redirect A's branch into B's epic.
///
/// Binding rules:
/// 1. Active valid lease held by the worker → authorize (lease is authoritative).
/// 2. Else task.assignee matches the worker (name, factory/name, or agent id) → ok.
/// 3. Active valid lease held by a *different* agent → reject (incl. cross-session).
/// 4. Assignee set to a different worker → reject.
/// 5. No assignee and no matching valid lease → **conservative reject**.
///
/// Diagnostics are audit-ready: include worker, task id, and the mismatched
/// identity token.
pub(super) fn authorize_explicit_task_for_system_b_worker(
    task: &cas_types::Task,
    worker: &str,
    agent_store: &dyn cas_store::AgentStore,
) -> Result<(), McpError> {
    let task_id = task.id.as_str();

    // Active lease is authoritative when present and valid.
    let active_lease = match agent_store.get_lease(task_id) {
        Ok(lease) => lease.filter(|l| l.is_valid()),
        Err(e) => {
            return Err(McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!(
                    "Failed to read lease for task {task_id} while authorizing \
                     worktree_merge for worker {worker}: {e} — refusing (fail-closed)."
                )),
                data: None,
            });
        }
    };

    if let Some(lease) = active_lease.as_ref() {
        let holder_matches = identity_belongs_to_worker(&lease.agent_id, worker, agent_store);
        if !holder_matches {
            let holder_desc = agent_store
                .get(&lease.agent_id)
                .map(|a| {
                    format!(
                        "agent id={} name={} session={}",
                        a.id,
                        a.name,
                        a.factory_session.as_deref().unwrap_or("-")
                    )
                })
                .unwrap_or_else(|_| format!("agent id={}", lease.agent_id));
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(format!(
                    "worktree_merge authorization failed (cas-bd5f): task {task_id} has an \
                     active lease held by {holder_desc}, which does not match worker \
                     '{worker}'. Refusing to redirect worker '{worker}'s branch into a \
                     foreign task's epic.\n\n{}",
                    merge_target_remediation(worker)
                )),
                data: None,
            });
        }
        // Lease matches worker. If assignee is also set, it must not contradict.
        if let Some(ref assignee) = task.assignee {
            if !identity_belongs_to_worker(assignee, worker, agent_store) {
                return Err(McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(format!(
                        "worktree_merge authorization failed (cas-bd5f): task {task_id} \
                         lease matches worker '{worker}', but assignee '{assignee}' does \
                         not — refusing contradictory ownership.\n\n{}",
                        merge_target_remediation(worker)
                    )),
                    data: None,
                });
            }
        }
        return Ok(());
    }

    // No valid lease — require assignee match.
    match task.assignee.as_deref() {
        Some(assignee) if identity_belongs_to_worker(assignee, worker, agent_store) => Ok(()),
        Some(assignee) => Err(McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!(
                "worktree_merge authorization failed (cas-bd5f): task {task_id} is assigned \
                 to '{assignee}', not worker '{worker}'. Refusing to redirect worker \
                 '{worker}'s branch into a foreign task's epic.\n\n{}",
                merge_target_remediation(worker)
            )),
            data: None,
        }),
        None => Err(McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!(
                "worktree_merge authorization failed (cas-bd5f): task {task_id} has no \
                 assignee and no active lease belonging to worker '{worker}' — refusing \
                 (conservative rule). Assign the task to '{worker}' or claim a lease \
                 before merging with task_id=.\n\n{}",
                merge_target_remediation(worker)
            )),
            data: None,
        }),
    }
}

/// Path prefix match with canonicalize fallback (symlinks / relative forms).
pub(super) fn path_is_under(path: &Path, base: &Path) -> bool {
    if path.starts_with(base) {
        return true;
    }
    match (std::fs::canonicalize(path), std::fs::canonicalize(base)) {
        (Ok(p), Ok(b)) => p.starts_with(b),
        _ => false,
    }
}

fn paths_equal(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

/// Resolve the configured factory worktree base for this project.
///
/// Matches `spawn_workers isolate=true` / `WorktreeManager` resolution so
/// `worktree_list` does not hardcode `<cas_root>/worktrees` (cas-d1a0).
pub(super) fn resolve_factory_worktree_base(cas_root: &Path) -> PathBuf {
    use crate::config::Config;

    let Some(project_dir) = cas_root.parent() else {
        return cas_root.join("worktrees");
    };
    let config = Config::load(cas_root).unwrap_or_default();
    config.worktrees().resolve_base_path(project_dir)
}

/// Whether a live git worktree looks Cassy-managed (factory, epic, cas/*, or
/// under known Cassy worktree roots) and should appear in worktree_list even
/// without a WorktreeStore row (sibling/predecessor sessions).
pub(super) fn is_cas_pattern_worktree(
    path: &Path,
    branch: Option<&str>,
    cas_root: &Path,
    factory_base: &Path,
    repo_root: &Path,
) -> bool {
    // Main checkout is never listed as a managed worktree entry.
    if paths_equal(path, repo_root) {
        return false;
    }

    if path_is_under(path, factory_base) {
        return true;
    }
    // Default System B layout — still scanned when base_path is customized.
    if path_is_under(path, &cas_root.join("worktrees")) {
        return true;
    }
    // Claude Code agent isolation dirs (also swept by factory cleanup).
    if path_is_under(path, &repo_root.join(".claude").join("worktrees")) {
        return true;
    }

    if let Some(b) = branch {
        if b.starts_with("factory/") || b.starts_with("epic/") || b.starts_with("cas/") {
            return true;
        }
    }

    false
}

pub(super) fn is_factory_style_worktree(
    path: &Path,
    branch: &str,
    cas_root: &Path,
    factory_base: &Path,
) -> bool {
    branch.starts_with("factory/")
        || path_is_under(path, factory_base)
        || path_is_under(path, &cas_root.join("worktrees"))
}

/// Reconcile live git worktrees that match Cassy patterns but are missing from
/// the SQLite WorktreeStore (System B never registers; System A rows are
/// project-scoped but may be absent for sibling-session worktrees).
///
/// Returns transient `Worktree` rows with `git:` id prefix for display.
pub(super) fn collect_untracked_git_worktrees(
    cas_root: &Path,
    factory_base: &Path,
    tracked_branches: &HashSet<String>,
    tracked_paths: &HashSet<PathBuf>,
) -> Vec<crate::types::Worktree> {
    use crate::types::Worktree;
    use crate::worktree::GitOperations;

    let mut out = Vec::new();
    let Some(project_dir) = cas_root.parent() else {
        return out;
    };
    let Ok(repo_root) = GitOperations::detect_repo_root(project_dir) else {
        return out;
    };
    let git_ops = GitOperations::new(repo_root.clone());
    let Ok(git_worktrees) = git_ops.list_worktrees() else {
        return out;
    };

    for git_wt in git_worktrees {
        if !is_cas_pattern_worktree(
            &git_wt.path,
            git_wt.branch.as_deref(),
            cas_root,
            factory_base,
            &repo_root,
        ) {
            continue;
        }

        let branch = git_wt.branch.clone().unwrap_or_default();
        if !branch.is_empty() && tracked_branches.contains(&branch) {
            continue;
        }
        if tracked_paths.iter().any(|p| paths_equal(p, &git_wt.path)) {
            continue;
        }

        let id_key = if !branch.is_empty() {
            branch.clone()
        } else {
            git_wt.path.display().to_string()
        };
        let display_branch = if branch.is_empty() {
            "(detached)".to_string()
        } else {
            branch
        };

        out.push(Worktree::new(
            format!("git:{id_key}"),
            display_branch,
            "unknown".to_string(),
            git_wt.path,
        ));
    }

    out
}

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
    pub(super) reason: String,
    pub trunk_fallback: bool,
    /// True only when `branch` is the parent epic's own delivery lane (its
    /// recorded branch or WorkTarget), never a task-declared target. Receipts
    /// may say "epic branch" only for these (cas-c85e).
    pub(super) epic_lane: bool,
}

/// Resolve the declared delivery authority shared by worker spawn and
/// System-B merge. `epic.branch` is a live coordination lane only when it is
/// actually recorded; callers must not synthesize a title slug here because
/// MCP maintains WorkTargets, not that legacy field.
///
/// Precedence is deliberately identical to the spawn path:
/// task WorkTarget → recorded parent-epic branch → parent-epic WorkTarget.
pub(super) fn declared_system_b_merge_target(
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
        crate::tools::core::task::repo_context::default_child_work_target_from_epic(task, epic)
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
    if let Some(branch) = crate::tools::core::task::repo_context::effective_epic_branch(epic)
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
    Some(ResolvedSystemBMergeTarget {
        branch: target.target_branch.clone(),
        reason: format!(
            "parent epic {} WorkTarget {} branch {} (task {task_id}; legacy epic.branch absent)",
            epic.id, target.repo_selector, target.target_branch
        ),
        trunk_fallback: false,
        epic_lane: true,
    })
}

/// cas-c85e (GH #997): the live delivery lane of `epic` when a declared task
/// target resolved to `trunk` instead of it, in the same repository.
///
/// A child that sits under an epic with its own lane but still declares trunk
/// is almost always a stale target (the task was created standalone and later
/// moved into the epic). Merging it would bypass the epic's PR/CI gate and
/// push straight to production, so callers must refuse unless `allow_trunk`
/// explicitly authorizes that exact destination. A declared non-trunk lane
/// (release, staging, another epic) stays authoritative, and a child bound to
/// a different repository is exempt because the epic lane does not exist there.
fn epic_lane_bypassed_by_trunk_target(
    task: &cas_types::Task,
    epic: &cas_types::Task,
    resolved_branch: &str,
    trunk: &str,
) -> Option<String> {
    if task.id == epic.id || resolved_branch != trunk {
        return None;
    }
    let task_repo = task
        .deliverables
        .work_target
        .as_ref()
        .map(|target| target.repo_selector.as_str());
    let epic_repo = epic
        .deliverables
        .work_target
        .as_ref()
        .map(|target| target.repo_selector.as_str());
    if let (Some(task_repo), Some(epic_repo)) = (task_repo, epic_repo) {
        if task_repo != epic_repo {
            return None;
        }
    }
    let lane = crate::tools::core::task::repo_context::effective_epic_branch(epic)?;
    (lane != resolved_branch).then(|| lane.to_string())
}

// gate-audit[allow_trunk]: bypass G-140 Explicitly permits the otherwise-refused trunk fallback.
// gate-audit[epic_lane_bypassed_by_trunk_target]: selector Detects a trunk pin that would skip the epic lane.
// gate-audit[accepted_by]: worktree_merge_attempt
pub(super) fn effective_task_merge_target(
    task: &cas_types::Task,
    epic: Option<&cas_types::Task>,
    assignee: &str,
    source_authorization: &str,
    allow_trunk: bool,
    trunk: impl FnOnce() -> String,
    worktree_parent: Option<String>,
) -> Result<ResolvedSystemBMergeTarget, McpError> {
    let task_id = &task.id;
    if let Some(epic) = epic {
        if epic.is_terminal() {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(format!(
                    "task {task_id}'s parent epic {} is Closed — refusing to advance \
                     a branch after the epic's close receipt.\n\n{}",
                    epic.id,
                    merge_target_remediation(assignee)
                )),
                data: None,
            });
        }
    }
    if let Some(mut target) = declared_system_b_merge_target(task, epic, task_id) {
        if let Some(epic) = epic {
            let trunk = trunk();
            if let Some(lane) =
                epic_lane_bypassed_by_trunk_target(task, epic, &target.branch, &trunk)
            {
                // cas-7305: `task update target_branch=<trunk>` pins the
                // target, so it is the supervisor's choice, not a stale
                // standalone default. The merge still reports its trunk push.
                let explicit = task.deliverables.work_target_pinned;
                if !allow_trunk && !explicit {
                    return Err(McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from(crate::gates::tag("G-140",format!(
                            "task {task_id} belongs to epic {} (delivery lane {lane}) but its \
                             WorkTarget resolves to trunk {trunk} — refusing to bypass the \
                             epic lane (would merge to: {trunk}). Re-target the task to the \
                             epic (task update target_branch={lane}), retarget it to trunk \
                             explicitly (task update target_branch={trunk}), or pass \
                             allow_trunk=true only if {trunk} is truly intended.\n\n{}",
                            epic.id,
                            merge_target_remediation(assignee)
                        ))),
                        data: None,
                    });
                }
                let authorization = if allow_trunk {
                    "explicit allow_trunk=true"
                } else {
                    "explicit task retarget to trunk"
                };
                return Ok(ResolvedSystemBMergeTarget {
                    branch: trunk.clone(),
                    reason: format!(
                        "trunk {trunk} ({authorization}; task {task_id} WorkTarget \
                         pins trunk although parent epic {} delivers on {lane}; {source_authorization})",
                        epic.id
                    ),
                    trunk_fallback: true,
                    epic_lane: false,
                });
            }
        }
        target.reason.push_str(&format!("; {source_authorization}"));
        return Ok(target);
    }

    if let Some(branch) = worktree_parent {
        return Ok(ResolvedSystemBMergeTarget {
            branch, reason: "recorded worktree parent".into(), trunk_fallback: false, epic_lane: false,
        });
    }
    let trunk = trunk();
    if allow_trunk {
        return Ok(ResolvedSystemBMergeTarget {
            branch: trunk.clone(),
            reason: format!(
                "trunk {trunk} (explicit allow_trunk=true; task {task_id} has no declared target; \
                 {source_authorization})"
            ),
            trunk_fallback: true,
            epic_lane: false,
        });
    }
    Err(McpError {
        code: ErrorCode::INVALID_PARAMS,
        message: Cow::from(crate::gates::tag("G-140",format!(
            "task {task_id} has no declared merge target — refusing trunk \
             fallback (would merge to: {trunk}). Pass allow_trunk=true only if \
             that exact destination is intended.\n\n{}",
            merge_target_remediation(assignee)
        ))),
        data: None,
    })
}

// gate[G-140 merge-admission integrity]: Explicit authorization for trunk fallback
// gate-audit[allow_trunk]: bypass G-140 Explicitly permits the otherwise-refused trunk fallback.
// gate-audit[epic_lane_bypassed_by_trunk_target]: selector Detects a trunk-pinned child; permission remains controlled by allow_trunk.
// gate-audit[accepted_by]: worktree_merge_attempt
pub fn resolve_system_b_merge_target(
    task_store: &dyn cas_store::TaskStore,
    agent_store: &dyn cas_store::AgentStore,
    task_id: Option<&str>,
    assignee: &str,
    parked_origin: Option<&RemoteMergeSource>,
    allow_trunk: bool,
    trunk: impl FnOnce() -> String,
) -> Result<ResolvedSystemBMergeTarget, McpError> {
    if let Some(task_id) = task_id {
        let task = task_store.get(task_id).map_err(|e| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!(
                "task_id {task_id} not found — refusing to guess a merge target: {e}"
            )),
            data: None,
        })?;
        let source_authorization = if let Some(source) = parked_origin {
            if recorded_pushed_source(&task) != Some((source.branch.as_str(), source.anchor.as_str()))
                || !parked_recovery_allowed(&task, agent_store)?
            {
                return Err(CasCore::error(ErrorCode::INVALID_PARAMS, crate::gates::tag(
                    "G-59", format!("The parked delivery for task {task_id} changed during merge preparation"),
                )));
            }
            "authorized by the parked branch and anchor".to_string()
        } else {
            authorize_explicit_task_for_system_b_worker(&task, assignee, agent_store)?;
            format!("authorized for worker {assignee}")
        };
        let epic = if task.task_type == cas_types::TaskType::Epic {
            Some(task.clone())
        } else {
            task_store.get_parent_epic(task_id).map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!(
                    "Failed to resolve parent epic for task {task_id}: {e}"
                )),
                data: None,
            })?
        };
        return effective_task_merge_target(
            &task, epic.as_ref(), assignee, &source_authorization, allow_trunk, trunk, None,
        );
    }

    // No task_id: infer only from current assignee tasks. Session focus is a
    // display concern and must never redirect code (cas-b86e).
    let all_tasks = task_store.list(None).map_err(|e| McpError {
        code: ErrorCode::INTERNAL_ERROR,
        message: Cow::from(format!("Failed to list tasks for merge target: {e}")),
        data: None,
    })?;

    let trunk = trunk();
    let mut assignee_epic_branches: Vec<(String, String, String)> = Vec::new(); // epic, branch, task
    // cas-c85e: epic children whose declared target is trunk, not the epic lane.
    // task, epic, lane, and whether a supervisor explicitly retargeted it (cas-7305)
    let mut trunk_pinned_children: Vec<(String, String, String, bool)> = Vec::new();
    // Branches reached through an epic's own lane; only these may be receipted
    // as "epic branch" (cas-c85e).
    let mut epic_lane_branches: std::collections::BTreeSet<String> =
        std::collections::BTreeSet::new();
    let mut standalone_tasks: Vec<String> = Vec::new();
    let mut branchless_parent_epics: Vec<String> = Vec::new();
    let mut closed_parent_epics: Vec<(String, String)> = Vec::new(); // task, epic
    for task in &all_tasks {
        if !task.assignee.as_deref().is_some_and(|task_assignee| {
            identity_belongs_to_worker(task_assignee, assignee, agent_store)
        }) {
            continue;
        }
        if !assignee_task_is_merge_relevant(task.status) {
            continue;
        }
        // P2: surface get_parent_epic errors; reject branchless parents —
        // never silently fall through to trunk/focus (cas-0b32 review).
        let parent = if task.task_type == cas_types::TaskType::Epic {
            Ok(Some(task.clone()))
        } else {
            task_store.get_parent_epic(&task.id)
        };
        match parent {
            Ok(Some(epic)) => {
                if epic.is_terminal() {
                    closed_parent_epics.push((task.id.clone(), epic.id.clone()));
                    continue;
                }
                if let Some(target) = declared_system_b_merge_target(task, Some(&epic), &task.id) {
                    let branch = target.branch;
                    if let Some(lane) =
                        epic_lane_bypassed_by_trunk_target(task, &epic, &branch, &trunk)
                    {
                        trunk_pinned_children.push((
                            task.id.clone(), epic.id.clone(), lane, task.deliverables.work_target_pinned,
                        ));
                    }
                    if target.epic_lane {
                        epic_lane_branches.insert(branch.clone());
                    }
                    if !assignee_epic_branches.iter().any(|(id, b, task_id)| {
                        id == &epic.id && b == &branch && task_id == &task.id
                    }) {
                        assignee_epic_branches.push((epic.id.clone(), branch, task.id.clone()));
                    }
                } else if !branchless_parent_epics.contains(&epic.id) {
                    branchless_parent_epics.push(epic.id.clone());
                }
            }
            Ok(None) => {
                // A standalone task has no parent against which its target
                // could be an implicit epic default, so its declared target
                // remains authoritative.
                if let Some(target) = declared_system_b_merge_target(task, None, &task.id) {
                    assignee_epic_branches.push((
                        "task WorkTarget".to_string(),
                        target.branch,
                        task.id.clone(),
                    ));
                } else {
                    standalone_tasks.push(task.id.clone());
                }
            }
            Err(e) => {
                return Err(McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!(
                        "Failed to resolve parent epic for assignee {assignee}'s task {}: {e}\n\n{}",
                        task.id,
                        merge_target_remediation(assignee)
                    )),
                    data: None,
                });
            }
        }
    }

    if !closed_parent_epics.is_empty() {
        let targets = closed_parent_epics
            .iter()
            .map(|(task, epic)| format!("task {task}→epic {epic}"))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!(
                "assignee {assignee} has merge-relevant task(s) whose parent epic is Closed \
                 ({targets}) — refusing to advance a branch after an epic close receipt.\n\n{}",
                merge_target_remediation(assignee)
            )),
            data: None,
        });
    }

    // Any branchless active parent is a hard reject — even when another
    // parent has a branch (mixed case must not silently pick the branchful
    // one; cas-0b32 second-review residual AC).
    if !branchless_parent_epics.is_empty() {
        let branchful = if assignee_epic_branches.is_empty() {
            String::new()
        } else {
            format!(
                " Also has branchful parent(s): {}.",
                assignee_epic_branches
                    .iter()
                    .map(|(id, b, task)| format!("task {task}→{id}→{b}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        return Err(McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!(
                "assignee {assignee} has active parent epic(s) without a branch field ({}) — \
                 set epic.branch (or pass task_id= for a branchful epic) before \
                 worktree_merge.{branchful}\n\n{}",
                branchless_parent_epics.join(", "),
                merge_target_remediation(assignee)
            )),
            data: None,
        });
    }

    // cas-c85e (GH #997): an epic child that still declares trunk would
    // bypass its epic's lane (and its PR/CI gate). Never take that silently.
    // cas-7305: a supervisor's explicit retarget to trunk is not stale.
    if trunk_pinned_children.iter().any(|(_, _, _, explicit)| !explicit) && !allow_trunk {
        let list = trunk_pinned_children
            .iter()
            .filter(|(_, _, _, explicit)| !explicit)
            .map(|(task, epic, lane, _)| format!("task {task}→epic {epic} lane {lane}"))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(crate::gates::tag("G-140",format!(
                "assignee {assignee} has epic task(s) whose WorkTarget resolves to trunk \
                 {trunk} instead of the epic lane ({list}) — refusing to bypass the epic \
                 lane (would merge to: {trunk}). Re-target the task to its epic lane, or \
                 pass task_id= with allow_trunk=true only if {trunk} is truly intended.\n\n{}",
                merge_target_remediation(assignee)
            ))),
            data: None,
        });
    }

    // Dedup by branch name for uniqueness checks.
    let unique_branches: Vec<String> = {
        let mut seen = std::collections::BTreeSet::new();
        assignee_epic_branches
            .iter()
            .filter_map(|(_, b, _)| seen.insert(b.clone()).then(|| b.clone()))
            .collect()
    };

    if unique_branches.len() == 1 && standalone_tasks.is_empty() {
        let branch = unique_branches[0].clone();
        let epic_id = assignee_epic_branches
            .iter()
            .find(|(_, b, _)| b == &branch)
            .map(|(id, _, _)| id.as_str())
            .unwrap_or("?");
        let task_ids = assignee_epic_branches
            .iter()
            .filter(|(_, b, _)| b == &branch)
            .map(|(_, _, task)| task.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        // cas-c85e: name the destination for what it is. Trunk is never an
        // "epic branch", and a task-declared lane is a task WorkTarget.
        let pinned = trunk_pinned_children
            .iter()
            .filter(|(task, _, _, _)| task_ids.split(", ").any(|id| id == task))
            .map(|(task, epic, lane, explicit)| format!(
                "task {task}→epic {epic} lane {lane}{}",
                if *explicit { " (explicit task retarget)" } else { "" }
            ))
            .collect::<Vec<_>>();
        let (reason, trunk_fallback) = if branch == trunk && !pinned.is_empty() {
            (
                format!(
                    "trunk {trunk} ({}; assignee {assignee}'s current \
                     task(s) [{task_ids}] pin trunk although their parent epic delivers on its \
                     own lane ({}); no task_id given)",
                    if allow_trunk { "explicit allow_trunk=true" } else { "explicit task retarget to trunk" },
                    pinned.join(", ")
                ),
                true,
            )
        } else if branch == trunk {
            (
                format!(
                    "trunk {trunk} (declared target of assignee {assignee}'s current task(s) \
                     [{task_ids}] via {epic_id}; no task_id given)"
                ),
                false,
            )
        } else if epic_lane_branches.contains(&branch) {
            (
                format!(
                    "epic branch {branch} (assignee {assignee}'s current task(s) [{task_ids}] \
                     resolve through parent epic {epic_id}; no task_id given)"
                ),
                false,
            )
        } else {
            (
                format!(
                    "task WorkTarget branch {branch} (assignee {assignee}'s current task(s) \
                     [{task_ids}] declare it; no task_id given)"
                ),
                false,
            )
        };
        return Ok(ResolvedSystemBMergeTarget {
            branch: branch.clone(),
            reason,
            trunk_fallback,
            epic_lane: false,
        });
    }

    if unique_branches.len() > 1
        || (!unique_branches.is_empty() && !standalone_tasks.is_empty())
        || standalone_tasks.len() > 1
    {
        let list = assignee_epic_branches
            .iter()
            .map(|(id, b, task)| format!("task {task}→{id}→{b}"))
            .chain(
                standalone_tasks
                    .iter()
                    .map(|task| format!("task {task}→trunk")),
            )
            .collect::<Vec<_>>()
            .join(", ");
        return Err(McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!(
                "ambiguous merge target for assignee {assignee}: multiple current task targets \
                 ({list}). Pass task_id= to disambiguate.\n\n{}",
                merge_target_remediation(assignee)
            )),
            data: None,
        });
    }

    if allow_trunk {
        let task_context = standalone_tasks
            .first()
            .map(|task| format!("assignee {assignee}'s current standalone task {task}"))
            .unwrap_or_else(|| format!("no current task binding for assignee {assignee}"));
        return Ok(ResolvedSystemBMergeTarget {
            branch: trunk.clone(),
            reason: format!(
                "trunk {trunk} (explicit allow_trunk=true; {task_context}; no task_id and \
                 no assignee epic binding; session focus is not merge authority)"
            ),
            trunk_fallback: true,
            epic_lane: false,
        });
    }

    Err(McpError {
        code: ErrorCode::INVALID_PARAMS,
        message: Cow::from(crate::gates::tag("G-140",format!(
            "no declared merge target for worktree assignee {assignee}: no task_id or \
             assignee epic binding. The fallback would merge to: {trunk}; allow_trunk \
             was not set, so Cassy is refusing (cas-0b32/cas-b86e). Session focus is not \
             merge authority.\n\n{}",
            merge_target_remediation(assignee)
        ))),
        data: None,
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
    use crate::tools::core::task::repo_context;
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
    let branch = repo_context::effective_epic_ref(cas_root, &branch);
    lead_only_branch(&git, &branch).ok()?.then_some(branch)
}
