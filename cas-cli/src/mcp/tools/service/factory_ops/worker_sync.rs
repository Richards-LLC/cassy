//! Worker worktree status, branch affinity, sync gates and worker clone sync.

use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct WorkerWorktreeStatus {
    pub(super) clone_path: Option<String>,
    pub(super) clone_info: String,
    pub(super) git_info: String,
}

/// Query-time worktree evidence that floors `worker_activity` underneath the
/// event and transcript feeds. A dirty snapshot is live evidence even when a
/// harness did not emit a corresponding `WorkerFileEdited` event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct WorkerActivityWorktreeSnapshot {
    pub(super) worker_name: String,
    pub(super) dirty_file_count: usize,
    pub(super) diffstat: String,
    pub(super) last_commit: String,
}

/// Whether `worker_activity` has no evidence to render at all. Kept pure so
/// the zero-event worktree floor cannot accidentally be omitted from the
/// early-empty branch during a future response refactor.
pub(super) fn worker_activity_has_no_rows(
    worker_event_count: usize,
    transcript_activity_count: usize,
    worktree_activity_count: usize,
    terminal_event_count: usize,
    dead_worker_count: usize,
) -> bool {
    worker_event_count == 0
        && transcript_activity_count == 0
        && worktree_activity_count == 0
        && terminal_event_count == 0
        && dead_worker_count == 0
}

/// cas-f53c: shared resolution for worker clone/worktree path used by both
/// `worker_status` and `sync_all_workers`.
///
/// Priority when a path exists on disk:
/// 1. `agent.metadata["clone_path"]` if present and exists
/// 2. Convention path `{cas_root}/worktrees/{worker_name}` if it exists
///
/// When nothing is on disk, returns `NotOnDisk` with the best candidate path
/// for messaging (metadata if set, else convention). Sync treats that as a
/// **retryable** skip (registration/provisioning lag), not a success.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::mcp::tools::service) enum WorkerClonePathResolve {
    /// Worktree path exists and is ready for git ops / status.
    Ready(std::path::PathBuf),
    /// No worktree on disk at metadata or convention path.
    NotOnDisk {
        candidate: std::path::PathBuf,
        /// True when `clone_path` metadata was set (even if the path is missing).
        had_metadata: bool,
    },
}

pub(in crate::mcp::tools::service) fn resolve_worker_clone_path(
    cas_root: &std::path::Path,
    agent: &cas_types::Agent,
) -> WorkerClonePathResolve {
    let metadata_path = agent
        .metadata
        .get("clone_path")
        .map(|s| std::path::PathBuf::from(s));
    let convention_path = cas_root.join("worktrees").join(&agent.name);

    if let Some(ref meta) = metadata_path {
        if meta.exists() {
            return WorkerClonePathResolve::Ready(meta.clone());
        }
    }
    if convention_path.exists() {
        return WorkerClonePathResolve::Ready(convention_path);
    }

    WorkerClonePathResolve::NotOnDisk {
        candidate: metadata_path.unwrap_or(convention_path),
        had_metadata: agent.metadata.contains_key("clone_path"),
    }
}

/// Human-readable skip reason for `sync_all_workers` when no worktree is ready.
/// Pure for unit testing (cas-f53c).
pub(super) fn sync_skip_reason_for_clone_resolve(
    worker_name: &str,
    resolve: &WorkerClonePathResolve,
) -> Option<String> {
    match resolve {
        WorkerClonePathResolve::Ready(_) => None,
        WorkerClonePathResolve::NotOnDisk {
            candidate,
            had_metadata: false,
        } => Some(format!(
            "{worker_name} (registration in progress or no worktree — retry sync after \
             isolate spawn completes; expected path: {})",
            candidate.display()
        )),
        WorkerClonePathResolve::NotOnDisk {
            candidate,
            had_metadata: true,
        } => Some(format!(
            "{worker_name} (clone path not found: {} — retry if spawn still provisioning)",
            candidate.display()
        )),
    }
}

