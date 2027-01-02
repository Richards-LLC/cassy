use super::*;

/// Resolve the branch a dynamically-spawned worker should be cut from: the active epic branch when
/// pinned, else the configured epic base (`.cas/config.toml` `[factory] epic_base_branch`), else
/// the repo's detected default branch.
pub(super) fn worker_base_for_spawn(
    epic_branch: Option<&str>,
    manager: &WorktreeManager,
) -> Result<String, crate::worktree::GitError> {
    epic_branch
        .map(ToOwned::to_owned)
        .or_else(|| Config::configured_epic_base_branch(manager.repo_root()))
        .map_or_else(|| manager.git().default_branch(), Ok)
}

/// cas-d897 (GH #146): what the task store could tell us about the base for a
/// spawn that named a task.
///
/// The distinction that matters is between "this task provably has no epic"
/// (→ trunk, never the operator's pinned focus) and "we could not find out"
/// (→ keep the legacy focus fallback). Collapsing both into `None` is what
/// let an epic-less task get cut from a stale focus branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskBase {
    /// The task resolved to an epic (possibly one whose branch is missing).
    Epic(TaskEpicBase),
    /// The task exists and provably belongs to no epic.
    NoEpic {
        task_id: String,
        work_target: Option<SpawnWorkTarget>,
    },
    /// No task named, or the store could not answer (missing task, store
    /// error). Legacy focus-based behaviour applies.
    Unresolved,
}

impl TaskBase {
    /// The resolved epic, when there is one.
    pub fn epic(&self) -> Option<&TaskEpicBase> {
        match self {
            TaskBase::Epic(epic) => Some(epic),
            _ => None,
        }
    }

    /// The declared WorkTarget for this task, or (when the task has none) its
    /// owning epic. This is the same explicit authority the System-B merge
    /// path honors for a directly targeted task.
    pub fn work_target(&self) -> Option<&SpawnWorkTarget> {
        match self {
            TaskBase::Epic(epic) => epic.work_target.as_ref(),
            TaskBase::NoEpic { work_target, .. } => work_target.as_ref(),
            TaskBase::Unresolved => None,
        }
    }

    /// The declared integration branch, when a WorkTarget exists.
    pub fn target_branch(&self) -> Option<&str> {
        self.work_target()
            .map(|target| target.target_branch.as_str())
            .map(str::trim)
            .filter(|branch| !branch.is_empty())
    }
}

/// cas-7587 (GH #122): where a worker's spawn base came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpawnBaseSource {
    /// The task (or its owning epic) declared the integration branch to use.
    WorkTarget {
        task_id: String,
        owner: WorkTargetOwner,
    },
    /// Base is the branch of the epic that owns the pre-assigned task.
    /// This outranks the pinned focus — the task, not the operator's last
    /// `focus_epic`, decides which history the worker needs.
    TaskEpic { task_id: String, epic_id: String },
    /// cas-d897 (GH #146): the spawn named a task that belongs to no epic, so
    /// the base is trunk. The pinned focus is deliberately *not* used: an
    /// epic-less task has no business inheriting an unrelated epic's history.
    TaskWithoutEpic { task_id: String },
    /// No task context (or the task's epic has no branch on disk): the
    /// session's pinned epic focus.
    PinnedFocus,
    /// Neither task epic nor focus: configured trunk / detected default.
    Trunk,
}

/// cas-7587 (GH #122): resolve the branch a spawning worker must be cut from.
///
/// ROOT CAUSE this fixes: `prepare_worker_spawn` resolved the base purely from
/// `self.epic_branch` (the session's *pinned focus*), while `spawn_workers`
/// carried a `task_id` that could belong to a completely different epic. With
/// focus pinned to epic A, `spawn_workers task_id=<task of epic B>` cut the
/// worktree from epic A's branch even though epic B's branch existed — the
/// worker then built on history its task had nothing to do with (observed
/// twice on 2026-08-06, in both directions).
///
/// cas-d897 (GH #146) extends it: a spawn that names a task with *no* epic
/// must fall through to trunk, not to the pinned focus. Observed 2026-08-07 —
/// an epic-less task's worktree was cut from the pinned epic's branch, 71
/// commits behind trunk.
///
/// Precedence, highest first:
///   1. the task's declared WorkTarget;
///   2. the task epic's recorded live branch;
///   3. the task epic's declared WorkTarget;
///   4. trunk, when the spawn names a task that provably belongs to no epic
///      (cas-d897 / GH #146);
///   5. the pinned epic focus (taskless spawns, tasks the store could not
///      resolve, and tasks whose epic has no branch yet — falling back to
///      focus there preserves pre-fix behavior rather than silently dropping
///      a worker onto trunk);
///   6. configured trunk / detected default branch.
///
/// Pure so the precedence itself is unit-testable without a factory app.
pub fn resolve_spawn_base(
    task_base: &TaskBase,
    focused_epic_branch: Option<&str>,
    trunk: &str,
) -> (String, SpawnBaseSource) {
    if let Some(target) = task_base
        .work_target()
        .filter(|target| matches!(target.owner, WorkTargetOwner::Task))
    {
        return (
            target.target_branch.clone(),
            SpawnBaseSource::WorkTarget {
                task_id: target.task_id.clone(),
                owner: target.owner.clone(),
            },
        );
    }
    // A live epic branch carries its children's sibling integration history.
    // An epic-owned WorkTarget is its final delivery destination, not a reason
    // to discard that branch while it exists.
    if let Some(task_epic) = task_base
        .epic()
        .filter(|t| t.branch_exists && !t.branch_is_title_slug_fallback)
    {
        return (
            task_epic.branch.clone(),
            SpawnBaseSource::TaskEpic {
                task_id: task_epic.task_id.clone(),
                epic_id: task_epic.epic_id.clone(),
            },
        );
    }
    if let Some(target) = task_base.work_target() {
        return (
            target.target_branch.clone(),
            SpawnBaseSource::WorkTarget {
                task_id: target.task_id.clone(),
                owner: target.owner.clone(),
            },
        );
    }
    if let TaskBase::NoEpic { task_id, .. } = task_base {
        return (
            trunk.to_string(),
            SpawnBaseSource::TaskWithoutEpic {
                task_id: task_id.clone(),
            },
        );
    }
    match focused_epic_branch {
        Some(branch) => (branch.to_string(), SpawnBaseSource::PinnedFocus),
        None => (trunk.to_string(), SpawnBaseSource::Trunk),
    }
}

