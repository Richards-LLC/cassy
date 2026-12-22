use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::types::Worktree;
use crate::worktree::external_symlinks::{
    ExternalSymlink, scan_external_symlinks_into, scan_project_node_modules_symlinks_into,
};
use crate::worktree::git::{GitError, GitOperations, RescuedWork};
use crate::worktree::integration;
use crate::worktree::manager::{
    WorktreeError, WorktreeManager, WorktreeResult, provision_worker_project_config,
};

/// Describes a worker worktree that was left on disk because it held uncommitted work.
///
/// Surfaced to the factory UI so dirty teardowns are loud, and to the daemon reaper
/// (Unit 3) via the agent metadata flag for eventual TTL-based salvage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirtyWorktreeWarning {
    pub worker_name: String,
    pub path: PathBuf,
    pub file_count: usize,
}

/// Describes a worker worktree that was left on disk because live external
/// symlinks resolve into it (cas-df97). Removing the worktree would leave
/// every one of `links` dangling — real incident: a stow/install step run
/// from inside a worktree repointed ~21 `$HOME` symlinks (`.gitconfig`,
/// `.ssh/config`, `~/bin/*`, systemd user units, ...) into it, and a later
/// routine cleanup silently orphaned all of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalSymlinkWarning {
    pub worker_name: String,
    pub path: PathBuf,
    pub links: Vec<ExternalSymlink>,
}

/// Outcome of attempting a non-force shutdown of a single worker worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoveOutcome {
    /// Worker wasn't tracked by the manager (no worktree in the map).
    NotTracked,
    /// Worktree was clean and has been removed; branch deleted best-effort.
    Removed,
    /// Removed as above, after unpushed commits were kept on rescue refs
    /// (cas-2879). The caller must say where.
    RemovedPreserved(Vec<RescuedWork>),
    /// Worktree had uncommitted work; left on disk for deferred salvage.
    DirtyDeferred(DirtyWorktreeWarning),
    /// Live external symlinks resolve into the worktree; left on disk so
    /// nothing goes dangling (cas-df97).
    ExternalSymlinksBlocked(ExternalSymlinkWarning),
}

/// Result of `cleanup_workers` — what was removed, what was deferred as
/// dirty, and what was blocked by live external symlinks.
#[derive(Debug, Clone, Default)]
pub struct CleanupReport {
    pub cleaned: Vec<String>,
    pub dirty_deferred: Vec<DirtyWorktreeWarning>,
    pub external_symlinks_blocked: Vec<ExternalSymlinkWarning>,
    /// cas-2879: work kept on rescue refs before removal, by worker.
    pub rescued: Vec<(String, RescuedWork)>,
    /// cas-2879: worktrees kept because their work could not be preserved.
    pub rescue_failed: Vec<(String, String)>,
}

/// cas-2879: before a worker's worktree and branch are removed, keep every
/// commit on no remote (and, with `include_dirty`, every uncommitted file)
/// on a rescue ref. An error means the teardown must not go ahead.
pub fn rescue_before_teardown(
    git: &GitOperations,
    worker_name: &str,
    worktree: &crate::types::Worktree,
    include_dirty: bool,
) -> Result<Vec<RescuedWork>, GitError> {
    let mut revs = Vec::new();
    if worktree.path.exists() {
        revs.push((GitOperations::new(worktree.path.clone()).ref_sha("HEAD")?, include_dirty));
    }
    if let Some(tip) = git.resolve_commit(&format!("refs/heads/{}", worktree.branch)) {
        if revs.iter().all(|(rev, _)| rev != &tip) {
            revs.push((tip, false));
        }
    }
    let mut rescued = Vec::new();
    for (rev, dirty) in revs {
        let worktree_path = dirty.then_some(worktree.path.as_path());
        rescued.extend(git.rescue_unpushed_work(
            worker_name,
            Some(&worktree.branch),
            &rev,
            worktree_path,
        )?);
    }
    Ok(rescued)
}

impl WorktreeManager {
    fn worker_repo_root(&self, worker_name: &str) -> PathBuf {
        self.worker_repo_roots
            .get(worker_name)
            .cloned()
            .unwrap_or_else(|| self.repo_root.clone())
    }

    fn worker_git(&self, worker_name: &str) -> GitOperations {
        GitOperations::new(self.worker_repo_root(worker_name))
    }