#[cfg(test)]
pub(super) fn collect_worker_worktree_status(
    cas_root: &std::path::Path,
    agent: &cas_types::Agent,
    task: Option<&cas_types::Task>,
) -> WorkerWorktreeStatus {
    collect_worker_worktree_status_with_gh(cas_root, agent, task, std::path::Path::new("gh"))
}

pub(super) fn collect_worker_worktree_status_with_gh(
    cas_root: &std::path::Path,
    agent: &cas_types::Agent,
    task: Option<&cas_types::Task>,
    gh_program: &std::path::Path,
) -> WorkerWorktreeStatus {
    match resolve_worker_clone_path(cas_root, agent) {
        WorkerClonePathResolve::Ready(path) => {
            let clone_path = path.display().to_string();
            let mut gs = collect_worker_git_status_with_gh(&path, gh_program);
            if let Some(task) = task {
                apply_task_delivery_git_status_with_gh(
                    &path,
                    task,
                    &agent.name,
                    &mut gs,
                    gh_program,
                );
            }
            WorkerWorktreeStatus {
                clone_info: format!("\n    Clone: {clone_path}"),
                git_info: format_worker_git_status(&gs),
                clone_path: Some(clone_path),
            }
        }
        WorkerClonePathResolve::NotOnDisk { candidate, .. } => {
            let missing_path = candidate.display().to_string();
            WorkerWorktreeStatus {
                clone_info: format!("\n    Clone: {missing_path} [missing-worktree]"),
                git_info: "\n    git: missing-worktree".to_string(),
                clone_path: Some(missing_path),
            }
        }
    }
}

pub(super) async fn collect_worker_worktree_status_with_timeout(
    cas_root: &std::path::Path,
    agent: &cas_types::Agent,
    task: Option<&cas_types::Task>,
    timeout: std::time::Duration,
    gh_program: &std::path::Path,
) -> WorkerWorktreeStatus {
    let fallback = worker_worktree_status_timeout_fallback(cas_root, agent);
    let failure_fallback =
        worker_worktree_status_fallback(cas_root, agent, "status lookup failed");
    let cas_root = cas_root.to_path_buf();
    let agent = agent.clone();
    let task = task.cloned();
    let gh_program = gh_program.to_path_buf();
    let worktree_status = tokio::task::spawn_blocking(move || {
        collect_worker_worktree_status_with_gh(
            &cas_root,
            &agent,
            task.as_ref(),
            &gh_program,
        )
    });

    match tokio::time::timeout(timeout, worktree_status).await {
        Ok(Ok(status)) => status,
        Ok(Err(_)) => failure_fallback,
        Err(_) => fallback,
    }
}

pub(super) fn worker_worktree_status_timeout_fallback(
    cas_root: &std::path::Path,
    agent: &cas_types::Agent,
) -> WorkerWorktreeStatus {
    worker_worktree_status_fallback(cas_root, agent, "status lookup timed out")
}

pub(super) fn worker_worktree_status_fallback(
    cas_root: &std::path::Path,
    agent: &cas_types::Agent,
    reason: &'static str,
) -> WorkerWorktreeStatus {
    match resolve_worker_clone_path(cas_root, agent) {
        WorkerClonePathResolve::Ready(path) => {
            let clone_path = path.display().to_string();
            WorkerWorktreeStatus {
                clone_info: format!("\n    Clone: {clone_path}"),
                git_info: format!("\n    git: {reason}\n    PR: unknown ({reason})"),
                clone_path: Some(clone_path),
            }
        }
        WorkerClonePathResolve::NotOnDisk { candidate, .. } => {
            let missing_path = candidate.display().to_string();
            WorkerWorktreeStatus {
                clone_info: format!("\n    Clone: {missing_path} [missing-worktree]"),
                git_info: "\n    git: missing-worktree".to_string(),
                clone_path: Some(missing_path),
            }
        }
    }
}

/// The worker checkout can still point at an older lane after the task was
/// delivered on `factory/<worker>-<task>`. Measure the bound delivery instead.
#[cfg(test)]
pub(super) fn apply_task_delivery_git_status(
    repo: &std::path::Path,
    task: &cas_types::Task,
    worker: &str,
    status: &mut WorkerGitStatus,
) {
    apply_task_delivery_git_status_with_gh(
        repo,
        task,
        worker,
        status,
        std::path::Path::new("gh"),
    );
}