/// cas-7587 (GH #122): one line naming the resolved base *and why it won*, so
/// a supervisor reading spawn output never has to guess which epic's history a
/// worker actually got. When the task's epic differs from the pinned focus the
/// divergence is spelled out explicitly — that silent divergence was the bug.
pub fn spawn_base_provenance_notice(
    base: &str,
    source: &SpawnBaseSource,
    focused_epic_branch: Option<&str>,
) -> String {
    match source {
        SpawnBaseSource::WorkTarget { task_id, owner } => {
            let authority = match owner {
                WorkTargetOwner::Task => format!("task {task_id}'s WorkTarget"),
                WorkTargetOwner::Epic { epic_id } => {
                    format!("parent epic {epic_id}'s WorkTarget for task {task_id}")
                }
            };
            let mut line = format!(
                "SPAWN BASE: '{base}' — {authority}; declared delivery branch wins over ambient trunk and pinned focus."
            );
            if let Some(focus) = focused_epic_branch.filter(|focus| *focus != base) {
                line.push_str(&format!(
                    " NOTE: pinned focus branch '{focus}' was not used because the declared WorkTarget is authoritative."
                ));
            }
            line
        }
        SpawnBaseSource::TaskEpic { task_id, epic_id } => {
            let mut line = format!(
                "SPAWN BASE: '{base}' — branch of epic {epic_id}, which owns pre-assigned task {task_id}."
            );
            match focused_epic_branch {
                Some(focus) if focus != base => {
                    line.push_str(&format!(
                        " NOTE: this differs from the pinned focus branch '{focus}'; the task's \
                         epic wins so the worker starts on the history its task belongs to."
                    ));
                }
                Some(_) => line.push_str(" (Same branch as the pinned epic focus.)"),
                None => line.push_str(" (No epic focus pinned.)"),
            }
            line
        }
        SpawnBaseSource::TaskWithoutEpic { task_id } => {
            let mut line = format!(
                "SPAWN BASE: '{base}' — integration trunk fallback: pre-assigned task {task_id} \
                 has no WorkTarget and belongs to no epic, so there is no declared delivery or \
                 epic history to inherit."
            );
            match focused_epic_branch {
                Some(focus) if focus != base => {
                    line.push_str(&format!(
                        " NOTE: the pinned focus branch '{focus}' was deliberately NOT used \
                         (cas-d897 / GH #146) — an epic-less task must not inherit an unrelated \
                         epic's history."
                    ));
                }
                _ => {}
            }
            line
        }
        SpawnBaseSource::PinnedFocus => {
            format!("SPAWN BASE: '{base}' — pinned epic focus (no task epic branch to prefer).")
        }
        SpawnBaseSource::Trunk => {
            format!("SPAWN BASE: '{base}' — integration trunk (no task epic, no pinned focus).")
        }
    }
}

/// Surface the one hazardous legacy shape when it is explicitly represented
/// by a caller. Fresh epic records no longer synthesize a title-derived lane.
pub(super) fn stale_legacy_slug_notice(
    task_epic: Option<&TaskEpicBase>,
    base: &str,
    source: &SpawnBaseSource,
) -> Option<String> {
    let SpawnBaseSource::WorkTarget {
        owner: WorkTargetOwner::Epic { .. },
        ..
    } = source
    else {
        return None;
    };
    let legacy_slug = task_epic.filter(|epic| {
        epic.branch_is_title_slug_fallback && epic.branch_exists && epic.branch != base
    })?;
    Some(format!(
        "SPAWN BASE: declared epic WorkTarget '{base}' won over legacy title-derived branch '{}' for epic {}. The legacy slug is stale and was not used.",
        legacy_slug.branch, legacy_slug.epic_id
    ))
}

/// cas-7587 (GH #122): `true` when the task's epic decided the base *and* that
/// base is not the pinned focus branch. That divergence is exactly what used to
/// happen silently (and wrongly, in the other direction), so it is escalated to
/// the supervisor rather than only written to the spawn audit trail.
///
/// cas-d897 (GH #146): the same applies when an epic-less task sends the spawn
/// to trunk while a focus is pinned — the operator expected their focus branch
/// and must be told it was intentionally overridden.
pub fn base_diverges_from_focus(
    base: &str,
    source: &SpawnBaseSource,
    focused_epic_branch: Option<&str>,
) -> bool {
    matches!(
        source,
        SpawnBaseSource::WorkTarget { .. }
            | SpawnBaseSource::TaskEpic { .. }
            | SpawnBaseSource::TaskWithoutEpic { .. }
    ) && focused_epic_branch.is_some_and(|focus| focus != base)
}

fn spawn_target_repo(
    cas_dir: &std::path::Path,
    session_repo_root: &std::path::Path,
    target: Option<&SpawnWorkTarget>,
) -> anyhow::Result<(std::path::PathBuf, bool)> {
    let Some(target) = target.filter(|target| !cas_repo_facts::repo_context::repo_answers_to(session_repo_root, &target.repo_selector))
    else {
        return Ok((session_repo_root.to_path_buf(), false));
    };
    let work_target = cas_types::WorkTarget {
        repo_selector: target.repo_selector.clone(),
        target_branch: target.target_branch.clone(),
    };
    let repo_root = cas_repo_facts::repo_context::resolve_repo_context(cas_dir, &work_target).map_err(|reason| {
        anyhow::anyhow!("cross-repo spawn: target_repo {} — {}", target.repo_selector, reason)
    })?.repo_root;
    Ok((repo_root, true))
}

/// Resolve the repository in which an isolated worker worktree must be
/// provisioned.
///
/// The task store is deliberately not moved: `cas_dir` remains the spawning
/// session's `.cas` directory and is passed to the worker as `CAS_ROOT`. A
/// declared WorkTarget can, however, identify a sibling checkout. Resolve
/// that selector through the host repository bindings before any branch or
/// worktree operation so a branch that exists only there is never looked up in
/// the session repository.
pub fn resolve_spawn_worktree_repo(
    cas_dir: &std::path::Path,
    session_repo_root: &std::path::Path,
    target: Option<&SpawnWorkTarget>,
) -> anyhow::Result<std::path::PathBuf> {
    let (target_root, cross_repo) = spawn_target_repo(cas_dir, session_repo_root, target)?;
    let Some(target) = target.filter(|_| cross_repo) else {
        return Ok(target_root);
    };
    let target_git = crate::worktree::GitOperations::new(target_root.clone());
    if !target_git.has_commits().unwrap_or(false) {
        anyhow::bail!(
            "cross-repo spawn: target_repo {} — repository has no commits",
            target_root.display()
        );
    }
    if !ref_exists(&target_root, &target.target_branch) {
        if settle_pinned_target(cas_dir, session_repo_root, Some(&target.task_id))
            .map_err(anyhow::Error::msg)?
            .is_some()
        {
            return Ok(target_root);
        }
        anyhow::bail!(
            "cross-repo spawn: target_repo {} — target branch '{}' does not resolve to a commit",
            target_root.display(),
            target.target_branch
        );
    }
    Ok(target_root)
}

/// cas-7587: resolve `task_id` → its epic → that epic's branch.
///
/// A task that *is* an epic resolves to itself. The branch is the one persisted
/// on the epic task; missing branches are never reconstructed from the title.
/// `branch_exists` records
/// whether that branch is actually present in `repo_root` — the caller uses it
/// to decide whether the task epic may outrank the pinned focus.
///
/// Returns `TaskBase::Unresolved` when the task/epic cannot be resolved at all;
/// the caller then keeps the pre-cas-7587 focus-based behavior. cas-d897
/// (GH #146): a task that provably has *no* epic returns `TaskBase::NoEpic`
/// instead, which routes the spawn to trunk rather than the pinned focus.
pub fn task_epic_base(
    cas_dir: &std::path::Path,
    repo_root: &std::path::Path,
    task_id: &str,
) -> TaskBase {
    let store = match open_task_store_cached(cas_dir) {
        Ok(store) => store,
        Err(error) => {
            tracing::warn!(
                task_id, %error,
                "cas-7587: could not open task store to resolve spawn base from the task's epic"
            );
            return TaskBase::Unresolved;
        }
    };

    let task = match store.get(task_id) {
        Ok(task) => task,
        Err(error) => {
            tracing::warn!(
                task_id, %error,
                "cas-7587: pre-assigned task not found while resolving spawn base"
            );
            return TaskBase::Unresolved;
        }
    };

    let task_work_target = task
        .deliverables
        .work_target
        .as_ref()
        .map(|target| SpawnWorkTarget {
            task_id: task_id.to_string(),
            repo_selector: target.repo_selector.clone(),
            target_branch: target.target_branch.clone(),
            owner: if task.task_type == cas_types::TaskType::Epic {
                WorkTargetOwner::Epic {
                    epic_id: task.id.clone(),
                }
            } else {
                WorkTargetOwner::Task
            },
        });
    let task_is_epic = task.task_type == cas_types::TaskType::Epic;
    let epic = if task_is_epic {
        task.clone()
    } else {
        match store.get_parent_epic(task_id) {
            Ok(Some(epic)) => epic,
            Ok(None) => {
                tracing::debug!(
                    task_id,
                    "cas-d897: task has no parent epic; spawn base falls through to trunk"
                );
                return TaskBase::NoEpic {
                    task_id: task_id.to_string(),
                    work_target: task_work_target,
                };
            }
            Err(error) => {
                tracing::warn!(
                    task_id, %error,
                    "cas-7587: parent-epic lookup failed while resolving spawn base"
                );
                return TaskBase::Unresolved;
            }
        }
    };

    let branch = epic.effective_epic_branch()
        .filter(|_| epic.branch.as_deref().is_some_and(|branch| !branch.trim().is_empty()))
        .unwrap_or_default()
        .to_string();
    let branch_is_title_slug_fallback = false;
    let branch_exists = !branch.is_empty() && ref_exists(repo_root, &branch);
    if !branch.is_empty() && !branch_exists {
        tracing::warn!(
            task_id,
            epic_id = %epic.id,
            branch = %branch,
            "cas-7587: task's epic branch does not exist in this repo; keeping focus-based spawn base"
        );
    }

    let child_target_is_epic_default = !task_is_epic
        && cas_repo_facts::repo_context::default_child_work_target_from_epic(&task, &epic).is_some();

    TaskBase::Epic(TaskEpicBase {
        task_id: task_id.to_string(),
        epic_id: epic.id.clone(),
        branch,
        branch_exists,
        branch_is_title_slug_fallback,
        work_target: (!child_target_is_epic_default)
            .then_some(task_work_target)
            .flatten()
            .or_else(|| {
                epic.deliverables
                    .work_target
                    .as_ref()
                    .map(|target| SpawnWorkTarget {
                        task_id: task_id.to_string(),
                        repo_selector: target.repo_selector.clone(),
                        target_branch: target.target_branch.clone(),
                        owner: WorkTargetOwner::Epic {
                            epic_id: epic.id.clone(),
                        },
                    })
            }),
    })
}