    /// External-link guard shared by every manager-owned worktree deletion.
    /// `$HOME` links and primary-checkout `node_modules` links have different
    /// roots, so keep their scans separate and combine their named evidence.
    fn inbound_symlinks(
        &self,
        worktree_path: &std::path::Path,
        repo_root: &std::path::Path,
    ) -> Vec<ExternalSymlink> {
        let mut links = scan_external_symlinks_into(worktree_path);
        links.extend(scan_project_node_modules_symlinks_into(
            worktree_path,
            repo_root,
        ));
        links
    }

    fn repo_root_for_worktree(path: &std::path::Path) -> Option<PathBuf> {
        let output = crate::bounded_process::Command::new("git")
            .args(["-C", path.to_str()?, "rev-parse", "--git-common-dir"])
            .output()
            .ok()
            .filter(|output| output.status.success())?;
        let common = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim().to_string());
        let common = if common.is_absolute() {
            common
        } else {
            path.join(common)
        };
        common
            .canonicalize()
            .ok()
            .and_then(|common| common.parent().map(Path::to_path_buf))
    }

    /// Calculate the worktree path for a factory worker
    pub fn worktree_path_for_worker(&self, worker_name: &str) -> PathBuf {
        self.worktree_root().join(worker_name)
    }

    /// Calculate the branch name for a factory worker
    pub fn branch_name_for_worker(&self, worker_name: &str) -> String {
        format!("factory/{worker_name}")
    }

    /// Check if a worktree exists for a worker
    pub fn worktree_exists_for_worker(&self, worker_name: &str) -> bool {
        let path = self.worktree_path_for_worker(worker_name);
        path.exists()
    }

    /// The branch a worker's worktree is cut from and merges back into: the
    /// checkout's branch, or the trunk when its HEAD is detached.
    fn parent_branch_for_worker(&self) -> WorktreeResult<String> {
        let branch = self.git.current_branch()?;
        if branch != "HEAD" {
            return Ok(branch);
        }
        Ok(Config::configured_epic_base_branch(&self.repo_root).map_or_else(|| self.git.default_branch(), Ok)?)
    }

    /// Create a worktree for a factory worker
    pub fn create_for_worker(&mut self, worker_name: &str) -> WorktreeResult<Worktree> {
        if self.context.is_worktree {
            return Err(WorktreeError::AlreadyInWorktree);
        }

        let worktree_path = self.worktree_path_for_worker(worker_name);
        let branch_name = self.branch_name_for_worker(worker_name);
        let parent_branch = self.parent_branch_for_worker()?;
        let resolved = self
            .git
            .resolve_fresh_base(&parent_branch)
            .map_err(WorktreeError::Git)?;

        if let Some(parent) = worktree_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        self.git
            .create_worktree(&worktree_path, &branch_name, Some(&resolved.branch_ref))?;

        let _ = self.git.mark_config_skip_worktree(&worktree_path);
        provision_worker_project_config(&self.repo_root, &worktree_path, worker_name);

        let worktree = Worktree::new(
            Worktree::generate_id(),
            branch_name,
            parent_branch,
            worktree_path,
        );

        self.workers
            .insert(worker_name.to_string(), worktree.clone());
        self.worker_repo_roots
            .insert(worker_name.to_string(), self.repo_root.clone());

        Ok(worktree)
    }

    /// Create a worktree for a factory worker from a specific parent branch
    pub fn create_for_worker_from(
        &mut self,
        worker_name: &str,
        parent_branch: &str,
    ) -> WorktreeResult<Worktree> {
        if self.context.is_worktree {
            return Err(WorktreeError::AlreadyInWorktree);
        }

        let worktree_path = self.worktree_path_for_worker(worker_name);
        let branch_name = self.branch_name_for_worker(worker_name);
        let resolved = self
            .git
            .resolve_fresh_base(parent_branch)
            .map_err(WorktreeError::Git)?;

        if let Some(parent) = worktree_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        self.git
            .create_worktree(&worktree_path, &branch_name, Some(&resolved.branch_ref))?;

        let _ = self.git.mark_config_skip_worktree(&worktree_path);
        provision_worker_project_config(&self.repo_root, &worktree_path, worker_name);

        let worktree = Worktree::new(
            Worktree::generate_id(),
            branch_name,
            parent_branch.to_string(),
            worktree_path,
        );

        self.workers
            .insert(worker_name.to_string(), worktree.clone());
        self.worker_repo_roots
            .insert(worker_name.to_string(), self.repo_root.clone());

        Ok(worktree)
    }

    /// Ensure a worktree exists for a worker (idempotent)
    pub fn ensure_worker_worktree(&mut self, worker_name: &str) -> WorktreeResult<&Worktree> {
        if self.workers.contains_key(worker_name) {
            return self.worker_ref(worker_name);
        }

        let worktree_path = self.worktree_path_for_worker(worker_name);
        if worktree_path.exists() {
            let _ = self.git.mark_config_skip_worktree(&worktree_path);
            let _ = self.git.init_submodules(&worktree_path);
            provision_worker_project_config(&self.repo_root, &worktree_path, worker_name);

            let branch_name = self.branch_name_for_worker(worker_name);
            let parent_branch = self.parent_branch_for_worker()?;

            let worktree = Worktree::new(
                Worktree::generate_id(),
                branch_name,
                parent_branch,
                worktree_path,
            );
            self.workers.insert(worker_name.to_string(), worktree);
            self.worker_repo_roots
                .insert(worker_name.to_string(), self.repo_root.clone());
            return self.worker_ref(worker_name);
        }

        self.create_for_worker(worker_name)?;
        self.worker_ref(worker_name)
    }

    /// Ensure a worktree exists for a worker from a specific parent branch (idempotent)
    pub fn ensure_worker_worktree_from(
        &mut self,
        worker_name: &str,
        parent_branch: &str,
    ) -> WorktreeResult<&Worktree> {
        if self.workers.contains_key(worker_name) {
            return self.worker_ref(worker_name);
        }

        let worktree_path = self.worktree_path_for_worker(worker_name);
        if worktree_path.exists() {
            let _ = self.git.mark_config_skip_worktree(&worktree_path);
            let _ = self.git.init_submodules(&worktree_path);
            provision_worker_project_config(&self.repo_root, &worktree_path, worker_name);

            let branch_name = self.branch_name_for_worker(worker_name);

            let worktree = Worktree::new(
                Worktree::generate_id(),
                branch_name,
                parent_branch.to_string(),
                worktree_path,
            );
            self.workers.insert(worker_name.to_string(), worktree);
            self.worker_repo_roots
                .insert(worker_name.to_string(), self.repo_root.clone());
            return self.worker_ref(worker_name);
        }

        self.create_for_worker_from(worker_name, parent_branch)?;
        self.worker_ref(worker_name)
    }

    /// Get worker working directories for MuxConfig
    pub fn worker_cwds(&self) -> HashMap<String, PathBuf> {
        self.workers
            .iter()
            .filter(|(_, wt)| wt.path.exists())
            .map(|(name, wt)| (name.clone(), wt.path.clone()))
            .collect()
    }

    /// Get a worker's worktree if it exists
    pub fn get_worker(&self, worker_name: &str) -> Option<&Worktree> {
        self.workers.get(worker_name)
    }

    /// Register a worktree that was created externally.
    pub fn register_worktree(&mut self, worker_name: &str, worktree: Worktree) {
        let repo_root = Self::repo_root_for_worktree(&worktree.path)
            .unwrap_or_else(|| self.repo_root.clone());
        self.workers.insert(worker_name.to_string(), worktree);
        self.worker_repo_roots
            .insert(worker_name.to_string(), repo_root);
    }

    /// Get a reference to the git operations wrapper
    pub fn git(&self) -> &GitOperations {
        &self.git
    }

    /// Cleanup worker worktrees.
    ///
    /// With `force = true`, every tracked worktree is removed regardless of
    /// state. With `force = false`, dirty worktrees are left on disk and
    /// reported via [`CleanupReport::dirty_deferred`] so the caller can warn
    /// the operator — callers must no longer silently treat dirty trees as
    /// "removed and forgotten".
    // gate-audit[force]: bypass G-138 Caller-visible cleanup tags accepted dirty removals.
    // gate-audit[accepted_by]: execute_cleanup
    pub fn cleanup_workers(&mut self, force: bool) -> WorktreeResult<CleanupReport> {
        let mut report = CleanupReport::default();

        let worker_names: Vec<String> = self.workers.keys().cloned().collect();

        for name in worker_names {
            if let Some(mut worktree) = self.workers.remove(&name) {
                let repo_root = self.worker_repo_root(&name);
                let git = self.worker_git(&name);
                // cas-df97: live external symlinks block regardless of
                // `force` — force means "bypass git dirty-tree protection",
                // not "I'm aware this will orphan $HOME symlinks".
                if worktree.path.exists() {
                    let links = self.inbound_symlinks(&worktree.path, &repo_root);
                    if !links.is_empty() {
                        report
                            .external_symlinks_blocked
                            .push(ExternalSymlinkWarning {
                                worker_name: name.clone(),
                                path: worktree.path.clone(),
                                links,
                            });
                        self.workers.insert(name, worktree);
                        continue;
                    }
                }

                if !force && worktree.path.exists() {
                    let file_count = git.uncommitted_file_count(&worktree.path).unwrap_or(0);
                    if file_count > 0 {
                        report.dirty_deferred.push(DirtyWorktreeWarning {
                            worker_name: name.clone(),
                            path: worktree.path.clone(),
                            file_count,
                        });
                        self.workers.insert(name, worktree);
                        continue;
                    }
                }

                match rescue_before_teardown(&git, &name, &worktree, force) {
                    Ok(rescued) => report
                        .rescued
                        .extend(rescued.into_iter().map(|work| (name.clone(), work))),
                    Err(error) => {
                        report.rescue_failed.push((name.clone(), error.to_string()));
                        self.workers.insert(name, worktree);
                        continue;
                    }
                }

                if worktree.path.exists() {
                    let _ = git.remove_worktree(&worktree.path, force);
                }

                let _ = git.delete_branch(&worktree.branch, true);

                worktree.mark_abandoned();
                worktree.mark_removed();

                report.cleaned.push(name.clone());
                self.worker_repo_roots.remove(&name);
            }
        }

        Ok(report)
    }

    /// Remove a single worker's worktree
    // gate-audit[force]: bypass G-138 Caller-visible cleanup tags accepted dirty removals.
    // gate-audit[accepted_by]: execute_cleanup
    pub fn remove_worker(&mut self, worker_name: &str, force: bool) -> WorktreeResult<()> {
        if let Some(mut worktree) = self.workers.remove(worker_name) {
            let repo_root = self.worker_repo_root(worker_name);
            let git = self.worker_git(worker_name);
            // cas-df97: live external symlinks block regardless of `force`
            // — see the identical guard in cleanup_workers.
            if worktree.path.exists() {
                let links = self.inbound_symlinks(&worktree.path, &repo_root);
                if !links.is_empty() {
                    let warning = ExternalSymlinkWarning {
                        worker_name: worker_name.to_string(),
                        path: worktree.path.clone(),
                        links,
                    };
                    self.workers.insert(worker_name.to_string(), worktree);
                    return Err(WorktreeError::ExternalSymlinksDetected(warning));
                }
            }

            // cas-006c: named-path classification, not a raw "any porcelain
            // output" check — see GitOperations::classify_dirty_status.
            // will_remove=true always: remove_worker unconditionally deletes
            // the worktree directory when it exists, so untracked files
            // must block exactly like tracked ones (supervisor review
            // finding cas-006c — untracked-only debris is destroyed, not
            // preserved, by an actual removal).
            if !force && worktree.path.exists() {
                if let Err(e) = self.reject_or_warn_on_dirty(&git, &worktree.path, true) {
                    self.workers.insert(worker_name.to_string(), worktree);
                    return Err(e);
                }
            }

            // cas-006c: force=true unconditionally at the git layer — by
            // this point either the caller forced past our dirty-check gate
            // above, or `reject_or_warn_on_dirty(path, true)` already vetted
            // the tree as safe to remove (blocking on untracked too, not
            // just tracked changes).
            match rescue_before_teardown(&git, worker_name, &worktree, true) {
                Ok(rescued) => {
                    for work in rescued {
                        tracing::warn!(worker = worker_name, "{}", work.describe());
                    }
                }
                Err(error) => {
                    self.workers.insert(worker_name.to_string(), worktree);
                    return Err(WorktreeError::Git(GitError::CommandFailed(format!(
                        "worktree kept: could not preserve its unpushed work first: {error}"
                    ))));
                }
            }

            if worktree.path.exists() {
                git.remove_worktree(&worktree.path, true)?;
            }

            let _ = git.delete_branch(&worktree.branch, true);

            worktree.mark_abandoned();
            worktree.mark_removed();
            self.worker_repo_roots.remove(worker_name);
        }

        Ok(())
    }

    /// Attempt to remove a single worker's worktree on graceful shutdown.
    ///
    /// Non-force semantics: clean trees are removed and the branch is deleted
    /// best-effort; dirty trees are left on disk and described in
    /// [`RemoveOutcome::DirtyDeferred`] so the caller can warn and mark the
    /// worker for later salvage. Callers who need to force-remove a dirty
    /// tree should use [`WorktreeManager::remove_worker`] with `force = true`.
    pub fn attempt_remove_worker(&mut self, worker_name: &str) -> WorktreeResult<RemoveOutcome> {
        let Some(plan) = self.worker_removal_plan(worker_name) else {
            return Ok(RemoveOutcome::NotTracked);
        };
        let outcome = remove_worker_worktree_io(&self.repo_root.join(".cas"), &plan);
        if matches!(outcome, Ok(RemoveOutcome::Removed | RemoveOutcome::RemovedPreserved(_))) {
            self.forget_worker(worker_name);
        }
        outcome
    }

    /// cas-58a3: what removing `worker_name`'s worktree needs, read from
    /// memory only, so the I/O ([`remove_worker_worktree_io`]) can run off
    /// the daemon loop. `None` when the worker is not tracked.
    pub fn worker_removal_plan(&self, worker_name: &str) -> Option<WorkerRemovalPlan> {
        let worktree = self.workers.get(worker_name)?.clone();
        Some(WorkerRemovalPlan {
            worker_name: worker_name.to_string(),
            worktree,
            repo_root: self.worker_repo_root(worker_name),
        })
    }

    /// cas-58a3: drop a worker whose worktree [`remove_worker_worktree_io`]
    /// removed from this manager's tracking.
    pub fn forget_worker(&mut self, worker_name: &str) {
        self.workers.remove(worker_name);
        self.worker_repo_roots.remove(worker_name);
    }
}