pub(super) fn apply_task_delivery_git_status_with_gh(
    repo: &std::path::Path,
    task: &cas_types::Task,
    worker: &str,
    status: &mut WorkerGitStatus,
    gh_program: &std::path::Path,
) {
    let branch = task.deliverables.parked_branch.clone().unwrap_or_else(|| {
        crate::mcp::tools::core::task::lifecycle::close_ops::close_measured_factory_branch(
            repo, task, worker,
        )
    });
    let tip_ref = task.deliverables.factory_branch_anchor.as_deref().unwrap_or(&branch);
    let Ok(tip) = run_git(repo, &["rev-parse", "--verify", &format!("{tip_ref}^{{commit}}")]) else {
        return;
    };
    let base = task.deliverables.work_target.as_ref()
        .map(|target| target.target_branch.as_str())
        .filter(|branch| !branch.is_empty())
        .unwrap_or(&status.base_branch)
        .to_owned();
    let Some((behind, ahead)) = left_right_counts(repo, &base, &tip) else {
        return;
    };
    // cas-2879: the real HEAD, dirty state and push state stay on the git:
    // line. On the delivery branch, ahead/behind follow HEAD against the
    // task target; the anchor is reported beside it, never instead of it.
    if branch == status.branch {
        if let Some((behind, ahead)) = left_right_counts(repo, &base, "HEAD") {
            status.base_branch = base.clone();
            status.behind = behind;
            status.ahead = ahead;
        }
    } else {
        let pushed_ref = format!("origin/{branch}");
        let pushed_ref = if run_git(repo, &["rev-parse", "--verify", &format!("refs/remotes/{pushed_ref}")]).is_ok() {
            pushed_ref
        } else {
            "none".to_string()
        };
        status.pr_url = collect_worker_pr_url(repo, &branch, &pushed_ref, gh_program);
    }
    let head_past_tip = run_git(repo, &["merge-base", "--is-ancestor", &tip, "HEAD"])
        .is_ok()
        .then(|| left_right_counts(repo, &tip, "HEAD").map(|(_, past)| past))
        .flatten();
    status.delivery = Some(TaskDeliveryGit {
        branch,
        tip,
        ahead,
        behind,
        base_branch: base,
        head_past_tip,
    });
}

/// Gather the live dirty-worktree floor for `worker_activity`.
///
/// This uses the same clone resolution and git-status collector as
/// `worker_status`. It intentionally returns no row for a clean or unavailable
/// worktree; absence is not manufactured into activity.
pub(super) fn collect_worker_activity_worktree_snapshot(
    cas_root: &std::path::Path,
    agent: &cas_types::Agent,
) -> Option<WorkerActivityWorktreeSnapshot> {
    let WorkerClonePathResolve::Ready(path) = resolve_worker_clone_path(cas_root, agent) else {
        return None;
    };
    let git_status = collect_worker_git_status(&path);
    if git_status.dirty != Some(true) {
        return None;
    }

    let dirty_file_count = worker_scope_paths(&path).ok()?.len();
    if dirty_file_count == 0 {
        return None;
    }

    let diffstat = run_git(&path, &["diff", "--stat", "HEAD"])
        .ok()
        .filter(|stat| !stat.is_empty())
        .unwrap_or_else(|| "no tracked diffstat (untracked files may be present)".to_string());
    let last_commit = run_git(&path, &["log", "-1", "--format=%h %s"])
        .ok()
        .filter(|commit| !commit.is_empty())
        .unwrap_or_else(|| head_sha_for_display(&git_status.head_sha).to_string());

    Some(WorkerActivityWorktreeSnapshot {
        worker_name: agent.name.clone(),
        dirty_file_count,
        diffstat,
        last_commit,
    })
}