/// Return a supervisor-visible warning when a resolved spawn base cannot be
/// proven to contain the focused epic's current tip.
pub(super) fn worker_base_mismatch_notice(
    repo_root: &std::path::Path,
    worker_base: &str,
    epic_branch: &str,
) -> Option<String> {
    let output = crate::bounded_process::Command::new("git")
        .args(["merge-base", "--is-ancestor", epic_branch, worker_base])
        .current_dir(repo_root)
        .output();

    match output {
        Ok(output) if output.status.success() => None,
        Ok(_) => {
            let git = crate::worktree::GitOperations::new(repo_root.to_path_buf());
            let epic_tip = git
                .ref_sha(epic_branch)
                .unwrap_or_else(|_| "unknown".to_string());
            let base_tip = git
                .ref_sha(worker_base)
                .unwrap_or_else(|_| "unknown".to_string());
            Some(format!(
                "WORKER BASE MISMATCH: resolved base '{worker_base}' ({}) does not contain \
                 focused epic branch '{epic_branch}' tip ({}). Worker spawn may be missing \
                 epic changes.",
                &base_tip[..base_tip.len().min(8)],
                &epic_tip[..epic_tip.len().min(8)],
            ))
        }
        Err(error) => Some(format!(
            "WORKER BASE MISMATCH: could not verify resolved base '{worker_base}' contains \
             focused epic branch '{epic_branch}': {error}. Worker spawn may be missing epic changes."
        )),
    }
}

/// `true` when `candidate` has a tree change since it diverged from `base`.
///
/// Commit counts are not freshness: a correct staging-based epic is expected
/// to be permanently behind `main` after promotions, and empty/replayed
/// commits should not make a worker base look stale. Compare the declared
/// target's tree against the merge base instead. A clean diff means all target
/// content is already in the base history (including the strict-superset
/// shape), so no warning is warranted.
fn target_has_tree_delta(repo_root: &std::path::Path, base: &str, candidate: &str) -> Option<bool> {
    let merge_base = crate::bounded_process::Command::new("git")
        .args(["merge-base", base, candidate])
        .current_dir(repo_root)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|sha| !sha.is_empty())?;
    let output = crate::bounded_process::Command::new("git")
        .args(["diff", "--quiet", &merge_base, candidate])
        .current_dir(repo_root)
        .output()
        .ok()?;
    match output.status.code() {
        Some(0) => Some(false),
        Some(1) => Some(true),
        _ => None,
    }
}

/// Count commits reachable from `newer` but not from `base`.
///
/// This remains appropriate for choosing between a local branch and its own
/// remote tracking ref in [`prefer_fresher_base_ref`]. It is deliberately not
/// used for declared-target staleness, which is content-based above.
fn commits_behind(repo_root: &std::path::Path, base: &str, newer: &str) -> Option<usize> {
    let output = crate::bounded_process::Command::new("git")
        .args(["rev-list", "--count", &format!("{base}..{newer}")])
        .current_dir(repo_root)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout).trim().parse().ok()
}

/// `true` when `reference` resolves to a commit in `repo_root`.
pub(super) fn ref_exists(repo_root: &std::path::Path, reference: &str) -> bool {
    crate::bounded_process::Command::new("git")
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{reference}^{{commit}}"),
        ])
        .current_dir(repo_root)
        .output()
        .is_ok_and(|output| output.status.success())
}

/// Short SHA for a ref, or `"unknown"` when it cannot be resolved.
pub(super) fn short_sha(repo_root: &std::path::Path, reference: &str) -> String {
    crate::bounded_process::Command::new("git")
        .args(["rev-parse", "--short", reference])
        .current_dir(repo_root)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|sha| !sha.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

/// Full commit id for a ref, or `None` when it cannot be resolved.
pub(super) fn full_sha(repo_root: &std::path::Path, reference: &str) -> Option<String> {
    crate::bounded_process::Command::new("git")
        .args(["rev-parse", "--verify", &format!("{reference}^{{commit}}")])
        .current_dir(repo_root)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|sha| !sha.is_empty())
}

/// Warn — loudly — when the branch a fresh worker worktree is about to be cut from is itself
/// behind the history it is supposed to build on.
/// ROOT CAUSE this catches: `git worktree add <path> <worker_base>` always
/// resolves `worker_base` live, so the base is never "cached" — but the base
/// *branch* can be stale. In the reported incident three worktrees were created
/// at a commit 25 behind `origin/main`: the factory had a focused epic pinned,
/// `worker_base_for_spawn` correctly returned that epic branch, and the epic
/// branch had been cut from trunk before a release merge and never refreshed.
/// Nothing on the spawn path compared the base against trunk (the existing
/// `worker_base_mismatch_notice` only asks whether the base contains the epic
/// tip — trivially true when the base *is* the epic branch), so every worker
/// silently started in the past.
///
/// Compares `worker_base` only to its declared integration target (and that
/// target's remote tracking ref), by tree content rather than commit counts.
/// Refs that don't exist locally are skipped; only a target-side tree delta
/// produces a notice.
pub(super) fn stale_spawn_base_notice(
    repo_root: &std::path::Path,
    worker_base: &str,
    target_branch: &str,
) -> Option<String> {
    let mut candidates = vec![target_branch.to_string()];
    let remote_target = format!("origin/{target_branch}");
    if remote_target != worker_base && remote_target != target_branch {
        candidates.push(remote_target);
    }

    let stale: Vec<String> = candidates
        .into_iter()
        .filter(|reference| ref_exists(repo_root, reference))
        .filter(|reference| target_has_tree_delta(repo_root, worker_base, reference) == Some(true))
        .collect();
    if stale.is_empty() {
        return None;
    }

    let detail = stale
        .iter()
        .map(|reference| {
            format!(
                "target tree differs from '{reference}' ({})",
                short_sha(repo_root, reference)
            )
        })
        .collect::<Vec<_>>()
        .join(", ");

    Some(format!(
        "⚠️ STALE WORKER BASE: new worker worktrees are being cut from '{worker_base}' ({}), \
         and the declared integration target has changes absent from that base ({detail}). Every \
         worker spawned now starts without those target changes. Refresh the base first (merge or \
         rebase '{target_branch}' into '{worker_base}'). Do not force-sync workers created by this \
         spawn; inspect and update each worker only after confirming its worktree is safe.",
        short_sha(repo_root, worker_base)
    ))
}

