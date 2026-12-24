//! Shutdown snapshots and worktree safety verdicts for worker shutdown.

use super::*;

/// Request-time shutdown state carried into the supervisor receipt.
///
/// The queue remains intentionally small and transport-only, so the safety
/// decision and its human-readable evidence stay together here at the MCP
/// boundary. The daemon receives exact names rather than a selector it could
/// accidentally broaden.
#[derive(Debug)]
pub struct ShutdownWorkerSnapshot {
    pub worker_name: String,
    pub worker_id: String,
    pub task_states: Vec<String>,
    pub has_in_progress_task: bool,
    pub worktree_state: String,
    pub worktree_cleanup_verdict: String,
    pub unsafe_worktree: bool,
    /// The worker's checkout, when it is on disk (cas-2879 rescue). `None` with
    /// `unsafe_worktree` means the path could not be read as its own checkout.
    pub clone_path: Option<std::path::PathBuf>,
    /// The checkout is the project's own working tree, shared with the
    /// supervisor, not a worker worktree (GH #2515).
    pub shared_checkout: bool,
}

/// The task rows the shutdown safety check judges, or why they are unreadable.
pub(super) fn shutdown_safety_tasks(cas_root: &std::path::Path) -> Result<Vec<cas_types::Task>, String> {
    crate::store::open_task_store(cas_root)
        .map_err(|error| format!("cannot open the task store: {error}"))?
        .list(None)
        .map_err(|error| format!("cannot list tasks: {error}"))
}

impl ShutdownWorkerSnapshot {
    /// cas-0e57: the worker's tasks could not be read. Unknown task state is
    /// treated like an in-progress task: shutdown requires force=true, and the
    /// rendered state says why.
    pub(super) fn mark_task_state_unknown(&mut self, error: &str) {
        self.task_states = vec![format!("unknown ({error})")];
        self.has_in_progress_task = true;
        self.worktree_cleanup_verdict = format!(
            "{} (task state unknown; cleanup is re-checked at shutdown)",
            self.worktree_cleanup_verdict
        );
    }

    pub(super) fn requires_force(&self) -> bool {
        self.has_in_progress_task || self.unsafe_worktree
    }

    pub fn render(&self) -> String {
        format!("{}; {}", self.render_state(), self.worktree_cleanup_verdict)
    }

    /// cas-2879: the exact next step for a refused shutdown of this worker.
    pub(super) fn remedy(&self) -> String {
        let worker = &self.worker_name;
        if self.unsafe_worktree && self.clone_path.is_none() {
            format!(
                "remedy: inspect {worker}'s worktree path, then retry (a removal in progress \
                 finishes by itself); force=true cannot save files left there"
            )
        } else if self.unsafe_worktree {
            format!(
                "remedy: message {worker} to commit, push its branch and park its task, wait \
                 for its park, then retry. force=true instead saves the work to \
                 refs/cas/rescue/{worker}/<time> and pushes that ref before teardown; the work \
                 is then on that ref, not in the delivery"
            )
        } else {
            format!(
                "remedy: have {worker} park or hand off its in-progress task, then retry; \
                 force=true releases the task unfinished"
            )
        }
    }

    /// cas-2879: before a forced teardown, keep unpushed or uncommitted work
    /// on a pushed rescue ref, and say exactly what happened.
    pub(super) fn rescue_for_forced_shutdown(&self) -> Option<String> {
        if !self.unsafe_worktree {
            return None;
        }
        let worker = &self.worker_name;
        let Some(path) = self.clone_path.as_deref() else {
            return Some(format!("{worker}: no rescue ref was written; {}", self.worktree_state));
        };
        // GH #2515: the project's own checkout holds the operator's and the
        // supervisor's files too, and shutdown never removes it. A rescue ref
        // would publish all of them to origin, so the work stays where it is.
        if self.shared_checkout {
            return Some(format!(
                "{worker}: shared project checkout {} is kept on disk; no rescue ref was written or pushed",
                path.display()
            ));
        }
        if !is_own_checkout(path) {
            return Some(format!(
                "{worker}: no rescue ref was written; worktree={} is no longer a git checkout",
                path.display()
            ));
        }
        let git = crate::worktree::GitOperations::new(path.to_path_buf());
        Some(match git.rescue_unpushed_work(worker, None, "HEAD", Some(path)) {
            Ok(Some(work)) => format!("{worker}: {}", work.describe()),
            Ok(None) => format!(
                "{worker}: every commit is on a remote and the tree is clean; nothing to preserve"
            ),
            Err(error) => format!(
                "{worker}: RESCUE FAILED ({error}); its worktree and branch are kept on disk at \
                 {}, and are the only copy of that work",
                path.display()
            ),
        })
    }

