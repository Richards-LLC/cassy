//! Reused worker-branch reconciliation at task start: parked deliveries,
//! occupied lanes and foreign per-task branches.
use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ReusedFactoryBranchStart {
    Unchanged,
    Reset,
    /// GH #1006 item 3: the branch sat on a delivery parked for merge. Its tip
    /// is kept as local branch `parked/<task>` (a convenience; the parked
    /// task's recorded anchor SHA is its delivery, cas-ba4a) and the worker
    /// branch was reset onto the new target.
    ///
    /// cas-7ce6: `delivery_branch` is `<worker branch>-<task>` at the parked
    /// tip, so the reviewed SHA keeps a branch (and lane CI) of its own that
    /// the next task's pushes to the worker branch cannot cancel or move.
    /// `None` when a different per-task branch already exists there.
    MovedFromParked {
        task_id: String,
        tip: String,
        delivery_branch: Option<String>,
    },
    /// cas-dd0e: the lane carries commits this task cannot claim, such as an
    /// earlier hotfix PR that was squash-merged or is still open. Nothing was
    /// changed; a fresh start cuts its own branch beside it, a resume refuses.
    Occupied { commit: String },
}

/// The resume refusal for a lane carrying work this task cannot claim.
pub(super) fn occupied_lane_refusal(branch: &str, commit: &str, target_branch: &str) -> String {
    format!(
        "Cannot start task: {branch} carries unattributed commit {commit} outside target base `{target_branch}`. Confirm its ownership with the supervisor; restore this task's delivery attribution or preserve foreign work on its own branch before resuming."
    )
}

/// cas-7ce6: keep a parked tip on its own per-task delivery branch, unless a
/// branch of that name already points somewhere else.
fn keep_parked_delivery_branch(
    worktree_path: &std::path::Path,
    worker_branch: &str,
    task_id: &str,
    tip: &str,
) -> Option<String> {
    let branch = format!("{worker_branch}-{task_id}");
    let git = GitOperations::new(worktree_path.to_path_buf());
    match git.resolve_commit(&format!("refs/heads/{branch}")) {
        Some(existing) => (existing == tip).then_some(branch),
        None => git.create_branch_from(&branch, tip).ok().map(|_| branch),
    }
}

/// cas-7ce6: publish the parked task's own delivery branch so its lane CI
/// runs on a ref the next task never pushes to, and say how to merge it.
/// Best effort: a repository with no origin keeps the local branch.
pub(super) fn publish_parked_delivery_branch(
    repo_root: &std::path::Path,
    task_id: &str,
    delivery_branch: Option<&str>,
) -> String {
    let Some(branch) = delivery_branch else {
        return String::new();
    };
    let git = GitOperations::new(repo_root.to_path_buf());
    let pushed = if !git.has_origin_remote() {
        "kept locally (no origin)".to_string()
    } else {
        match git.push_branch(branch) {
            Ok(()) => "pushed to origin (Git acknowledged the push; CI not checked)".to_string(),
            Err(error) => format!("pushing it to origin failed: {error}"),
        }
    };
    format!(
        " Its delivery stays on {branch} ({pushed}); merge it with \
         `factory action=worktree_merge id={branch} task_id={task_id}`."
    )
}

/// cas-2bdf: the first target ref (local, then `origin/<target>`) that the
/// parked tip cannot merge into, with its conflicting paths. A missing ref or
/// a failed preflight is not evidence of a conflict.
pub(super) fn parked_tip_target_conflicts(
    repo: &std::path::Path,
    target_branch: &str,
    tip: &str,
) -> Option<(String, Vec<String>)> {
    let git = crate::worktree::GitOperations::new(repo.to_path_buf());
    [target_branch.to_string(), format!("refs/remotes/origin/{target_branch}")]
        .into_iter()
        .find_map(|target| {
            let paths = git.preflight_merge_conflicts(&target, tip).ok()?;
            (!paths.is_empty()).then_some((target, paths))
        })
}

