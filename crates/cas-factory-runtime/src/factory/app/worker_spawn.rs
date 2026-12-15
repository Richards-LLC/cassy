use super::*;

/// Worktree preparation data (can be sent to background thread)
#[derive(serde::Serialize, serde::Deserialize)]
pub struct WorktreePrep {
    pub worktree_path: PathBuf,
    pub branch_name: String,
    /// Logical parent of this worker's branch — always a *local* branch name,
    /// because it doubles as the merge-back target.
    pub parent_branch: String,
    /// cas-d897 (GH #146): the commit-ish the worktree is actually cut from,
    /// when it must differ from `parent_branch`. Set when `origin/<parent>` is
    /// strictly ahead of the stale local ref, so the worker starts on the
    /// fetched tip instead of silently building on old history. `None` means
    /// "cut from `parent_branch`", the ordinary case.
    pub base_ref: Option<String>,
    pub repo_root: PathBuf,
    pub cas_dir: PathBuf,
}

/// Data needed to spawn a worker (phase 1 output, can be sent to background thread)
#[derive(serde::Serialize, serde::Deserialize)]
pub struct WorkerSpawnPrep {
    pub worker_name: String,
    pub worktree_info: Option<WorktreePrep>,
    /// cas-ecf7 (GH #118): spawn-time warnings about the resolved base ref
    /// (stale relative to trunk/remote, or not containing the focused epic).
    /// The daemon drains these into the spawn audit trail and the supervisor's
    /// inbox so a worker cut from old history is never a silent event.
    pub warnings: Vec<String>,
    /// cas-7587 (GH #122): one line naming the resolved worktree base and why
    /// it won (task's epic branch / pinned focus / trunk). Informational, not
    /// an error: the daemon writes it to the spawn audit trail so a supervisor
    /// can always see which epic's history a worker was cut from. `None` for
    /// non-isolated spawns (no worktree, no base to resolve).
    pub base_provenance: Option<String>,
}