pub(super) fn format_worker_activity_worktree_snapshot(snapshot: &WorkerActivityWorktreeSnapshot) -> String {
    let diffstat = snapshot.diffstat.replace('\n', "\n    ");
    format!(
        "• {} - live worktree: {} dirty file{} (query-time snapshot; no event required)\n    diffstat: {}\n    last commit: {}\n",
        snapshot.worker_name,
        snapshot.dirty_file_count,
        if snapshot.dirty_file_count == 1 {
            ""
        } else {
            "s"
        },
        diffstat,
        snapshot.last_commit,
    )
}

/// Resolve a registered worker's concrete harness artifact using the same
/// clone-path fallback and harness-aware resolver as `worker_status`.
///
/// Factory agent rows created before clone-path metadata was persisted still
/// resolve through `{cas_root}/worktrees/{worker_name}`; message_status must
/// not silently lose rollout evidence for those legacy/live rows.
pub(crate) fn worker_transcript_path_for_agent(
    cas_root: &std::path::Path,
    agent: &cas_types::Agent,
) -> Option<std::path::PathBuf> {
    let clone_path = match resolve_worker_clone_path(cas_root, agent) {
        WorkerClonePathResolve::Ready(path) => path,
        WorkerClonePathResolve::NotOnDisk { candidate, .. } => candidate,
    };
    let cli = worker_cli_from_agent(agent);
    let session_id = agent.cc_session_id.as_deref().unwrap_or(&agent.id);
    worker_status_transcript_path_for_account(
        clone_path.to_str(),
        session_id,
        cli,
        agent.metadata.get("worker_account_dir").map(String::as_str),
    )
}

pub(super) fn run_git(path: &std::path::Path, args: &[&str]) -> std::result::Result<String, String> {
    let output = crate::bounded_process::Command::new("git")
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
pub(crate) fn worker_scope_paths(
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
    let output = crate::bounded_process::Command::new("git")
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

/// The integration branch a worker's task will actually be merged into
/// (cas-5884).
///
/// Sync rebases a worker's worktree onto a ref. If that ref is not the branch
/// the worker's task integrates into, the rebase grafts foreign commits onto
/// the factory branch and rewrites the worker's own already-merged commits —
/// which then read as "N commit(s) from this task not on <target>" at close
/// time, a false count that forces the `commit_receipt` escape hatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BranchAffinity {
    /// The task integrates into this named branch (parent epic branch, or an
    /// explicit `work_target.target_branch`).
    Branch(String),
    /// Standalone task: it integrates into the repository's trunk.
    Trunk,
    /// The worker holds no task, so sync has no affinity evidence and does not
    /// invent one.
    Unknown,
}

/// A worker's current task binding as far as sync is concerned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkerTaskBinding {
    /// Operator-facing task label (id, plus status for parked states).
    pub label: String,
    /// True for statuses whose commits must not be rewritten under the worker
    /// (`InProgress`, `AwaitingMerge`).
    pub blocks_rebase: bool,
    /// Branch this task's work integrates into.
    pub affinity: BranchAffinity,
}

/// Normalize a ref for affinity comparison: `refs/heads/x`, `origin/x` and `x`
/// all name the same integration branch from a worker worktree's point of view.
pub(crate) fn normalize_branch_ref(reference: &str) -> String {
    let reference = reference.trim();
    let reference = reference
        .strip_prefix("refs/heads/")
        .or_else(|| reference.strip_prefix("refs/remotes/"))
        .unwrap_or(reference);
    reference
        .strip_prefix("origin/")
        .unwrap_or(reference)
        .into()
}