    /// Tasks and worktree state without the shutdown cleanup verdict, which
    /// does not apply to a recycle (it keeps the worktree).
    pub(super) fn render_state(&self) -> String {
        let tasks = if self.task_states.is_empty() {
            "none".to_string()
        } else {
            self.task_states.join(", ")
        };
        format!(
            "{} (id={}): tasks=[{}]; {}",
            self.worker_name, self.worker_id, tasks, self.worktree_state
        )
    }
}

/// Whether `path` has its own `.git`. Without one, git run there answers for
/// the parent checkout.
fn is_own_checkout(path: &std::path::Path) -> bool {
    matches!(path.join(".git").try_exists(), Ok(true))
}

pub(super) fn shutdown_worker_snapshot(
    cas_root: &std::path::Path,
    worker: &cas_types::Agent,
    tasks: &[cas_types::Task],
    local_merge_delivery: bool,
    pinned_epic_branch: Option<&str>,
) -> ShutdownWorkerSnapshot {
    let assigned: Vec<&cas_types::Task> = tasks
        .iter()
        .filter(|task| {
            cas_types::task_assignee_matches(task.assignee.as_deref(), &worker.id, &worker.name)
                && !task.is_terminal()
        })
        .collect();
    let has_in_progress_task = assigned
        .iter()
        .any(|task| task.status == cas_types::TaskStatus::InProgress);
    let local_merge_delivery = local_merge_delivery
        || assigned
            .iter()
            .any(|task| task.delivery_mode == cas_types::DeliveryMode::LocalMerge);
    let task_states = assigned
        .iter()
        .map(|task| format!("{} [{}]", task.id, task.status))
        .collect();
    let target_branches = assigned
        .iter()
        .filter_map(|task| task.deliverables.work_target.as_ref())
        .map(|target| target.target_branch.trim())
        .chain(pinned_epic_branch)
        .filter(|branch| !branch.is_empty())
        .map(str::to_string)
        .collect::<Vec<_>>();

    let unknown = |path: &std::path::Path, reason: String| {
        (
            format!("worktree={} (STATE UNKNOWN: {reason})", path.display()),
            "cleanup is re-checked at shutdown".to_string(),
            true,
            None,
            false,
        )
    };
    let absent = |path: &std::path::Path| match path.try_exists() {
        Ok(false) => (
            format!("worktree={} (not present)", path.display()),
            "worktree absent (nothing to remove)".to_string(),
            false,
            None,
            false,
        ),
        Ok(true) => match path.join(".git").try_exists() {
            Err(error) => unknown(path, format!("cannot read the path: {error}")),
            Ok(_) => unknown(path, "the directory is not a git checkout of its own".to_string()),
        },
        Err(error) => unknown(path, format!("cannot read the path: {error}")),
    };
    let (worktree_state, worktree_cleanup_verdict, unsafe_worktree, clone_path, shared_checkout) =
        match resolve_worker_clone_path(cas_root, worker) {
            WorkerClonePathResolve::Ready(path) => {
                // Non-isolated workers share the project checkout; teardown
                // only removes manager-owned worker worktrees.
                let shared_checkout = cas_root.parent().is_some_and(|project| {
                    project.canonicalize().ok() == path.canonicalize().ok()
                });
                if !shared_checkout && !is_own_checkout(&path) {
                    absent(&path)
                } else {
                    let (state, unsafe_worktree) =
                        shutdown_worktree_safety(&path, local_merge_delivery, &target_branches);
                    let verdict = if shared_checkout {
                        format!("worktree {} kept (shared checkout)", path.display())
                    } else {
                        shutdown_worktree_cleanup_verdict(cas_root, &path, !assigned.is_empty())
                    };
                    // SAFETY: a removal can delete `.git` while the probes run,
                    // so their answers count only if it is still there.
                    if !shared_checkout && !is_own_checkout(&path) {
                        absent(&path)
                    } else {
                        (state, verdict, unsafe_worktree, Some(path), shared_checkout)
                    }
                }
            }
            WorkerClonePathResolve::NotOnDisk { candidate, .. } => absent(&candidate),
        };

    ShutdownWorkerSnapshot {
        worker_name: worker.name.clone(),
        worker_id: worker.id.clone(),
        task_states,
        has_in_progress_task,
        worktree_state,
        worktree_cleanup_verdict,
        unsafe_worktree,
        clone_path,
        shared_checkout,
    }
}

/// The same worktree/task evidence used by explicit shutdown, before daemon teardown.
pub fn worker_shutdown_state(cas_root: &std::path::Path, worker: &cas_types::Agent) -> String {
    let tasks = shutdown_safety_tasks(cas_root);
    let mut snapshot = shutdown_worker_snapshot(cas_root, worker, tasks.as_deref().unwrap_or_default(), false, None);
    if let Err(error) = tasks {
        snapshot.mark_task_state_unknown(&error);
    }
    snapshot.render_state()
}