/// cas-ff6c: starting a task on another task's `factory/<worker>-<task>`
/// branch reset and reused that delivery ref (cas-8001), which broke
/// worktree_merge and close attribution. Refuse and name the exact cut.
pub(super) fn foreign_task_branch_start_refusal(
    worker_checkout: &std::path::Path,
    worker_name: &str,
    branch: &str,
    owner_task: &str,
    task: &Task,
    target_branch: &str,
) -> String {
    let task_id = task.id.as_str();
    let own = format!("factory/{worker_name}-{task_id}");
    let git = GitOperations::new(worker_checkout.to_path_buf());
    // GH #2844: a delivery recorded on another worker's branch is adopted with
    // its tip, whether or not the receiver's own branch already exists: that
    // branch may sit at the target base, behind the reviewed delivery.
    if crate::factory_isolation::delivery_recorded_beside(task, worker_name) {
        return format!(
            "Cannot start task {task_id}: {branch} is {owner_task}'s per-task branch; reusing it for \
             {task_id} breaks worktree_merge and close attribution. Leave {branch} unchanged. {}",
            crate::factory_isolation::adopt_recorded_delivery_advice(worker_name, task_id),
        );
    }
    let remedy = if git.resolve_commit(&format!("refs/heads/{own}")).is_some() {
        format!("git switch {own}")
    } else if git.has_origin_remote() {
        format!(
            "git fetch origin {target_branch} && git switch -c {own} origin/{target_branch} && git push -u origin {own}"
        )
    } else {
        format!("git switch -c {own} {target_branch}")
    };
    format!(
        "Cannot start task {task_id}: {branch} is {owner_task}'s per-task branch; reusing it for \
         {task_id} breaks worktree_merge and close attribution. Leave {branch} unchanged, cut \
         this task's own branch from `{target_branch}`, then retry \
         `{tool_prefix}task action=start id={task_id}`:\n  {remedy}",
        tool_prefix = crate::tools::core::guidance::caller_prefix()
    )
}

/// A parked ref may back an open PR. Switch the new task to its own lane
/// without moving that ref or publishing a replacement for the parked task.
/// A worker joins published target history. A supervisor's shared local epic
/// may contain an unpublished cut commit that must not become its start base.
/// Keep the resolved SHA immutable across branch preparation and checkout.
pub fn worker_start_target_base(git: &GitOperations, target: &str) -> Result<String, String> {
    let fresh = git.resolve_fresh_base(target).map_err(|error| error.to_string())?;
    let base = git.resolve_commit(&format!("refs/remotes/origin/{target}")).unwrap_or(fresh.sha);
    // cas-8bc4: resolve_fresh_base reports an absent branch as an empty sha;
    // never hand git an empty start point.
    if base.is_empty() {
        return Err(format!(
            "target branch `{target}` exists neither locally nor on origin; ask the supervisor to create or push it from the project base, then retry task start"
        ));
    }
    Ok(base)
}