/// Resolve which branch a task integrates into.
///
/// Order (cas-580e): an epic's recorded integration parent wins, then its
/// coordination branch; a task's own target is next, else it is standalone
/// and belongs on trunk.
pub(super) fn task_branch_affinity(
    store: &dyn crate::store::TaskStore,
    task: &cas_types::Task,
) -> BranchAffinity {
    fn non_empty(value: Option<&String>) -> Option<String> {
        value
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    }

    fn epic_parent_or_branch(epic: &cas_types::Task) -> Option<String> {
        epic.deliverables
            .work_target
            .as_ref()
            .map(|target| target.target_branch.trim())
            .filter(|branch| !branch.is_empty())
            .map(str::to_string)
            .or_else(|| non_empty(epic.branch.as_ref()))
    }

    if task.task_type == cas_types::TaskType::Epic
        && let Some(branch) = epic_parent_or_branch(task)
    {
        return BranchAffinity::Branch(branch);
    }
    if let Ok(Some(epic)) = store.get_parent_epic(&task.id)
        && let Some(branch) = epic_parent_or_branch(&epic)
    {
        return BranchAffinity::Branch(branch);
    }
    if let Some(target) = task
        .deliverables
        .work_target
        .as_ref()
        .map(|wt| wt.target_branch.trim())
        .filter(|b| !b.is_empty())
    {
        return BranchAffinity::Branch(target.to_string());
    }
    BranchAffinity::Trunk
}

/// True when an `AwaitingMerge` task's parked factory branch is already
/// reachable from the task's real integration target.
///
/// `AwaitingMerge` normally means the supervisor still has to land the branch,
/// but a worker can go idle after that landing while its verdict is pending.
/// Reporting the normal merge instruction in that state sends the supervisor
/// back to an action that is already complete. This is best-effort status
/// evidence only: unknown Git state retains the conservative normal wording.
pub(super) fn awaiting_merge_delivery_is_already_integrated(
    cas_root: &std::path::Path,
    task: &cas_types::Task,
    clone_path: Option<&str>,
) -> bool {
    if task.status != cas_types::TaskStatus::AwaitingMerge {
        return false;
    }
    let Some(clone_path) = clone_path else {
        return false;
    };
    let path = std::path::Path::new(clone_path);
    let Ok(task_store) = crate::store::open_task_store_local(cas_root) else {
        return false;
    };
    let target = match task_branch_affinity(task_store.as_ref(), task) {
        BranchAffinity::Branch(branch) => branch,
        // The normal trunk's exact name is repository-specific. Resolve the
        // same local default signal Git uses for worker status, then retain the
        // established `main` fallback for repositories without an origin HEAD.
        BranchAffinity::Trunk => run_git(
            path,
            &["symbolic-ref", "refs/remotes/origin/HEAD", "--short"],
        )
        .unwrap_or_else(|_| "main".to_string()),
        BranchAffinity::Unknown => return false,
    };
    let source = task
        .deliverables
        .parked_branch
        .as_deref()
        .filter(|branch| !branch.trim().is_empty())
        .unwrap_or("HEAD");

    let target = target.trim();
    if target.is_empty() {
        return false;
    }
    let mut candidates = vec![target.to_string()];
    if !target.starts_with("origin/") && !target.starts_with("refs/") {
        candidates.push(format!("origin/{target}"));
    }
    candidates.into_iter().any(|candidate| {
        run_git(path, &["merge-base", "--is-ancestor", source, &candidate]).is_ok()
    })
}

/// Map worker display name -> the task binding sync must respect.
///
/// `InProgress` is the obvious rebase-blocker. `AwaitingMerge` and
/// `AwaitingMerge` are included because their commits are already named by a
/// delivery receipt: rebasing rewrites exactly the SHAs the supervisor is
/// about to verify and merge. `Open` rows are collected too — they carry no
/// rebase block, but they do carry branch affinity for a parked worker
/// (cas-5884).
pub(super) fn worker_task_bindings(
    cas_root: &std::path::Path,
) -> std::collections::HashMap<String, WorkerTaskBinding> {
    use cas_types::TaskStatus;

    let mut map = std::collections::HashMap::new();
    let Ok(store) = crate::store::open_task_store_local(cas_root) else {
        return map;
    };
    for status in [
        TaskStatus::InProgress,
        TaskStatus::AwaitingMerge,
        TaskStatus::Open,
    ] {
        let Ok(tasks) = store.list(Some(status)) else {
            continue;
        };
        for task in tasks {
            let Some(assignee) = task.assignee.clone() else {
                continue;
            };
            let label = if status == TaskStatus::InProgress {
                task.id.clone()
            } else {
                format!("{} [{}]", task.id, status)
            };
            let affinity = task_branch_affinity(store.as_ref(), &task);
            map.entry(assignee).or_insert(WorkerTaskBinding {
                label,
                blocks_rebase: status != TaskStatus::Open,
                affinity,
            });
        }
    }
    map
}