pub fn shutdown_worktree_cleanup_verdict(
    cas_root: &std::path::Path,
    path: &std::path::Path,
    has_open_tasks: bool,
) -> String {
    if !crate::worktree::should_finalize_worker_worktree(false, has_open_tasks) {
        return format!("worktree {} kept (nonterminal tasks)", path.display());
    }
    if let Err(error) =
        cas_sessions::server_registry::ensure_worktree_unused_by_shared_servers(cas_root, path)
    {
        return format!("worktree {} kept ({error})", path.display());
    }
    match dirty_file_count(path) {
        Ok(0) => format!("worktree {} will be removed at shutdown", path.display()),
        Ok(_) => format!("worktree {} kept (dirty)", path.display()),
        Err(_) => format!("worktree {} kept (cleanliness unknown)", path.display()),
    }
}

/// Evaluate the destructive-shutdown safety policy for a real worker checkout.
///
/// Remote push branches retain the historical `unpushed_commits` check. Local
/// delivery has a different contract: the worker branch is intentionally not
/// pushed, so safety is whether its tip is reachable from the repository's
/// target branch. A repository without any remote has the same local contract
/// even for legacy push-branch task rows.
pub fn shutdown_worktree_safety(
    path: &std::path::Path,
    local_merge_delivery: bool,
    target_branches: &[String],
) -> (String, bool) {
    let dirty = dirty_file_count(path);
    let remote = run_git(path, &["remote"]);
    let use_target_reachability = local_merge_delivery
        || remote
            .as_ref()
            .is_ok_and(|remotes| remotes.lines().all(|remote| remote.trim().is_empty()));

    if use_target_reachability {
        return shutdown_local_worktree_safety(path, dirty, target_branches);
    }

    let branch = run_git(path, &["rev-parse", "--abbrev-ref", "HEAD"])
        .unwrap_or_else(|_| "unknown".to_string());
    let unpushed =
        run_git(path, &["rev-list", "--count", "HEAD", "--not", "--remotes"]).and_then(|count| {
            count
                .parse::<usize>()
                .map_err(|error| format!("invalid unpushed count {count:?}: {error}"))
        });
    match (dirty, unpushed, remote) {
        (Ok(dirty), Ok(unpushed), Ok(_)) => (
            format!(
                "worktree={} (branch={branch}, dirty_files={dirty}, unpushed_commits={unpushed})",
                path.display()
            ),
            dirty > 0 || unpushed > 0,
        ),
        (dirty, unpushed, remote) => {
            let mut errors = Vec::new();
            if let Err(error) = dirty {
                errors.push(format!("dirty-state probe failed: {error}"));
            }
            if let Err(error) = unpushed {
                errors.push(format!("unpushed-state probe failed: {error}"));
            }
            if let Err(error) = remote {
                errors.push(format!("remote-state probe failed: {error}"));
            }
            (
                format!(
                    "worktree={} (STATE UNKNOWN: {})",
                    path.display(),
                    errors.join("; ")
                ),
                true,
            )
        }
    }
}

pub(super) fn shutdown_local_worktree_safety(
    path: &std::path::Path,
    dirty: std::result::Result<usize, String>,
    target_branches: &[String],
) -> (String, bool) {
    let repo_root = match crate::worktree::GitOperations::detect_repo_root(path) {
        Ok(repo_root) => repo_root,
        Err(error) => {
            let dirty_error = dirty
                .err()
                .map(|error| format!("dirty-state probe failed: {error}"));
            let mut errors = vec![format!("target branch probe failed: {error}")];
            if let Some(error) = dirty_error {
                errors.push(error);
            }
            return (
                format!(
                    "worktree={} (STATE UNKNOWN: {})",
                    path.display(),
                    errors.join("; ")
                ),
                true,
            );
        }
    };
    let default_branch = crate::worktree::GitOperations::new(repo_root).default_branch().ok();
    let mut candidates = target_branches.to_vec();
    if let Some(branch) = default_branch.as_ref().filter(|branch| !candidates.contains(branch)) {
        candidates.push(branch.clone());
    }
    let default_branch = default_branch.as_deref().unwrap_or("the default branch, which is not set");
    let merged_into = candidates.iter().find(|target| {
        run_git(
            path,
            &["merge-base", "--is-ancestor", "HEAD", target.as_str()],
        )
        .is_ok()
    });

    match (dirty, merged_into) {
        (Ok(dirty), Some(target)) => (
            format!(
                "worktree={} (dirty_files={dirty}, merged_into={target})",
                path.display()
            ),
            dirty > 0,
        ),
        (Ok(dirty), None) => (
            format!(
                "worktree={} (dirty_files={dirty}, unmerged_from={default_branch})",
                path.display()
            ),
            true,
        ),
        (Err(error), Some(target)) => (
            format!(
                "worktree={} (STATE UNKNOWN: dirty-state probe failed: {error}; tip reachable from {target})",
                path.display()
            ),
            true,
        ),
        (Err(error), None) => (
            format!(
                "worktree={} (STATE UNKNOWN: dirty-state probe failed: {error}; no target reachability)",
                path.display()
            ),
            true,
        ),
    }
}