/// GH #2592: cleanup after a merged delivery removes the worker's checkout,
/// but its registration still names that path, so the successor's start could
/// not inspect it. Recreate a wholly absent checkout at the worker's own
/// registered path, detached at the published target base: the start then
/// prepares the task branch from it like any clean detached checkout. A path
/// that exists in any form and every surviving branch are left untouched.
/// A queued start validates the checkout against the worker's own lane before
/// it reaches the branch logic, so it asks `bind_lane` to attach that lane:
/// the existing branch as it is, else a new one at the same base.
pub(super) fn restore_removed_worker_checkout(
    worker: &cas_types::Agent,
    checkout: &std::path::Path,
    repo_root: &std::path::Path,
    target: &str,
    bind_lane: bool,
) -> Result<(), String> {
    let absent = matches!(std::fs::symlink_metadata(checkout),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound);
    if !absent || checkout.file_name().and_then(|name| name.to_str()) != Some(worker.name.as_str()) {
        return Ok(());
    }
    let git = GitOperations::new(repo_root.to_path_buf());
    let base = worker_start_target_base(&git, target)
        .map_err(|error| format!("Cannot recreate worker checkout {}: {error}", checkout.display()))?;
    // `--force` also replaces a registration whose directory was deleted by hand.
    let added = crate::bounded_process::Command::new("git")
        .args(["worktree", "add", "--detach", "--force"])
        .arg(checkout)
        .arg(&base)
        .current_dir(repo_root)
        .output()
        .map_err(|error| format!("Cannot recreate worker checkout {}: {error}", checkout.display()))?;
    if !added.status.success() {
        return Err(format!(
            "Cannot recreate worker checkout {}: {}",
            checkout.display(),
            String::from_utf8_lossy(&added.stderr).trim()
        ));
    }
    if bind_lane {
        let lane = crate::factory_isolation::expected_worker_branch(&worker.name);
        let git_in = |dir: &std::path::Path, args: &[&str]| crate::bounded_process::Command::new("git")
            .current_dir(dir).args(args).output();
        let exists = git_in(repo_root, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{lane}")])
            .is_ok_and(|output| output.status.success());
        let switched = git_in(checkout, &if exists { vec!["switch", &lane] } else { vec!["switch", "-c", &lane] });
        if let Some(refusal) = switched.as_ref().map_or_else(
            |error| Some(error.to_string()),
            |output| (!output.status.success()).then(|| String::from_utf8_lossy(&output.stderr).trim().to_string()),
        ) {
            // A half-bound checkout would read as an existing one on retry.
            let _ = git_in(repo_root, &["worktree", "remove", "--force", &checkout.to_string_lossy()]);
            return Err(format!("Cannot bind recreated worker checkout {} to {lane}: {refusal}", checkout.display()));
        }
    }
    let _ = git.init_submodules(checkout);
    let _ = git.mark_config_skip_worktree(checkout);
    crate::worktree::provision_worker_project_config(repo_root, checkout, &worker.name);
    Ok(())
}

pub(super) fn checkout_task_beside_parked_delivery(
    checkout: &std::path::Path,
    worker: &str,
    task_id: &str,
    target: &str,
    require_fresh_base: bool,
    admit_switch: &dyn Fn() -> Result<(), String>,
) -> Result<String, String> {
    let git = GitOperations::new(checkout.to_path_buf());
    // cas-22c6: already on the task branch, nothing below moves the checkout.
    if crate::factory_isolation::branch_at(checkout).as_deref()
        != Some(crate::factory_isolation::worker_task_branch(worker, task_id).as_str())
    {
        admit_switch()?;
    }
    let status = crate::bounded_process::Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=no"])
        .current_dir(checkout)
        .output()
        .map_err(|error| format!("Cannot inspect parked checkout: {error}"))?;
    if !status.status.success() || !status.stdout.is_empty() {
        return Err("Cannot start task on its own branch: commit or stash tracked changes before switching branches.".into());
    }
    let branch = crate::factory_isolation::worker_task_branch(worker, task_id);
    if require_fresh_base {
        let base = worker_start_target_base(&git, target)
            .map_err(|error| format!("Cannot resolve task target `{target}`: {error}"))?;
        let expected = git.resolve_commit(&base);
        if crate::factory_isolation::branch_at(checkout).is_none()
            && (expected.is_none() || git.resolve_commit("HEAD") != expected)
        {
            return Err(format!(
                "Cannot start task: detached HEAD differs from target `{target}`. Preserve the detached work on a named branch, then switch to task branch `{branch}` from `{target}` before retrying."
            ));
        }
        for reference in [format!("refs/heads/{branch}"), format!("origin/{branch}")] {
            if let Some(existing) = git.resolve_commit(&reference)
                && Some(existing) != expected {
                return Err(format!("Task branch {branch} differs from its current target {target}; inspect the prior preparation before retrying"));
            }
        }
    }
    if git.resolve_commit(&format!("refs/heads/{branch}")).is_none() {
        let remote = format!("origin/{branch}");
        let base = if git.resolve_commit(&remote).is_some() {
            remote
        } else {
            worker_start_target_base(&git, target)
                .map_err(|error| format!("Cannot resolve task target `{target}`: {error}"))?
        };
        git.create_branch_from(&branch, &base)
            .map_err(|error| format!("Cannot create task branch {branch}: {error}"))?;
    }
    git.checkout(&branch)
        .map_err(|error| format!("Cannot check out task branch {branch}: {error}"))?;
    if crate::factory_isolation::branch_at(checkout).as_deref() != Some(branch.as_str()) {
        return Err(format!("Cannot start task: checkout did not attach to `{branch}`. Switch to that branch before retrying."));
    }
    Ok(branch)
}

/// The declared target eligible for a first-start branch reset at assignment.
/// Assignment passes its proposed final status, so a batched ownership/status
/// update cannot promise a reset that start will skip. Resumes with anchors
/// instead require task attribution in the start-time reconciliation.
pub(crate) fn initial_factory_branch_reset_target(
    task: &Task,
    status: TaskStatus,
) -> Option<&cas_types::WorkTarget> {
    if status != TaskStatus::Open
        || task.deliverables.factory_branch_anchor.is_some()
        || task.deliverables.factory_branch_start.is_some()
        || !task.deliverables.historical_factory_branch_anchors.is_empty()
    {
        return None;
    }
    task.deliverables.work_target.as_ref()
}

/// Keep a reused worker branch from silently carrying a prior task into a new
/// target. A branch whose old tip is already reachable from the target is safe
/// to reset; this task's own unmerged work is retained on resume. An unrelated
/// tip is refused with the first commit whose ownership could not be established.
pub(super) fn reconcile_reused_factory_branch(
    worktree_path: &std::path::Path,
    worker_name: &str,
    expected_branch: &str,
    target_branch: &str,
    spawn_parent: Option<&str>,
    task_identity: Option<&close_ops::TaskCommitIdentity>,
    recorded_start_branch: Option<&str>,
    parked_task_for_tip: impl Fn(&str) -> Option<String>,
    admit_move: &dyn Fn() -> Result<(), String>,
) -> Result<ReusedFactoryBranchStart, String> {
    if crate::factory_isolation::branch_at(worktree_path).as_deref() != Some(expected_branch) {
        return Ok(ReusedFactoryBranchStart::Unchanged);
    }

    let repo_root = GitOperations::detect_repo_root(worktree_path).map_err(|error| {
        format!("Cannot inspect reused factory branch {expected_branch}: {error}")
    })?;
    let git = GitOperations::new(repo_root);
    let factory_tip = git.ref_sha(expected_branch).map_err(|error| {
        format!("Cannot inspect reused factory branch {expected_branch}: {error}")
    })?;

    // GH #1843: before its first commit, an accepted same-task start is
    // the provenance for dirty work. Identity validation already checked the
    // task's assignee, target and graph; also require this exact source branch.
    // Keep its original boundary while edits remain, even if the target advanced.
    // A clean lane still refreshes to the target before recording a new boundary.
    // The base remains a boundary, never an owned delivery commit.
    if recorded_start_branch == Some(expected_branch)
        && task_identity.and_then(|identity| identity.start_base.as_deref())
            == Some(factory_tip.as_str())
        && git.has_uncommitted_changes(worktree_path).map_err(|error| {
            format!("Cannot inspect reused factory branch {expected_branch}: {error}")
        })?
    {
        return Ok(ReusedFactoryBranchStart::Unchanged);
    }

    // cas-09cf: a matching target alone does not prove this is a resume.
    // Recorded anchors, or named work already on the target before first
    // park, distinguish this task's continuation from a fresh assignment.
    // cas-32fa: only anchors on this worker's branch count. A task
    // transferred from another worker carries that worker's anchors, and
    // this worker's leftover edits are not its prior work.
    // Equal-tip starts consult this before checking a dirty tree; reuse the
    // answer rather than walking the same attribution history twice.
    let prior_task_work = std::cell::OnceCell::new();
    let has_prior_task_work = || *prior_task_work.get_or_init(|| {
        task_identity.is_some_and(|identity| {
            identity
                .known_commits
                .iter()
                .any(|anchor| git.is_ancestor(anchor, &factory_tip))
                || close_ops::task_attribution::branch_task_claims(
                    worktree_path,
                    &factory_tip,
                    identity,
                )
                .is_some_and(|(own, _)| own.is_some())
        })
    });

    // Fresh tasks must not inherit another task's edits; resets must not
    // discard edits. Proven task continuations may retain their own dirty
    // tree when no reset is needed. Untracked CAS metadata is ignored.
    let require_clean_tracked_tree = || -> Result<(), String> {
        let status = crate::bounded_process::Command::new("git")
            .args(["status", "--porcelain", "--untracked-files=no"])
            .current_dir(worktree_path)
            .output()
            .map_err(|error| {
                format!("Cannot inspect reused factory branch {expected_branch}: {error}")
            })?;
        if !status.status.success() {
            return Err(format!(
                "Cannot inspect reused factory branch {expected_branch}: git status failed: {}",
                String::from_utf8_lossy(&status.stderr).trim()
            ));
        }
        if !status.stdout.is_empty() {
            // cas-32fa: a fresh start's edits belong to earlier work. A
            // commit here would later be refused as unattributed, so stash.
            if !has_prior_task_work() {
                return Err(format!(
                    "Cannot start task: {expected_branch} has uncommitted changes from earlier work, \
                     not this task. Stash them, including untracked files, with \
                     `git stash push -u -m \"<tag>\"` before starting; \
                     committing them on this branch would later be refused as unattributed work."
                ));
            }
            return Err(format!(
                "Cannot start task: {expected_branch} has uncommitted changes. Commit or stash them before starting."
            ));
        }
        Ok(())
    };

    // cas-21db: another merge can land after assignment or the worker's
    // manual sync. Resolve the current target before deciding to reset,
    // using the existing bounded fetch and local-only/offline fallback.
    let target_tip = worker_start_target_base(&git, target_branch).map_err(|error| {
        format!("Cannot start task: target base `{target_branch}` could not be resolved: {error}")
    })?;

    if target_tip == factory_tip {
        if recorded_start_branch != Some(expected_branch) || !has_prior_task_work() {
            require_clean_tracked_tree()?;
        }
        return Ok(ReusedFactoryBranchStart::Unchanged);
    }

    if git.is_ancestor(&factory_tip, &target_tip) {
        admit_move()?;
        require_clean_tracked_tree()?;
        git.reset_hard_in_dir(worktree_path, &target_tip)
            .map_err(|error| {
                format!(
                    "Cannot reset reused factory branch {expected_branch} to `{target_branch}`: {error}"
                )
            })?;
        return Ok(ReusedFactoryBranchStart::Reset);
    }

    // Every off-target commit needs identity, anchor ancestry, or a merge
    // from the target. Anchor ancestry admits unnamed WIP, but never explicit
    // foreign-task claims. Oldest-first diagnostics point to the obstruction
    // rather than a later own tip or the bookkeeping merge above it.
    let mut unattributed_commit = factory_tip.clone();
    let mut has_task_commits = false;
    let mut only_released_commits = false;
    let parent_tip = spawn_parent
        .and_then(|parent| git.shared_parent_ref(parent).ok().flatten())
        .and_then(|reference| git.resolve_commit(&reference));
    let parent_heads: Vec<_> = spawn_parent
        .map(|parent| parent.strip_prefix("origin/").unwrap_or(parent))
        .into_iter()
        .flat_map(|branch| [format!("refs/heads/{branch}"), format!("refs/remotes/origin/{branch}")])
        .filter_map(|reference| git.resolve_commit(&reference))
        .collect();
    let recorded_base = task_identity.and_then(|identity| identity.start_base.as_deref());
    let spawn_import = parent_tip.as_deref().and_then(|parent| {
        let line = crate::git_evidence::git_text(
            worktree_path,
            &["rev-list", "--first-parent", "--parents", "--max-count=201", &factory_tip, &format!("^{target_tip}"), "--"],
        )?;
        let oldest: Vec<_> = line.lines().last()?.split_whitespace().collect();
        let &[merge, first, second] = oldest.as_slice() else {
            return None;
        };
        let current = first == target_tip && second == parent;
        let recorded = recorded_base == Some(merge)
            && git.is_ancestor(first, &target_tip)
            && git.is_ancestor(second, parent);
        ((current || recorded) && git.is_clean_merge_commit(merge))
            .then(|| (merge.to_string(), format!("^{second}")))
    });
    let carries_only_task_commits = task_identity
        .and_then(|identity| {
            // Released imports are upstream, not this task's foreign work.
            // Exclude them before the bounded history scan. Local-only trunk
            // commits cannot vouch for shipping.
            let released = close_ops::task_attribution::released_trunk_ref(worktree_path, target_branch)
                .filter(|reference| reference.starts_with("refs/remotes/"))
                .map(|reference| format!("^{reference}"));
            let exclude_parent = spawn_import.as_ref().map(|(_, exclude)| exclude);
            let history = crate::git_evidence::git_text(
                worktree_path,
                &[
                    "log",
                    "--reverse",
                    "--topo-order",
                    "--max-count=201",
                    "--format=%H %P%x1f%B%x1e",
                    &factory_tip,
                    &format!("^{target_tip}"),
                ].into_iter().chain(released.iter().chain(exclude_parent).map(String::as_str)).chain(["--"]).collect::<Vec<_>>(),
            )?;
            let records: Vec<_> = history
                .split('\u{1e}')
                .map(str::trim)
                .filter(|record| !record.is_empty())
                .collect();
            if records.len() > 200 {
                unattributed_commit = format!(
                    "{factory_tip} (task history exceeds the 200-commit attribution limit)"
                );
                return Some(false);
            }
            only_released_commits = records.is_empty();
            let anchors: Vec<_> = identity
                .known_commits
                .iter()
                .filter(|anchor| git.is_ancestor(anchor, &factory_tip))
                .collect();
            let mut accepted = std::collections::HashSet::<&str>::new();
            let mut owned = std::collections::HashSet::<&str>::new();
            let mut imported = std::collections::HashSet::<&str>::new();
            for record in records {
                let (metadata, message) = record.split_once('\u{1f}')?;
                let mut metadata = metadata.split_whitespace();
                let sha = metadata.next()?;
                let parents: Vec<_> = metadata.collect();
                let subject = message.trim().lines().next().unwrap_or("");
                // cas-f45f (GH #1976, #1988): a supervisor's merge_source grant
                // adopts the named commit and its ancestors, as at close.
                let granted = |commit: &str| {
                    identity.approved_merge_parents.iter().any(|source| git.is_ancestor(commit, source))
                };
                let upstream = |commit: &str| git.is_ancestor(commit, &target_tip) || granted(commit);
                let merge = parents.len() > 1;
                let spawn = spawn_import.as_ref().is_some_and(|(spawn, _)| spawn == sha);
                let syncs_target = merge && parents[1..].iter().all(|&parent| upstream(parent));
                let syncs_owned = syncs_target && owned.contains(parents[0]);
                let syncs_import = syncs_target && imported.contains(parents[0]);
                let target_merge = spawn
                    || syncs_owned
                    || (syncs_import || syncs_target && upstream(parents[0])) && git.is_clean_merge_commit(sha);
                // Target-sync subjects often name the target epic. Parent
                // provenance intentionally wins over that subject here; this
                // also trusts manual merge resolutions as synchronization.
                // Every off-target ancestor still faces the ownership check.
                // cas-f45f (GH #1944): Cassy's own record of a task commit and
                // a grant answer before the subject rule.
                let claims_another = close_ops::task_attribution::commit_claims_another_task(worktree_path, sha, identity);
                let verified = identity.matches_known_commit(sha)
                    || granted(sha)
                    || !claims_another && anchors.iter().any(|anchor| git.is_ancestor(sha, anchor));
                let lane = if merge { &owned } else { &accepted };
                let named = !claims_another
                    && parents.iter().all(|&parent| lane.contains(parent) || upstream(parent))
                    && (!merge || parents.iter().any(|&parent| owned.contains(parent)))
                    && !parent_heads.iter().any(|parent| git.is_ancestor(sha, parent))
                    && (identity
                        .task_id
                        .as_deref()
                        .is_some_and(|id| close_ops::message_references_task(message, id))
                        || close_ops::commit_is_task_attributable(worktree_path, sha, identity));
                has_task_commits |= verified;
                if !target_merge && !verified && !named {
                    unattributed_commit = format!("{sha} ({subject})");
                    return Some(false);
                }
                if verified || syncs_owned {
                    owned.insert(sha);
                }
                if !verified && (spawn || syncs_import) {
                    imported.insert(sha);
                } else {
                    accepted.insert(sha);
                }
            }
            Some(true)
        })
        .unwrap_or(false);
    if carries_only_task_commits {
        // A bare target-sync merge is not task-owned work by itself.
        if !has_task_commits {
            require_clean_tracked_tree()?;
            // cas-2c75: every off-target commit already shipped on trunk and
            // none is this task's; start from the target, as an ancestor tip does.
            if only_released_commits && !has_prior_task_work() {
                admit_move()?;
                git.reset_hard_in_dir(worktree_path, &target_tip).map_err(|error| {
                    format!("Cannot reset reused factory branch {expected_branch} to `{target_branch}`: {error}")
                })?;
                return Ok(ReusedFactoryBranchStart::Reset);
            }
        }
        return Ok(ReusedFactoryBranchStart::Unchanged);
    }

    // A tip parked for merge is someone else's review, not stray work: keep
    // it under a local name and start the new task from its own target.
    // Nothing is pushed, so origin keeps the parked tip for its reviewer.
    if let Some(task_id) = parked_task_for_tip(&factory_tip) {
        // A per-task branch already is the parked delivery's stable ref.
        // Only the reusable base lane may move after preserving its old tip.
        if crate::factory_isolation::own_task_branch_task_id(worker_name, expected_branch).is_some() {
            return Err(format!(
                "Cannot start task: {expected_branch} is parked for {task_id} at {factory_tip}; its delivery branch must remain unchanged. Switch to this task's own branch from `{target_branch}` BEFORE `{tool_prefix}task action=start`; do not start and then switch branches.",
                tool_prefix = crate::tools::core::guidance::caller_prefix()
            ));
        }
        admit_move()?;
        require_clean_tracked_tree()?;
        let keep = format!("parked/{task_id}");
        let kept = crate::bounded_process::Command::new("git")
            .args(["branch", "-f", &keep, &factory_tip])
            .current_dir(worktree_path)
            .output()
            .map_err(|error| format!("Cannot keep parked tip as {keep}: {error}"))?;
        if !kept.status.success() {
            return Err(format!(
                "Cannot start task: keeping parked tip {factory_tip} as {keep} failed: {}",
                String::from_utf8_lossy(&kept.stderr).trim()
            ));
        }
        git.reset_hard_in_dir(worktree_path, &target_tip)
            .map_err(|error| {
                format!(
                    "Cannot move parked factory branch {expected_branch} to `{target_branch}`: {error}"
                )
            })?;
        let delivery_branch =
            keep_parked_delivery_branch(worktree_path, expected_branch, &task_id, &factory_tip);
        return Ok(ReusedFactoryBranchStart::MovedFromParked {
            task_id,
            tip: factory_tip,
            delivery_branch,
        });
    }

    Ok(ReusedFactoryBranchStart::Occupied {
        commit: unattributed_commit,
    })
}