/// Why `sync_all_workers` must not touch a given worktree (cas-0a6f / GH #103,
/// cas-6cdc / GH #884/#885).
///
/// Sync used to rebase every worker worktree unconditionally: uncommitted WIP
/// was stashed without consent, a failed stash pop stranded it silently, and a
/// conflicting rebase left the worktree mid-rebase in a state the worker never
/// initiated. A supervision-live worker is also never a safe rebase target:
/// `git rebase` temporarily detaches its HEAD while the worker may be
/// committing or pushing. The live-owner guard runs before this pure gate; the
/// decision here remains pure so every consent branch is testable without a
/// git fixture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SyncGate {
    Proceed,
    /// Skip this worktree; the string is the operator-facing reason.
    Refuse(String),
}

/// Decide whether a worker worktree may be rebased.
///
/// `force` covers exactly the two consent-shaped cases — dirty tree and a
/// stale worker record with a mid-task. It deliberately does NOT cover a live
/// worker or an in-flight rebase: a second rebase on top of an in-flight
/// resolution destroys progress, and no automated recovery is safe.
// gate-audit[force]: bypass G-137 Pure consent classification; successful sync producer tags only actual dirty/mid-task waivers.
// gate-audit[accepted_by]: factory_sync_all_workers
pub(crate) fn sync_gate_for_worker(
    worker_name: &str,
    dirty_files: usize,
    mid_rebase: bool,
    in_progress_task: Option<&str>,
    force: bool,
) -> SyncGate {
    if mid_rebase {
        return SyncGate::Refuse(format!(
            "{worker_name} (ALREADY MID-REBASE — sync did not start this and will not rebase on \
             top of it; finish or `git rebase --abort` in the worktree, then re-run sync. \
             force= does not override this)"
        ));
    }
    if let Some(task_id) = in_progress_task
        && !force
    {
        return SyncGate::Refuse(format!(
            "{worker_name} (mid-task on {task_id} — rebasing under a working agent rewrites the \
             commits it is building on; wait for the task to land, or pass force=true)"
        ));
    }
    if dirty_files > 0 && !force {
        return SyncGate::Refuse(format!(
            "{worker_name} ({dirty_files} uncommitted change(s) — refusing to stash and rebase \
             live WIP; commit it, or pass force=true to stash/rebase/restore)"
        ));
    }
    SyncGate::Proceed
}

/// Decide whether a worker worktree may be rebased onto `sync_ref` given the
/// branch its task actually integrates into (cas-5884).
///
/// A fleet-wide `sync_all_workers branch=epic/…` used to rebase EVERY worker,
/// including ones on standalone trunk-targeted tasks. That grafted the epic's
/// unmerged commits onto their factory branch and rewrote their own merged
/// commit, so the later close guard counted commits "not on main" that were in
/// fact merged — the operator had to reach for `commit_receipt` to close
/// correct work.
///
/// Override semantics (design choice, cas-5884): an explicit `worker_names=`
/// targeting IS the override — naming a worker is a deliberate statement about
/// that worktree. `force=` is NOT: it exists to consent to stashing WIP and
/// rebasing under a live agent, neither of which says anything about the
/// branch being correct, and a fleet sweep with `force=true` is exactly the
/// call that caused this bug.
// gate[G-149 sync]: Worker branch-affinity preservation
// gate-audit[explicitly_targeted]: bypass G-149 Successful sync producer tags only an otherwise-refused target mismatch.
// gate-audit[accepted_by]: factory_sync_all_workers
pub(crate) fn sync_affinity_gate(
    worker_name: &str,
    task_label: Option<&str>,
    affinity: &BranchAffinity,
    sync_ref: &str,
    default_branch: &str,
    explicitly_targeted: bool,
) -> SyncGate {
    if explicitly_targeted {
        return SyncGate::Proceed;
    }
    let sync = normalize_branch_ref(sync_ref);
    let task = task_label.unwrap_or("its task");
    match affinity {
        BranchAffinity::Unknown => SyncGate::Proceed,
        BranchAffinity::Branch(branch) => {
            if normalize_branch_ref(branch) == sync {
                SyncGate::Proceed
            } else {
                SyncGate::Refuse(crate::gates::refusal_tag("G-149",format!(
                    "{worker_name} (branch affinity mismatch — {task} integrates into `{branch}`, \
                     not the requested sync target `{sync_ref}`; rebasing it would graft foreign \
                     commits onto its factory branch and corrupt close accounting. Name it in \
                     worker_names= to sync it anyway)"
                )))
            }
        }
        BranchAffinity::Trunk => {
            if normalize_branch_ref(default_branch) == sync {
                SyncGate::Proceed
            } else {
                SyncGate::Refuse(crate::gates::refusal_tag("G-149",format!(
                    "{worker_name} (branch affinity mismatch — {task} is standalone and \
                     integrates into trunk `{default_branch}`, not the requested sync target \
                     `{sync_ref}`; rebasing it would graft foreign commits onto its factory \
                     branch and corrupt close accounting. Name it in worker_names= to sync it \
                     anyway)"
                )))
            }
        }
    }
}