/// Resolve the same repository the provisioner will use, before choosing names.
pub fn spawn_worktree_repo_root(
    cas_dir: &std::path::Path,
    session_repo_root: &std::path::Path,
    task_id: Option<&str>,
) -> Result<std::path::PathBuf, String> {
    let base = task_id.map(|id| task_epic_base(cas_dir, session_repo_root, id)).unwrap_or(TaskBase::Unresolved);
    resolve_spawn_worktree_repo(cas_dir, session_repo_root, base.work_target()).map_err(|error| error.to_string())
}

/// Cheap, read-only checks shared by the MCP enqueue path. Provisioning still
/// fetches and checks again, since refs may change after a request is queued.
/// `verify_origin` runs the provisioner's origin checks here too, so a base it
/// keeps refusing is refused before another launch is queued (GH #3084).
pub fn preflight_spawn_base(
    cas_dir: &std::path::Path,
    session_repo_root: &std::path::Path,
    task_id: Option<&str>,
    focused_epic_branch: Option<&str>,
    verify_origin: bool,
) -> Result<Option<String>, String> {
    let retargeted = settle_pinned_target(cas_dir, session_repo_root, task_id)?;
    let task_base = task_id
        .map(|id| task_epic_base(cas_dir, session_repo_root, id))
        .unwrap_or(TaskBase::Unresolved);
    if let Some(epic) = task_base.epic()
        && epic.work_target.is_none()
        && (epic.branch.is_empty() || !epic.branch_exists)
    {
        return Err(format!(
            "spawn refused: task {} belongs to epic {} but the epic has no recorded WorkTarget or resolvable branch; nothing was queued",
            epic.task_id, epic.epic_id,
        ));
    }
    let repo = resolve_spawn_worktree_repo(cas_dir, session_repo_root, task_base.work_target())
        .map_err(|error| error.to_string())?;
    let git = crate::worktree::GitOperations::new(repo.clone());
    if !git.has_commits().map_err(|error| error.to_string())? {
        return Err("Repository has no commits. Make an initial commit before spawning workers; nothing was queued.".into());
    }
    let configured_trunk = Config::configured_epic_base_branch(&repo)
        .map_or_else(|| git.default_branch(), Ok)
        .map_err(|error| format!("spawn refused: {error} Nothing was queued."))?;
    let trunk = task_base.target_branch().unwrap_or(&configured_trunk);
    let (base, _) = resolve_spawn_base(&task_base, focused_epic_branch, trunk);
    let recorded_epic = open_task_store_cached(cas_dir)
        .map_err(|error| error.to_string())?
        .epic_for_branch(&base)
        .map_err(|error| error.to_string())?;
    if let Some(epic) = &recorded_epic
        && epic.is_terminal()
    {
        return Err(format!(
            "spawn refused: epic {} is {}; nothing was queued", epic.id, epic.status,
        ));
    }
    let notice = retargeted
        .into_iter()
        .chain(lane_behind_trunk_notice(&repo, &base, &configured_trunk, recorded_epic.is_some()))
        .collect::<Vec<_>>();
    let notice = (!notice.is_empty()).then(|| notice.join("\n"));
    // Managed lanes have a separate reconciliation/publication policy. Their
    // provisioner can preserve unpublished work instead of refusing divergence.
    if base.starts_with("epic/")
        && let Some(epic) = &recorded_epic
    {
        if verify_origin {
            verify_managed_lane(cas_dir, &repo, &base, epic)?;
        }
        return Ok(notice);
    }
    if verify_origin {
        ensure_local_spawn_parent(&repo, &base)?;
        prefer_fresher_base_ref_observed(&repo, &base, true)?;
    }
    let remote = format!("origin/{base}");
    if git.has_origin_remote()
        && !base.starts_with("origin/")
        && let (Some(ahead), Some(behind)) = (
            commits_behind(&repo, &remote, &base),
            commits_behind(&repo, &base, &remote),
        )
        && ahead > 0
        && behind > 0
    {
        return Err(format!(
            "{}\nNothing was queued.",
            spawn_base_divergence_refusal(&repo, &base, &remote, ahead, behind)?,
        ));
    }
    Ok(notice)
}

/// The refusals provisioning raises for a managed lane, without moving or
/// publishing any ref.
fn verify_managed_lane(
    cas_dir: &std::path::Path,
    repo: &std::path::Path,
    lane: &str,
    epic: &cas_types::Task,
) -> Result<(), String> {
    let git = crate::worktree::GitOperations::new(repo.to_path_buf());
    let refused = |error: String| epic_base_refresh_refusal(&error);
    let parent = epic.deliverables.work_target.as_ref()
        .map(|target| target.target_branch.trim())
        .filter(|parent| !parent.is_empty() && *parent != lane);
    // Also fetches the lane and the parent compared below.
    let observation = git.observe_epic_publication(lane, parent);
    let published = matches!(observation.remote, Ok(Some(true)));
    let local = ref_exists(repo, lane);
    if !local && !published {
        return Err(match &observation.remote {
            Err(error) => unverified_lane_refusal(lane, error),
            Ok(_) => crate::worktree::GitOperations::missing_epic_branch_message(
                lane, epic.deliverables.epic_branch_origin.as_ref(), observation.previous_remote,
            ),
        });
    }
    let remote = format!("origin/{lane}");
    let mut tip = lane;
    let mut preserve = false;
    if published {
        let ahead = if local { commits_behind(repo, &remote, lane).unwrap_or(0) } else { 0 };
        let behind = if local { commits_behind(repo, lane, &remote).unwrap_or(0) } else { 0 };
        preserve = ahead > 0 && behind > 0;
        if ahead == 0 && behind > 0 {
            git.advanceable_checkouts(lane).map_err(refused)?;
        }
        if !local || (ahead == 0 && behind > 0) {
            tip = &remote;
        }
    }
    let Some(parent) = parent else { return Ok(()) };
    let Some(parent_ref) = git.shared_parent_ref(parent).map_err(refused)? else { return Ok(()) };
    if preserve {
        let diverged = [(&*parent_ref, lane), (lane, &*parent_ref)]
            .iter().all(|(from, to)| commits_behind(repo, from, to).is_some_and(|count| count > 0));
        return if diverged { refuse_conflicting_divergence(repo, lane, &parent_ref).map_err(refused) } else { Ok(()) };
    }
    plan_epic_refresh(
        repo, lane, tip, &parent_ref, lane_publication(&observation.remote, observation.previous_remote),
        || epic_has_no_task_deliveries(cas_dir, epic).map_err(|error| error.to_string()),
    ).map(|_| ()).map_err(refused)
}

pub(super) fn lane_publication(remote: &Result<Option<bool>, String>, previous_remote: bool) -> EpicBasePublication {
    match remote {
        Ok(Some(true)) => EpicBasePublication::Published,
        Ok(_) if !previous_remote => EpicBasePublication::Unpublished,
        _ => EpicBasePublication::Unverified,
    }
}

pub(super) fn unverified_lane_refusal(lane: &str, error: &impl std::fmt::Display) -> String {
    format!("EPIC BRANCH UNVERIFIED: '{lane}' cannot be prepared because origin could not be verified: {error}; no lane was recreated")
}