/// Result of background worktree preparation (phase 2 output)
#[derive(serde::Serialize, serde::Deserialize)]
pub struct WorkerSpawnResult {
    pub worker_name: String,
    pub cwd: PathBuf,
    pub cas_root: Option<PathBuf>,
    pub worktree: Option<Worktree>,
    /// True only when this spawn invocation created the worktree on disk.
    /// Cancellation cleanup must not delete a pre-existing reused worktree.
    pub worktree_created: bool,
    /// Hardlink counts from the immutable Cargo baseline used by this spawn.
    /// `None` means the target was reused, seeding was disabled/unavailable,
    /// or the worker was non-isolated.
    pub target_seed: Option<TargetSeedStats>,
    /// Warning emitted when a usable seed is older than the configured age.
    /// This is carried out of background preparation so the daemon can put it
    /// in the normal spawn warning audit/inbox path.
    pub target_seed_warning: Option<String>,
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct SpawnAdmissionError(String);

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static SPAWN_AVAILABLE_BYTES_FOR_TEST: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

#[cfg(any(test, feature = "test-support"))]
pub(in crate::factory) fn with_spawn_available_bytes_for_test<T>(available: u64, run: impl FnOnce() -> T) -> T {
    struct Restore(Option<u64>);
    impl Drop for Restore {
        fn drop(&mut self) {
            SPAWN_AVAILABLE_BYTES_FOR_TEST.set(self.0);
        }
    }
    let _restore = Restore(SPAWN_AVAILABLE_BYTES_FOR_TEST.replace(Some(available)));
    run()
}

pub(super) fn admit_worker_spawn(worktree_path: &Path, min_free_gib: u32) -> anyhow::Result<()> {
    if min_free_gib == 0 {
        return Ok(());
    }
    // cas-3f93: build output is what fills a disk. When `[factory]
    // scratch_root` relocates the worker target, its filesystem is measured
    // first; the checkout's own filesystem still has to hold the sources.
    let target = crate::factory_scratch::worker_target_dir(worktree_path);
    if crate::factory_scratch::is_relocated(worktree_path, &target) {
        admit_spawn_filesystem(&target, min_free_gib)?;
    }
    admit_spawn_filesystem(worktree_path, min_free_gib)
}

fn admit_spawn_filesystem(worktree_path: &Path, min_free_gib: u32) -> anyhow::Result<()> {
    // The target path may not exist yet or may be on a separate mount.
    let mut filesystem_path = worktree_path;
    while !filesystem_path.exists() {
        filesystem_path = filesystem_path.parent().ok_or_else(|| {
            SpawnAdmissionError(format!(
                "spawn_disk_floor: no existing ancestor for {}",
                worktree_path.display()
            ))
        })?;
    }
    let available = crate::fs_space::fs_space(filesystem_path)
        .map_err(|error| {
            SpawnAdmissionError(format!(
                "spawn_disk_floor: cannot inspect available space at {}: {error}",
                worktree_path.display()
            ))
        })?
        .available_bytes;
    #[cfg(any(test, feature = "test-support"))]
    let available = SPAWN_AVAILABLE_BYTES_FOR_TEST.get().unwrap_or(available);
    let floor = u64::from(min_free_gib) * 1024 * 1024 * 1024;
    if available < floor {
        return Err(SpawnAdmissionError(format!(
            "spawn_disk_floor: {} has {available} available bytes, below factory.spawn_min_free_gib={min_free_gib} ({floor} bytes); free space or lower factory.spawn_min_free_gib before retrying",
            worktree_path.display()
        )).into());
    }
    Ok(())
}

/// cas-d741: a kept worktree on the worker's own task lane is reusable only
/// when no tracked change would ride into the new session and the lane has
/// not diverged from its pushed copy. Each refusal names the exact remedy.
fn ensure_task_lane_reusable(
    worker_name: &str,
    worktree_path: &std::path::Path,
    lane: &str,
) -> anyhow::Result<()> {
    let git = |args: &[&str]| {
        crate::bounded_process::Command::new("git")
            .args(args)
            .current_dir(worktree_path)
            .output()
    };
    let status = git(&["status", "--porcelain", "--untracked-files=no"])?;
    if !status.status.success() {
        anyhow::bail!(
            "Worker '{worker_name}': cannot inspect its kept worktree {} on '{lane}': {}",
            worktree_path.display(),
            String::from_utf8_lossy(&status.stderr).trim()
        );
    }
    if !status.stdout.is_empty() {
        let path = worktree_path.to_string_lossy();
        let [discard] =
            crate::worktree::GitOperations::git_remedies([&["-C", &path, "checkout", "--", "."]])
                .map_err(anyhow::Error::msg)?;
        let worker_name = crate::worktree::GitOperations::visible_git_label(worker_name);
        let lane = crate::worktree::GitOperations::visible_git_label(lane);
        anyhow::bail!(
            "Worker '{worker_name}': its kept worktree {} is on its task lane '{lane}' with \
             uncommitted tracked changes, so a new session cannot take it over. Commit them on \
             '{lane}' and push, or discard them with `{discard}`, then retry the \
             spawn.",
            crate::worktree::GitOperations::visible_git_label(&worktree_path.to_string_lossy()),
        );
    }
    let resolve = |reference: &str| {
        git(&["rev-parse", "--verify", "--quiet", reference])
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
    };
    let remote = format!("refs/remotes/origin/{lane}");
    if let (Some(local), Some(pushed)) = (resolve("HEAD"), resolve(&remote)) {
        let ancestor = |a: &str, b: &str| {
            git(&["merge-base", "--is-ancestor", a, b])
                .map(|output| output.status.success())
                .unwrap_or(false)
        };
        if !ancestor(&local, &pushed) && !ancestor(&pushed, &local) {
            let path = worktree_path.to_string_lossy();
            let origin_lane = format!("origin/{lane}");
            let [rebase, reset] = crate::worktree::GitOperations::git_remedies([
                &["-C", &path, "pull", "--rebase", "origin", lane],
                &["-C", &path, "reset", "--hard", &origin_lane],
            ])
            .map_err(anyhow::Error::msg)?;
            let lane = crate::worktree::GitOperations::visible_git_label(lane);
            let worker_name = crate::worktree::GitOperations::visible_git_label(worker_name);
            anyhow::bail!(
                "Worker '{worker_name}': its kept worktree {} is on its task lane '{lane}', \
                 which has diverged from origin/{lane} (local {}, origin {}). Reconcile it \
                 first: rebase onto the pushed lane with `{rebase}`, \
                 or keep the pushed lane with `{reset}`. Then retry \
                 the spawn.",
                worktree_path.display(),
                &local[..local.len().min(12)],
                &pushed[..pushed.len().min(12)],
            );
        }
    }
    Ok(())
}

impl WorkerSpawnPrep {
    /// Phase 2: Run the slow git operations (designed for spawn_blocking).
    pub fn run(self) -> anyhow::Result<WorkerSpawnResult> {
        self.run_for_task(None)
    }