/// True when the worktree is sitting in an unfinished rebase.
pub(super) fn rebase_in_progress(path: &std::path::Path) -> bool {
    for probe in ["rebase-merge", "rebase-apply"] {
        if let Ok(dir) = run_git(path, &["rev-parse", "--git-path", probe]) {
            let dir = dir.trim();
            if dir.is_empty() {
                continue;
            }
            let candidate = std::path::Path::new(dir);
            let resolved = if candidate.is_absolute() {
                candidate.to_path_buf()
            } else {
                path.join(candidate)
            };
            if resolved.exists() {
                return true;
            }
        }
    }
    false
}

/// Count of entries reported by `git status --porcelain`.
pub(super) fn dirty_file_count(path: &std::path::Path) -> std::result::Result<usize, String> {
    let status = run_git(path, &["status", "--porcelain"])?;
    Ok(status.lines().filter(|l| !l.trim().is_empty()).count())
}

/// A sync attempt that failed in a way the operator must act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SyncFailure {
    pub message: String,
    /// Set when stashed WIP was NOT restored — the exact ref to recover from.
    pub stranded_stash: Option<String>,
    /// Set when the worktree was left in an unfinished rebase.
    pub mid_rebase: bool,
}

impl SyncFailure {
    pub(super) fn plain(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            stranded_stash: None,
            mid_rebase: false,
        }
    }

    /// One-line render for the sync report.
    pub(crate) fn report_line(&self) -> String {
        let mut line = self.message.clone();
        if let Some(stash) = self.stranded_stash.as_deref() {
            line.push_str(&format!(
                " — WIP IS NOT LOST: recover with `{}` in the worktree",
                stash_recovery_command(stash)
            ));
        }
        if self.mid_rebase {
            line.push_str(
                " — WORKTREE LEFT MID-REBASE: resolve or `git rebase --abort` before using it",
            );
        }
        line
    }
}

/// The recovery command an operator can actually run for a stranded stash.
///
/// Two git details this must respect, both verified against real git rather
/// than assumed:
/// - `git stash pop`/`drop` reject a bare commit SHA ("is not a stash
///   reference"); only `apply`/`show` accept one. The ref recorded here is a
///   SHA on purpose (a later stash push shifts `stash@{0}` off this entry), so
///   the instruction must be `apply`.
/// - `git stash show -p` prints nothing for untracked-only WIP unless
///   `--include-untracked` is passed — and untracked WIP is exactly what the
///   auto-stash sweeps up. Without the flag the inspection reads as "empty",
///   i.e. "my work is gone".
/// - `apply` itself refuses while a file of the same name exists in the
///   worktree ("already exists, no checkout") — which is usually the very
///   reason the pop failed. Saying only "run apply" would send the operator
///   into the same wall, so the caveat and its way out are part of the text.
pub(crate) fn stash_recovery_command(stash_ref: &str) -> String {
    let [show, apply, list] = match crate::worktree::GitOperations::git_remedies([
        &["stash", "show", "-p", "--include-untracked", stash_ref],
        &["stash", "apply", stash_ref],
        &["stash", "list"],
    ]) {
        Ok(commands) => commands,
        Err(refusal) => return refusal,
    };
    format!(
        "{show}   # what is in it\n    \
         {apply}                          # restore it\n    \
         # if apply says \"already exists, no checkout\", move that file aside \
         (that collision is why the restore failed) and re-run apply; the stash \
         entry stays until you drop it by its `{list}` index"
    )
}