pub(super) fn lane_behind_trunk_notice(
    repo: &std::path::Path,
    base: &str,
    trunk: &str,
    owned_by_epic: bool,
) -> Option<String> {
    if base == trunk || !(base.starts_with("epic/") || owned_by_epic) {
        return None;
    }
    let behind = [trunk.to_string(), format!("origin/{trunk}")]
        .iter()
        .filter_map(|newer| commits_behind(repo, base, newer))
        .max()
        .filter(|behind| *behind > 0)?;
    Some(format!(
        "SPAWN BASE BEHIND: '{base}' is {behind} commit(s) behind {trunk}; the worker is cut from '{base}' and nothing was retargeted. Merge {trunk} into '{base}' to refresh it."
    ))
}

pub fn settle_pinned_target(
    cas_dir: &std::path::Path,
    session_repo_root: &std::path::Path,
    task_id: Option<&str>,
) -> Result<Option<String>, String> {
    use crate::pinned_lane::PinnedTarget;

    let Some(id) = task_id else { return Ok(None) };
    let store = open_task_store_cached(cas_dir).map_err(|error| error.to_string())?;
    let Ok(task) = store.get(id) else { return Ok(None) };
    if task.deliverables.work_target.is_none() {
        return Ok(None);
    }
    let task_base = task_epic_base(cas_dir, session_repo_root, id);
    let (repo, _) = spawn_target_repo(cas_dir, session_repo_root, task_base.work_target())
        .map_err(|error| error.to_string())?;
    let trunk = Config::configured_epic_base_branch(&repo)
        .map_or_else(|| crate::worktree::GitOperations::new(repo.clone()).default_branch(), Ok)
        .map_err(|error| error.to_string())?;
    let refusal = |lane: &str, reason: &str| {
        let prefix = cas_factory_ops::tool_prefix::supervisor_prefix();
        format!("SPAWN_TARGET_STALE: task {id} targets '{lane}', which {reason}; retarget before retrying: {prefix}task action=update id={id} target_branch={trunk}")
    };
    match crate::pinned_lane::classify(store.as_ref(), &repo, &task, &trunk) {
        PinnedTarget::Live => Ok(None),
        PinnedTarget::Retarget { lane, reason } => {
            match crate::pinned_lane::retarget(store.as_ref(), &task, &lane, &reason, &trunk)? {
                Some(note) => Ok(Some(note)),
                None => Err(refusal(&lane, &reason)),
            }
        }
        PinnedTarget::Refuse { lane, reason } => Err(refusal(&lane, &reason)),
    }
}

fn spawn_base_divergence_refusal(
    repo: &std::path::Path,
    base: &str,
    remote: &str,
    ahead: usize,
    behind: usize,
) -> Result<String, String> {
    let git = crate::worktree::GitOperations::new(repo.to_path_buf());
    let checkout = git.list_worktrees().map_err(|error| error.to_string())?
        .into_iter()
        .find(|checkout| checkout.branch.as_deref() == Some(base));
    let path = checkout.as_ref()
        .map(|checkout| checkout.path.as_path())
        .unwrap_or(repo);
    let [rebase] = crate::worktree::GitOperations::git_remedies([
        &["-C", &path.to_string_lossy(), "rebase", "--autostash", remote, base],
    ])?;
    Ok(format!(
        "SPAWN BASE DIVERGED: local '{base}' ({}), '{remote}' ({}); {ahead} local-only, {behind} remote-only commit(s). No worker was created and neither branch was moved. Reconcile before retrying:\n{rebase}{}",
        full_sha(repo, base).unwrap_or_else(|| "unresolved".into()),
        full_sha(repo, remote).unwrap_or_else(|| "unresolved".into()),
        git.reconcile_commit_cause(base, remote),
    ))
}

#[cfg(any(test, feature = "test-support"))]
pub(super) fn prefer_fresher_base_ref(
    repo_root: &std::path::Path,
    base: &str,
) -> (Option<String>, Option<String>) {
    prefer_fresher_base_ref_observed(repo_root, base, true).expect("verified spawn base")
}

/// What the operator should do after a refused spawn-base fetch. A timeout is a slow answer, not
/// proof origin is down.
fn fetch_failure_recovery(error: &crate::worktree::GitError) -> &'static str {
    if matches!(error, crate::worktree::GitError::FetchTimedOut { .. }) {
        "origin answered too slowly (idle disks or a sleeping host?); retry the spawn, or raise CAS_SPAWN_FETCH_TIMEOUT_SECS"
    } else {
        "restore origin access before retrying"
    }
}

fn prefer_fresher_base_ref_observed(
    repo_root: &std::path::Path, base: &str, fetch: bool,
) -> Result<(Option<String>, Option<String>), String> {
    let git = crate::worktree::GitOperations::new(repo_root.to_path_buf());
    let branch = base.strip_prefix("origin/").unwrap_or(base);
    let remote = format!("origin/{branch}");
    let verify_origin = fetch && git.has_origin_remote();
    let observed_state = || {
        let local_sha = full_sha(repo_root, base).unwrap_or_else(|| "unresolved".into());
        let remote_sha = full_sha(repo_root, &remote).unwrap_or_else(|| "unresolved".into());
        let ahead = commits_behind(repo_root, &remote, base)
            .map(|n| n.to_string()).unwrap_or_else(|| "unknown".into());
        let behind = commits_behind(repo_root, base, &remote)
            .map(|n| n.to_string()).unwrap_or_else(|| "unknown".into());
        format!("local '{base}' ({local_sha}), '{remote}' ({remote_sha}); {ahead} local-only, {behind} remote-only commit(s)")
    };
    // A configured remote must answer successfully. Cached tracking refs cannot
    // prove freshness after a failed fetch. Managed epics own their observation
    // and publication policy, so they deliberately arrive with fetch=false.
    if verify_origin {
        git.fetch_branch_retrying_slow(branch).map_err(|error| {
            // A failed fetch alone cannot distinguish missing publication from
            // transport failure. Git's exit 2 means a reachable origin has no
            // matching head; stderr and cached refs are not absence evidence.
            let mut command = crate::bounded_process::Command::new("git");
            command.args(["ls-remote", "--exit-code", "--heads", "origin", &format!("refs/heads/{branch}")])
                .env("GIT_TERMINAL_PROMPT", "0")
                .current_dir(repo_root);
            let absent = crate::worktree::GitOperations::run_command_bounded(
                command, std::time::Duration::from_secs(10),
            ).is_ok_and(|output| output.status.code() == Some(2));
            if absent {
                let [push] = match crate::worktree::GitOperations::git_remedies([
                    &["push", "origin", branch],
                ]) {
                    Ok(commands) => commands,
                    Err(refusal) => return refusal,
                };
                format!(
                    "SPAWN BASE NOT PUBLISHED: 'origin/{branch}' is not published; {}. No worker was created; publish before retrying:\n{push}",
                    observed_state(),
                )
            } else {
                format!(
                    "SPAWN BASE UNVERIFIED: fetch from origin for '{branch}' failed: {error}; {}. No worker was created; {}.",
                    observed_state(),
                    fetch_failure_recovery(&error),
                )
            }
        })?;
    }
    if base.starts_with("origin/") {
        return Ok((None, None));
    }
    let (Some(local_sha), Some(remote_sha)) = (full_sha(repo_root, base), full_sha(repo_root, &remote)) else {
        if verify_origin {
            return Err(format!("SPAWN BASE UNVERIFIED: refs did not resolve after fetch; {}. No worker was created; repair the origin tracking ref before retrying.", observed_state()));
        }
        return Ok((None, None));
    };
    if local_sha == remote_sha {
        return Ok((None, None));
    }

    let behind = commits_behind(repo_root, base, &remote);
    let ahead = commits_behind(repo_root, &remote, base);
    if verify_origin && (behind.is_none() || ahead.is_none()) {
        return Err(format!("SPAWN BASE UNVERIFIED: ancestry comparison failed; {}. No worker was created; repair repository history before retrying.", observed_state()));
    }
    let behind = behind.unwrap_or(0);
    let ahead = ahead.unwrap_or(0);
    if verify_origin && behind > 0 && ahead > 0 {
        return Err(spawn_base_divergence_refusal(repo_root, base, &remote, ahead, behind)?);
    }

    Ok(match (behind, ahead) {
        (0, _) => (None, None),
        (behind, 0) => {
            let git = crate::worktree::GitOperations::new(repo_root.to_path_buf());
            let advance = if base.starts_with("epic/") {
                git.advance_local_branch(base, &local_sha, &remote_sha)
            } else { Ok(()) };
            if verify_origin && let Err(error) = &advance {
                return Err(format!(
                    "SPAWN BASE UNVERIFIED: local base could not fast-forward: {error}; {}. No worker was created; reconcile its checkout before retrying.",
                    observed_state(),
                ));
            }
            let state = match advance {
                Ok(()) if base.starts_with("epic/") => "The local epic branch was fast-forwarded to the fetched tip.".to_string(),
                Ok(()) => "The local integration branch was left unchanged.".to_string(),
                Err(error) => format!("The local branch was preserved: {error}. Reconcile its checkout before retrying."),
            };
            (full_sha(repo_root, &remote), Some(format!(
                "SPAWN BASE REFRESHED: local '{base}' ({local_sha}) is {behind} commit(s) behind \
                 '{remote}' ({remote_sha}); the worker worktree was cut from '{remote}' \
                 ({remote_sha}) so it starts on the fetched tip instead of the stale local ref \
                 (cas-d897 / GH #146). {state}"
            )))
        },
        (behind, ahead) => (
            None,
            Some(format!(
                "⚠️ SPAWN BASE DIVERGED: local '{base}' ({local_sha}) and '{remote}' \
                 ({remote_sha}) have diverged ({ahead} local-only, {behind} remote-only \
                 commit(s)). The worker was cut from the LOCAL ref '{base}' ({local_sha}); if the \
                 remote is the truth, reconcile the branch before relying on this worker's base \
                 (cas-d897 / GH #146)."
            )),
        ),
    })
}