/// cas-58a3: one worker's worktree as [`WorktreeManager::attempt_remove_worker`]
/// sees it.
#[derive(Debug, Clone)]
pub struct WorkerRemovalPlan {
    pub worker_name: String,
    pub worktree: Worktree,
    pub repo_root: PathBuf,
}

/// cas-58a3: the I/O of [`WorktreeManager::attempt_remove_worker`]. A clean
/// tree is removed and its branch deleted best effort; a tree with live
/// external symlinks or uncommitted files is kept and described. The caller
/// forgets the worker only on [`RemoveOutcome::Removed`].
pub fn remove_worker_worktree_io(
    cas_root: &Path,
    plan: &WorkerRemovalPlan,
) -> WorktreeResult<RemoveOutcome> {
    let worktree = &plan.worktree;
    let git = GitOperations::new(plan.repo_root.clone());
    if worktree.path.exists() {
        integration::ensure_worktree_unused_by_shared_servers(cas_root, &worktree.path)?;
        // cas-df97: live external symlinks block regardless of dirty
        // state — this is the actual production path
        // (finalize_worker_worktree) that the reported incident went
        // through.
        let mut links = scan_external_symlinks_into(&worktree.path);
        links.extend(scan_project_node_modules_symlinks_into(
            &worktree.path,
            &plan.repo_root,
        ));
        if !links.is_empty() {
            return Ok(RemoveOutcome::ExternalSymlinksBlocked(ExternalSymlinkWarning {
                worker_name: plan.worker_name.clone(),
                path: worktree.path.clone(),
                links,
            }));
        }

        // cas-2ffe (GH #915): a worker that just died can leave the tree
        // mid-write (an index.lock, a half-written .git file). A failed
        // `git status` is no evidence of a clean tree, so the tree is kept
        // and tracked, and the caller reports the failure.
        let file_count = git.uncommitted_file_count(&worktree.path)?;
        if file_count > 0 {
            return Ok(RemoveOutcome::DirtyDeferred(DirtyWorktreeWarning {
                worker_name: plan.worker_name.clone(),
                path: worktree.path.clone(),
                file_count,
            }));
        }
    }

    // cas-2879: a clean tree can still hold commits on no remote; deleting
    // its branch stranded them (QA cas-881f). Keep them first, or keep all.
    let rescued = rescue_before_teardown(&git, &plan.worker_name, worktree, false).map_err(|error| {
        WorktreeError::Git(GitError::CommandFailed(format!(
            "worktree kept: could not preserve its unpushed commits first: {error}"
        )))
    })?;
    if worktree.path.exists() {
        git.remove_worktree(&worktree.path, false)?;
    }

    let _ = git.delete_branch(&worktree.branch, true);
    Ok(if rescued.is_empty() {
        RemoveOutcome::Removed
    } else {
        RemoveOutcome::RemovedPreserved(rescued)
    })
}