/// Resolve the stash just pushed to a durable revision so the recovery
/// instruction survives later pushes shifting `stash@{0}`.
///
/// The `^0` suffix is significant: `git stash` treats a revision made only of
/// decimal digits as a positional stash index. A randomly generated short SHA
/// can be all-decimal, which would make a recovery command address
/// `stash@{N}` instead of this stash. Dereferencing the commit keeps it a
/// shell-safe single token while unambiguously selecting the recorded object.
pub(super) fn resolve_stash_ref(path: &std::path::Path) -> String {
    run_git(path, &["rev-parse", "refs/stash"])
        .map(|sha| durable_stash_ref(&sha))
        .unwrap_or_else(|_| "stash@{0}".to_string())
}

pub(super) fn durable_stash_ref(sha: &str) -> String {
    format!("{}^0", &sha[..sha.len().min(12)])
}

pub(super) fn sync_worker_clone(
    path: &std::path::Path,
    sync_ref: &str,
) -> std::result::Result<String, SyncFailure> {
    let status = run_git(path, &["status", "--porcelain"]).map_err(SyncFailure::plain)?;
    let mut stash_ref: Option<String> = None;

    if !status.trim().is_empty() {
        let stash_msg = format!(
            "cas-factory-auto-sync {}",
            chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ")
        );
        let stash_out = run_git(
            path,
            &["stash", "push", "--include-untracked", "-m", &stash_msg],
        )
        .map_err(SyncFailure::plain)?;
        if !stash_out.contains("No local changes") {
            stash_ref = Some(resolve_stash_ref(path));
        }
    }

    let _ = run_git(path, &["fetch", "origin"]);

    if let Err(rebase_err) = run_git(path, &["rebase", sync_ref]) {
        let abort = run_git(path, &["rebase", "--abort"]);
        let still_mid_rebase = abort.is_err() && rebase_in_progress(path);
        let pop_failed = match stash_ref.as_ref() {
            Some(_) => run_git(path, &["stash", "pop"]).is_err(),
            None => false,
        };
        return Err(SyncFailure {
            message: format!("rebase failed: {rebase_err}"),
            stranded_stash: if pop_failed { stash_ref } else { None },
            mid_rebase: still_mid_rebase,
        });
    }

    if stash_ref.is_some()
        && let Err(pop_err) = run_git(path, &["stash", "pop"])
    {
        return Err(SyncFailure {
            message: format!("sync applied but stash pop failed: {pop_err}"),
            stranded_stash: stash_ref,
            mid_rebase: false,
        });
    }

    Ok(if stash_ref.is_some() {
        "stashed + rebased + restored".to_string()
    } else {
        "rebased cleanly".to_string()
    })
}

/// Format a timestamp as relative time (e.g., "2s ago", "5m ago")
pub(super) fn format_relative_time(dt: chrono::DateTime<chrono::Utc>) -> String {
    let now = chrono::Utc::now();
    let diff = now.signed_duration_since(dt);

    if diff.num_seconds() < 0 {
        return "just now".to_string();
    }

    if diff.num_seconds() < 60 {
        return format!("{}s ago", diff.num_seconds());
    }

    if diff.num_minutes() < 60 {
        return format!("{}m ago", diff.num_minutes());
    }

    if diff.num_hours() < 24 {
        return format!("{}h ago", diff.num_hours());
    }

    format!("{}d ago", diff.num_days())
}