/// A spawn's logical parent must be a local branch so worktree_merge can use
/// it later. Materialize an origin-only branch before checkout-base selection.
pub(super) fn ensure_local_spawn_parent(
    repo_root: &std::path::Path,
    parent: &str,
) -> Result<Option<String>, String> {
    if parent.starts_with("origin/") {
        return Ok(None);
    }
    let local = parent.strip_prefix("refs/heads/").unwrap_or(parent);
    if full_sha(repo_root, &format!("refs/heads/{local}")).is_some() {
        return Ok(None);
    }
    let git = crate::worktree::GitOperations::new(repo_root.to_path_buf());
    let local_label = crate::worktree::GitOperations::visible_git_label(local);
    let fetch_error = git.fetch_branch_retrying_slow(local).err();
    if git.has_origin_remote() && let Some(error) = &fetch_error {
        let cause = crate::worktree::GitOperations::visible_git_label(&error.to_string());
        return Err(format!("SPAWN BASE UNVERIFIED: fetch from origin for '{local_label}' failed: {cause}; no local spawn parent was created; {}.", fetch_failure_recovery(error)));
    }
    let remote = format!("origin/{local}");
    let remote_label = crate::worktree::GitOperations::visible_git_label(&remote);
    let remote_sha = full_sha(repo_root, &remote).ok_or_else(|| {
        let parent_label = crate::worktree::GitOperations::visible_git_label(parent);
        let remote_label = crate::worktree::GitOperations::visible_git_label(&remote);
        let [fetch] = match crate::worktree::GitOperations::git_remedies([
            &["fetch", "origin", local],
        ]) {
            Ok(commands) => commands,
            Err(refusal) => return refusal,
        };
        format!(
            "spawn base '{parent_label}' does not resolve locally or as '{remote_label}' after fetch{}; fetch and create a local branch from '{remote_label}' before retrying:\n{fetch}",
            fetch_error
                .map(|error| format!(" ({})", crate::worktree::GitOperations::visible_git_label(&error.to_string())))
                .unwrap_or_default()
        )
    })?;
    git.create_branch_from(local, &remote).map_err(|error| {
        let cause = crate::worktree::GitOperations::visible_git_label(&error.to_string());
        format!("could not create local spawn base '{local_label}' from '{remote_label}': {cause}")
    })?;
    Ok(Some(format!(
        "SPAWN BASE MATERIALIZED: local '{local_label}' created from '{remote_label}' ({}) for worker checkout and merge-back.",
        &remote_sha[..remote_sha.len().min(12)]
    )))
}

#[cfg(any(test, feature = "test-support"))]
pub(super) fn checkout_ref_for_spawn_base(
    repo_root: &std::path::Path,
    parent_branch: &str,
    source: &SpawnBaseSource,
) -> Result<(Option<String>, Option<String>, String), String> {
    checkout_ref_for_spawn_base_observed(repo_root, parent_branch, source, true)
}

pub(super) fn checkout_ref_for_spawn_base_observed(
    repo_root: &std::path::Path, parent_branch: &str, source: &SpawnBaseSource, fetch: bool,
) -> Result<(Option<String>, Option<String>, String), String> {
    let (mut base_ref, mut freshness_notice) = prefer_fresher_base_ref_observed(repo_root, parent_branch, fetch)?;
    let mut checkout_ref = parent_branch.to_string();
    if matches!(source, SpawnBaseSource::WorkTarget { .. }) {
        let remote = format!("origin/{parent_branch}");
        if let (Some(local_sha), Some(remote_sha)) = (
            full_sha(repo_root, parent_branch),
            full_sha(repo_root, &remote),
        ) {
            if local_sha == remote_sha || base_ref.as_deref() == Some(remote_sha.as_str()) {
                base_ref = Some(remote_sha);
                checkout_ref = remote;
            } else {
                base_ref = Some(local_sha);
            }
        }
    }
    if fetch && !crate::worktree::GitOperations::new(repo_root.to_path_buf()).has_origin_remote() {
        let selected = base_ref.as_deref().unwrap_or(parent_branch);
        let sha = full_sha(repo_root, selected).unwrap_or_else(|| "unresolved".into());
        let remote = format!("origin/{parent_branch}");
        if base_ref.is_some() && full_sha(repo_root, &remote).as_deref() == Some(sha.as_str()) {
            checkout_ref = remote;
        }
        freshness_notice = Some(format!(
            "SPAWN BASE LOCAL-ONLY: origin is not configured; checkout '{checkout_ref}' ({sha})."
        ));
    }
    Ok((base_ref, freshness_notice, checkout_ref))
}

#[derive(Clone, Copy)]
pub(super) enum EpicBasePublication {
    Published,
    Unpublished,
    Unverified,
}

/// Include nested children and legacy explicit-target children. Any durable
/// delivery evidence prevents the planning-only reset shortcut.
pub(super) fn epic_has_no_task_deliveries(
    cas_dir: &std::path::Path,
    epic: &cas_types::Task,
) -> anyhow::Result<bool> {
    let store = open_task_store_cached(cas_dir)?;
    let mut ids = std::collections::HashSet::new();
    let mut pending = vec![epic.id.clone()];
    while let Some(id) = pending.pop() {
        if !ids.insert(id.clone()) {
            continue;
        }
        pending.extend(
            store
                .get_dependents(&id)?
                .into_iter()
                .filter(|edge| edge.dep_type == cas_types::DependencyType::ParentChild)
                .map(|edge| edge.from_id),
        );
    }
    Ok(!store.list(None)?.iter().any(|task| {
        let belongs = ids.contains(&task.id)
            || task
                .deliverables
                .work_target
                .as_ref()
                .is_some_and(|target| {
                    Some(target.target_branch.as_str()) == epic.branch.as_deref()
                });
        let d = &task.deliverables;
        belongs
            && (d.has_recorded_delivery()
                || d.parked_branch.is_some()
                || d.delivery_pr_number.is_some()
                || !d.handoff_branches.is_empty()
                || d.green_merge_commit.is_some())
    }))
}