    pub fn run_for_task(self, task_id: Option<&str>) -> anyhow::Result<WorkerSpawnResult> {
        if let Some(wt) = self.worktree_info {
            use crate::worktree::GitOperations;

            // Admit every isolated spawn before reuse, checkout or target seeding.
            let min_free_gib = crate::config::Config::load(&wt.repo_root.join(".cas"))?
                .factory()
                .spawn_min_free_gib;
            admit_worker_spawn(&wt.worktree_path, min_free_gib)?;
            let git = GitOperations::new(wt.repo_root.clone());

            // Check if worktree already exists on disk (reuse from previous session)
            if wt.worktree_path.exists() {
                // STEP 2 (cas-5232): Hard-error — validate that the existing path is a
                // *properly registered* git worktree on the expected branch before reusing
                // it.  Without this check a stale directory (left by a partial failed
                // `git worktree add`, or by a previous non-isolated session that happened
                // to create a same-named subdirectory) would pass the `exists()` test and
                // be returned as the worker's cwd.  Because the directory has no `.git`
                // file, `git` would then traverse upward to the main checkout and commit
                // on whatever branch `HEAD` points at there — typically `main`.
                //
                // The check runs `git rev-parse --abbrev-ref HEAD` in the worktree
                // directory itself (not in wt.repo_root).  In a valid worktree the
                // answer is the worktree's branch; in a plain directory git climbs to
                // the nearest ancestor repo and reports its HEAD instead.
                //
                // cas-30c6: the branch answer alone is forgeable. When the shared
                // checkout is itself parked on `factory/<name>` (the GH #120 /
                // cas-5bef shape), a stale plain directory *matches* the expected
                // branch while every git operation in it resolves to that shared
                // checkout — the exact misbinding of spawn request 1031. Prove the
                // full canonical binding (working-tree root AND branch) first and
                // fail the spawn closed, so no harness is ever started on it.
                crate::factory_isolation::verify_worker_worktree_binding(
                    &self.worker_name,
                    &wt.worktree_path,
                    Some(&wt.branch_name),
                )?;
                let wt_git = GitOperations::new(wt.worktree_path.clone());
                let mut reused_branch = wt.branch_name.clone();
                match wt_git.current_branch() {
                    Ok(ref actual_branch) if actual_branch == &wt.branch_name => {
                        // Valid — correct branch confirmed.
                        tracing::info!(
                            worker = %self.worker_name,
                            cwd = %wt.worktree_path.display(),
                            branch = %actual_branch,
                            reused = true,
                            "spawn prep: worktree validated on correct branch (reuse path)"
                        );
                    }
                    // cas-d741: `task start` moves a worker onto its own task
                    // lane, so a kept worktree is normally there. Reuse it in
                    // place, keeping the lane, unless it is dirty or diverged.
                    Ok(actual_branch)
                        if crate::factory_isolation::own_task_branch_task_id(
                                &self.worker_name,
                                &actual_branch,
                            )
                            .is_some() =>
                    {
                        ensure_task_lane_reusable(
                            &self.worker_name,
                            &wt.worktree_path,
                            &actual_branch,
                        )?;
                        tracing::info!(
                            worker = %self.worker_name,
                            cwd = %wt.worktree_path.display(),
                            branch = %actual_branch,
                            reused = true,
                            "spawn prep: kept worktree reused on its own task lane"
                        );
                        reused_branch = actual_branch;
                    }
                    Ok(actual_branch) => {
                        anyhow::bail!(
                            "Worker '{}': worktree {:?} exists but git reports branch '{}' \
                             (expected '{}'). Stale directory or branch mismatch — \
                             remove {:?} and retry.",
                            self.worker_name,
                            wt.worktree_path,
                            actual_branch,
                            wt.branch_name,
                            wt.worktree_path,
                        );
                    }
                    Err(e) => {
                        anyhow::bail!(
                            "Worker '{}': path {:?} exists but is not a valid git worktree \
                             (git current_branch failed: {}). Remove {:?} and retry.",
                            self.worker_name,
                            wt.worktree_path,
                            e,
                            wt.worktree_path,
                        );
                    }
                }

                let _ = git.init_submodules(&wt.worktree_path);
                prepare_worker_build_slot(&wt, task_id)?;
                // Ensure gitignored config is available (may be missing from prior run)
                crate::worktree::provision_worker_project_config(&wt.repo_root, &wt.worktree_path, &self.worker_name);
                // (Re-)install the worker commit/push guards on reuse — hooks may have
                // been removed if the main repo was cloned fresh (cas-bea2 LAYER 2).
                if let Err(e) = crate::factory::daemon::runtime::teams::TeamsManager::install_worker_pre_commit_hook(&wt.worktree_path) {
                    tracing::warn!("Failed to install worker pre-commit guard on reuse: {e}");
                }
                let worktree = Worktree::new(
                    Worktree::generate_id(),
                    reused_branch,
                    wt.parent_branch,
                    wt.worktree_path.clone(),
                );
                return Ok(WorkerSpawnResult {
                    worker_name: self.worker_name,
                    cwd: wt.worktree_path,
                    cas_root: Some(wt.cas_dir),
                    worktree: Some(worktree),
                    worktree_created: false,
                    target_seed: None,
                    target_seed_warning: None,
                });
            }

            // Create parent directory
            if let Some(parent) = wt.worktree_path.parent() {
                std::fs::create_dir_all(parent)?;
            }

            // Create git worktree (THE SLOW PART).
            // cas-d897 (GH #146): cut from `base_ref` when spawn resolution
            // found a fresher commit than the local parent branch's ref.
            let checkout_from = wt
                .base_ref
                .clone()
                .unwrap_or_else(|| wt.parent_branch.clone());
            git.create_worktree(&wt.worktree_path, &wt.branch_name, Some(&checkout_from))?;
            prepare_worker_build_slot(&wt, task_id)?;

            let mut target_seed = None;
            let mut target_seed_warning = None;
            if std::env::var("CAS_FACTORY_DISABLE_TARGET_SEED").as_deref() != Ok("1") {
                // A cross-repository worker keeps the session store as
                // `CAS_ROOT`, but its Cargo target must come from the target
                // repository's cache. Seeding the session cache here could
                // copy artifacts built for an unrelated project into the
                // target worktree.
                let build_cache_cas_dir = wt.repo_root.join(".cas");
                match seed_worker_target_from_baseline(&build_cache_cas_dir, &wt.worktree_path) {
                    Ok(Some(stats)) => {
                        tracing::info!(
                            worker = %self.worker_name,
                            snapshot = %stats.snapshot,
                            files = stats.files,
                            bytes = stats.bytes,
                            "spawn prep: seeded private Cargo target from quiescent baseline"
                        );
                        target_seed_warning = target_seed_staleness_warning(&stats);
                        target_seed = Some(stats);
                    }
                    Ok(None) => tracing::debug!(
                        worker = %self.worker_name,
                        "spawn prep: no worker Cargo target baseline available"
                    ),
                    Err(error) => {
                        tracing::warn!(
                            worker = %self.worker_name,
                            error = %error,
                            "spawn prep: worker Cargo target seed skipped"
                        );
                        // cas-3f93: a split scratch layout is an operator
                        // misconfiguration, not a routine cache miss.
                        if error
                            .downcast_ref::<crate::factory_scratch::CrossFilesystemSeed>()
                            .is_some()
                        {
                            target_seed_warning = Some(error.to_string());
                        }
                    }
                }
            }

            // STEP 1 (cas-5232): Log the resolved cwd immediately after worktree creation
            // so the daemon trace contains a clear record of which path each worker got.
            tracing::info!(
                worker = %self.worker_name,
                cwd = %wt.worktree_path.display(),
                branch = %wt.branch_name,
                parent = %wt.parent_branch,
                cut_from = %checkout_from,
                reused = false,
                "spawn prep: new worktree created — cwd resolved"
            );

            // Symlink .mcp.json and .claude/ so workers get MCP access
            crate::worktree::provision_worker_project_config(&wt.repo_root, &wt.worktree_path, &self.worker_name);

            // Install worker commit/push guards (cas-bea2/cas-07bb LAYER 2) —
            // hard backstops that block protected commits and off-branch pushes
            // even via raw `git` invocations that bypass the PreToolUse hook.
            // Non-fatal: LAYER 1 + LAYER 3 cover model-visible and SessionStart paths.
            if let Err(e) = crate::factory::daemon::runtime::teams::TeamsManager::install_worker_pre_commit_hook(&wt.worktree_path) {
                tracing::warn!("Failed to install worker pre-commit guard: {e}");
            }

            let worktree = Worktree::new(
                Worktree::generate_id(),
                wt.branch_name,
                wt.parent_branch,
                wt.worktree_path.clone(),
            );

            Ok(WorkerSpawnResult {
                worker_name: self.worker_name,
                cwd: wt.worktree_path,
                cas_root: Some(wt.cas_dir),
                worktree: Some(worktree),
                worktree_created: true,
                target_seed,
                target_seed_warning,
            })
        } else {
            // Non-isolated worker: cwd is wherever the daemon process is running.
            // STEP 1 (cas-5232): Log so this path is distinguishable from the
            // isolated paths in the trace.
            let cwd = std::env::current_dir()?;
            let min_free_gib = crate::config::Config::load(&cwd.join(".cas"))?
                .factory()
                .spawn_min_free_gib;
            admit_worker_spawn(&cwd, min_free_gib)?;
            tracing::info!(
                worker = %self.worker_name,
                cwd = %cwd.display(),
                isolated = false,
                "spawn prep: non-isolated worker — sharing process cwd"
            );
            // cas-10c8: a non-isolated worker shares the project's store; it
            // is rooted there so Claude MCP isolation can provision it.
            let cas_root = crate::store::find_cas_root_from(&cwd).ok();
            Ok(WorkerSpawnResult {
                worker_name: self.worker_name,
                cwd,
                cas_root,
                worktree: None,
                worktree_created: false,
                target_seed: None,
                target_seed_warning: None,
            })
        }
    }
}

fn prepare_worker_build_slot(wt: &WorktreePrep, task_id: Option<&str>) -> anyhow::Result<()> {
    #[cfg(unix)]
    if wt.worktree_path.join("Cargo.toml").is_file()
        && let Some(root) = cas_types::factory_scratch::managed_worktree_store(&wt.worktree_path)
        && root == wt.repo_root.join(".cas")
    {
        if let Some(task_id) = task_id {
            crate::factory_target_cache::retirement::prepare_task_slot_for_launch(root, &wt.worktree_path, task_id)?;
        } else {
            crate::factory_target_cache::owner::assign_slot(root, &wt.worktree_path, None)?;
        }
    }
    #[cfg(not(unix))]
    let _ = (wt, task_id);
    Ok(())
}

/// Post-spawn branch assertion for isolated workers (STEP 3, cas-5232).
///
/// Runs `git rev-parse --abbrev-ref HEAD` in the worker's assigned `cwd` and
/// verifies the result matches `expected_branch`.  If the cwd is the main
/// checkout (e.g., the supervisor's working tree) rather than the worker's
/// dedicated git worktree, git will report the *main checkout's* current branch
/// — not `factory/<name>` — and this function returns an error.  That lets the
/// daemon surface the bug before the worker has a chance to commit to the wrong
/// ref.
///
/// Called from `finish_worker_spawn` right after `mux.add_worker` succeeds so
/// we detect the bad cwd while the spawn is still observable.
pub fn verify_isolated_worker_branch(
    worker_name: &str,
    cwd: &std::path::Path,
    expected_branch: &str,
) -> anyhow::Result<()> {
    use crate::worktree::GitOperations;
    let git = GitOperations::new(cwd.to_path_buf());
    match git.current_branch() {
        Ok(actual_branch) => {
            if actual_branch == expected_branch {
                tracing::info!(
                    worker = %worker_name,
                    branch = %actual_branch,
                    cwd = %cwd.display(),
                    "post-spawn: worker cwd verified on correct branch"
                );
                Ok(())
            } else {
                // The cwd resolves to the wrong branch.  Most likely causes:
                //   (a) cmd.cwd() was applied to the wrong path,
                //   (b) the worktree directory exists but is not a registered git
                //       worktree (stale dir) and git traversed up to the main repo,
                //   (c) a Teams config.json cwd race caused Claude Code to adopt the
                //       supervisor's project directory.
                // See EPIC cas-073f for the full investigation.
                anyhow::bail!(
                    "ISOLATION BUG: worker '{}' cwd {:?} resolved to branch '{}' \
                     (expected '{}'). Worker will commit to the wrong ref. \
                     See EPIC cas-073f.",
                    worker_name,
                    cwd,
                    actual_branch,
                    expected_branch
                )
            }
        }
        Err(e) => anyhow::bail!(
            "post-spawn: could not verify git branch for worker '{}' in {:?}: {}",
            worker_name,
            cwd,
            e
        ),
    }
}