/// A positive ancestry proof may use cached shared trunk refs: staleness can
/// miss a safe reset, but cannot invent reachability. Never use a local-only
/// operator commit as shared trunk while origin is configured.
fn epic_unique_work_is_in_trunk(
    git: &crate::worktree::GitOperations,
    repo: &std::path::Path,
    epic: &str,
    parent: &str,
) -> Result<bool, String> {
    let mut command = crate::bounded_process::Command::new("git");
    command
        .args(["rev-list", "--max-count=1", epic, "--not", parent])
        .current_dir(repo);
    // A legacy branch merely named main/master/trunk is not trunk authority.
    let Ok(branch) = git.default_branch() else { return Ok(false) };
    if branch.starts_with("epic/") || branch.starts_with("factory/") {
        return Ok(false);
    }
    let shared = if git.has_origin_remote() {
        format!("origin/{branch}")
    } else {
        branch
    };
    if let Some(sha) = full_sha(repo, &shared) {
        command.arg(sha);
    }
    let output = command.output().map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "could not inspect epic-only history: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(output.stdout.is_empty())
}

fn epic_reconcile_command(repo: &std::path::Path, epic: &str, parent: &str) -> Result<String, String> {
    let shared = format!(
        "origin/{}",
        parent.strip_prefix("refs/heads/").unwrap_or(parent)
    );
    let parent = if !parent.starts_with("origin/") && full_sha(repo, &shared).is_some() {
        shared.as_str()
    } else {
        parent
    };
    let git = crate::worktree::GitOperations::new(repo.to_path_buf());
    let branch = epic.strip_prefix("refs/heads/").unwrap_or(epic);
    let checkout = git
        .list_worktrees()
        .map_err(|error| format!("could not locate epic checkout for reconciliation: {error}"))?
        .into_iter()
        .find(|checkout| checkout.branch.as_deref() == Some(branch));
    if let Some(checkout) = checkout {
        let [merge] = crate::worktree::GitOperations::git_remedies([
            &["-C", &checkout.path.to_string_lossy(), "merge", parent],
        ])?;
        return Ok(merge);
    }
    let [switch, merge] = crate::worktree::GitOperations::git_remedies([
        &["-C", &repo.to_string_lossy(), "switch", epic],
        &["-C", &repo.to_string_lossy(), "merge", parent],
    ])?;
    Ok(format!("{switch} && {merge}"))
}

/// A diverged epic and parent that conflict cannot seed a worker: refuse,
/// naming a route a worker can finish on a task branch (H-39 forbids epic
/// commits) beside the manual reconcile command. A clean divergence passes;
/// [`merge_parent_into_spawn_base`] cuts it current.
pub(super) fn refuse_conflicting_divergence(
    repo: &std::path::Path,
    epic: &str,
    parent_ref: &str,
) -> Result<(), String> {
    let git = crate::worktree::GitOperations::new(repo.to_path_buf());
    let conflicts = git
        .preflight_merge_conflicts(epic, parent_ref)
        .map_err(|error| format!("could not test merging '{parent_ref}' into epic base '{epic}': {error}"))?;
    if conflicts.is_empty() {
        return Ok(());
    }
    let (epic_sha, parent_sha) = (short_sha(repo, epic), short_sha(repo, parent_ref));
    Err(format!(
        "epic base '{epic}' ({epic_sha}) and recorded parent '{parent_ref}' ({parent_sha}) have diverged and conflict in {}; refusing to cut a worker from an unreconciled base. Worker route: on a task branch cut from '{epic}', run `git merge {parent_ref}`, resolve those paths and deliver the task to '{epic}'. Reconcile: `{}`{}",
        conflicts.join(", "),
        epic_reconcile_command(repo, epic, parent_ref)?,
        git.reconcile_commit_cause(parent_ref, epic),
    ))
}

/// A spawn base that is diverged from its parent but merges with it cleanly is
/// replaced by the merge commit of the two, so the task branch starts with the
/// parent's commits. Only a commit object is written: no ref, including the
/// epic's, moves. Returns the notice and the new base, `None` when the base
/// already contains or is contained in the parent.
pub(super) fn merge_parent_into_spawn_base(
    repo: &std::path::Path,
    base: &str,
    parent_ref: &str,
) -> Option<(String, Option<String>)> {
    let behind = commits_behind(repo, base, parent_ref).filter(|n| *n > 0)?;
    commits_behind(repo, parent_ref, base).filter(|n| *n > 0)?;
    let (base_sha, parent_sha) = (short_sha(repo, base), short_sha(repo, parent_ref));
    let merged = crate::worktree::GitOperations::new(repo.to_path_buf()).commit_merge_without_ref(
        base,
        parent_ref,
        &format!("Merge '{parent_ref}' into the spawn base '{base}'"),
    );
    Some(match merged {
        Ok(commit) => (
            format!(
                "EPIC BEHIND PARENT (MERGED): spawn base '{base}' ({base_sha}) lacked {behind} commit(s) from '{parent_ref}' ({parent_sha}); the worker is cut from their merge. No ref moved."
            ),
            Some(commit),
        ),
        Err(error) => (
            format!(
                "EPIC BEHIND PARENT (NOT MERGED): spawn base '{base}' ({base_sha}) lacks {behind} commit(s) from '{parent_ref}' ({parent_sha}) and the merge could not be made ({error}); the worker is cut from the base unchanged."
            ),
            None,
        ),
    })
}

/// The move an epic lane needs to contain its recorded parent.
struct EpicRefresh {
    epic_sha: String,
    parent_sha: String,
    reset_reason: Option<(&'static str, &'static str)>,
    checkouts: Vec<crate::worktree::git::WorktreeInfo>,
}

/// Decide whether the lane at `tip` must move to `parent_ref`, refusing when it
/// must and cannot. Read-only, so the enqueue check shares it with provisioning.
fn plan_epic_refresh(
    repo_root: &std::path::Path,
    epic_branch: &str,
    tip: &str,
    parent_ref: &str,
    publication: EpicBasePublication,
    no_task_deliveries: impl FnOnce() -> Result<bool, String>,
) -> Result<Option<EpicRefresh>, String> {
    let epic_sha = full_sha(repo_root, tip)
        .ok_or_else(|| format!("could not resolve epic base '{epic_branch}'"))?;
    let parent_sha = full_sha(repo_root, &parent_ref)
        .ok_or_else(|| format!("could not resolve recorded parent '{parent_ref}'"))?;
    if epic_sha == parent_sha {
        return Ok(None);
    }

    let git = crate::worktree::GitOperations::new(repo_root.to_path_buf());
    let mut reset_reason = None;
    let is_ancestor = crate::bounded_process::Command::new("git")
        .args(["merge-base", "--is-ancestor", &epic_sha, &parent_sha])
        .current_dir(repo_root)
        .status()
        .map_err(|error| {
            format!(
                "could not check whether epic base '{epic_branch}' can fast-forward from '{parent_ref}': {error}"
            )
        })?;
    if !matches!(is_ancestor.code(), Some(0 | 1)) {
        return Err("could not compare epic and parent ancestry; no refs changed".into());
    }
    if !is_ancestor.success() {
        let parent_is_ancestor = crate::bounded_process::Command::new("git")
            .args(["merge-base", "--is-ancestor", &parent_sha, &epic_sha])
            .current_dir(repo_root)
            .status()
            .map_err(|error| {
                format!(
                    "could not check whether recorded parent '{parent_ref}' is contained in epic base '{epic_branch}': {error}"
                )
            })?;
        if !matches!(parent_is_ancestor.code(), Some(0 | 1)) {
            return Err("could not compare parent and epic ancestry; no refs changed".into());
        }
        if parent_is_ancestor.success() {
            return Ok(None);
        }
        if let EpicBasePublication::Unpublished = publication {
            // Delivery inventory is needed only to authorize a diverged reset.
            // Aligned lanes must not depend on a whole-backlog read succeeding.
            if no_task_deliveries()? {
                reset_reason = Some(("NO TASK DELIVERIES", "no task deliveries are recorded"));
            } else if epic_unique_work_is_in_trunk(&git, repo_root, &epic_sha, &parent_sha)? {
                reset_reason = Some((
                    "TRUNK-COVERED WORK",
                    "all epic-only commits are already reachable from trunk",
                ));
            }
        }
        if reset_reason.is_none() {
            refuse_conflicting_divergence(repo_root, tip, parent_ref)?;
            return Ok(None);
        }
    }

    // A ref update is invisible to any checkout that has this branch out:
    // inventory and guard those checkouts before moving the ref, then refresh
    // them after the compare-and-swap so spawn cannot strand a stale index.
    let checkouts = git.advanceable_checkouts(epic_branch).map_err(|error| format!("epic base {error}"))?;
    Ok(Some(EpicRefresh { epic_sha, parent_sha, reset_reason, checkouts }))
}

/// Fast-forward an epic's local base ref from the parent branch it recorded
/// when the two histories are cleanly aligned. A spawned worker merges back
/// into the epic ref, so updating *and publishing* that ref (rather than
/// merely checking out the parent commit) keeps the new worker, later syncs,
/// and the next spawning supervisor on the same integration history.
///
/// The parent is resolved from `origin/<parent>` whenever that shared ref is
/// available before the relationship is tested. A local parent that is ahead
/// of origin is refused rather than treated as authoritative: a worker must
/// not be cut from an unpublished operator commit. A genuinely split
/// epic/parent history is refused unless the lane is verified unpublished and
/// its unique commits are already in trunk or it has no task deliveries. That
/// stale planning lane resets to the parent, retaining its old graph for recovery.
pub(super) fn refresh_epic_base_from_parent(
    repo_root: &std::path::Path,
    epic_branch: &str,
    parent_branch: &str,
    parent_ref: &str,
    publication: EpicBasePublication,
    no_task_deliveries: impl FnOnce() -> Result<bool, String>,
) -> Result<Option<String>, String> {
    if epic_branch == parent_branch
        || !ref_exists(repo_root, epic_branch)
        || !ref_exists(repo_root, parent_ref)
    {
        return Ok(None);
    }

    let Some(EpicRefresh { epic_sha, parent_sha, reset_reason, checkouts }) =
        plan_epic_refresh(repo_root, epic_branch, epic_branch, parent_ref, publication, no_task_deliveries)?
    else {
        return Ok(None);
    };
    let git = crate::worktree::GitOperations::new(repo_root.to_path_buf());
    let branch = epic_branch.strip_prefix("refs/heads/").unwrap_or(epic_branch);

    let refname = if epic_branch.starts_with("refs/heads/") {
        epic_branch.to_string()
    } else if epic_branch.starts_with("refs/") || epic_branch.starts_with("origin/") {
        return Err(format!(
            "epic base '{epic_branch}' is not a local branch ref eligible for fast-forward"
        ));
    } else {
        format!("refs/heads/{epic_branch}")
    };
    // A planning-only lane can still contain an unrecorded manual commit.
    // Preserve the old graph under a durable ref before the guarded reset.
    let recovery = format!("refs/cas/epic-base-resets/{epic_sha}");
    if reset_reason.is_some() {
        let saved = crate::bounded_process::Command::new("git")
            .args(["update-ref", &recovery, &epic_sha])
            .current_dir(repo_root)
            .output()
            .map_err(|error| format!("could not preserve epic tip before reset: {error}"))?;
        if !saved.status.success() {
            return Err("could not preserve epic tip before reset; no branch changed".into());
        }
    }
    let update = crate::bounded_process::Command::new("git")
        .args(["update-ref", &refname, &parent_sha, &epic_sha])
        .current_dir(repo_root)
        .output()
        .map_err(|error| format!("could not fast-forward epic base '{epic_branch}': {error}"))?;
    if !update.status.success() {
        return Err(format!(
            "could not fast-forward epic base '{epic_branch}' from recorded parent '{parent_ref}': {}",
            String::from_utf8_lossy(&update.stderr).trim()
        ));
    }

    for checkout in checkouts {
        if let crate::worktree::git::CheckoutRefresh::LeftStale { reason } =
            git.refresh_linked_checkout(&checkout.path, branch, &epic_sha, &parent_sha)
        {
            return Err(format!(
                "epic base '{epic_branch}' advanced but checkout {} could not be refreshed: {reason}",
                checkout.path.display()
            ));
        }
    }

    if let Some((label, reason)) = reset_reason {
        return Ok(Some(format!(
            "EPIC BASE RESET (UNPUBLISHED, {label}): '{epic_branch}' ({epic_sha}) reset to recorded parent '{parent_ref}' ({parent_sha}); {reason}. Previous tip retained at '{recovery}'. Publication is handled separately before worker checkout."
        )));
    }
    if !matches!(publication, EpicBasePublication::Published) {
        return Ok(Some(format!(
            "EPIC BASE FAST-FORWARDED (LOCAL): epic base '{epic_branch}' ({epic_sha}) advanced to its recorded parent '{parent_branch}' via '{parent_ref}' ({parent_sha}); publication is handled separately; the refreshed local tip will be used."
        )));
    }

    // This path is selected only after a verified origin fetch. A failed
    // push retains the safe local fast-forward for the worker checkout.
    let mut command = crate::bounded_process::Command::new("git");
    command
        .args(["push", "origin", &format!("{refname}:{refname}")])
        .env("GIT_TERMINAL_PROMPT", "0")
        .current_dir(repo_root);
    let push = crate::worktree::GitOperations::run_command_bounded(
        command,
        std::time::Duration::from_secs(30),
    );
    if !matches!(&push, Ok(output) if output.status.success()) {
        let push_error = match push {
            Ok(output) => String::from_utf8_lossy(&output.stderr).trim().to_string(),
            Err(error) => error.to_string(),
        };
        return Ok(Some(format!(
            "EPIC BASE FAST-FORWARDED (UNPUBLISHED): epic base '{epic_branch}' ({}) advanced to its recorded parent '{parent_branch}' via '{parent_ref}' ({}), but push to origin failed: {push_error}. The refreshed local ref remains in effect and is unpublished; the worker worktree will be cut from the refreshed tip.",
            &epic_sha[..epic_sha.len().min(8)],
            &parent_sha[..parent_sha.len().min(8)],
        )));
    }

    Ok(Some(format!(
        "EPIC BASE FAST-FORWARDED: epic base '{epic_branch}' ({}) advanced to its recorded parent '{parent_branch}' via '{parent_ref}' ({}) and was pushed to origin before cutting the worker worktree.",
        &epic_sha[..epic_sha.len().min(8)],
        &parent_sha[..parent_sha.len().min(8)],
    )))
}

/// Turn a declared-parent refresh failure into a hard spawn refusal. The
/// branch pair in `error` is intentionally preserved so the operator knows
/// exactly which histories must be reconciled before another cut.
// gate-audit[input]: Renders an advisory refusal to refresh an invalid or occupied epic checkout; no bypass accepted.
pub(super) fn epic_base_refresh_refusal(error: &str) -> String {
    format!(
        "EPIC BASE REFRESH REFUSED: {error}. Reconcile the named branches before spawning a worker."
    )
}
