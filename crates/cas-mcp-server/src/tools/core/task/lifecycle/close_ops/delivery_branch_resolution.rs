//! Unmerged-commit counts, delivery branch resolution and no-delivery measurement.
use super::*;

/// cas-e74c: count commits on `commit_ish` that are not on `parent_branch`
/// AND either fall inside this task's work cycle (committer date at or after
/// `window.not_before`, with the same clock-skew allowance the commit
/// receipt uses) OR are explicitly known to belong to the task, OR name the
/// task in their message and are not already on the target as an equivalent
/// patch (cas-08f9: a merge-recovery rebase made before the restart). The latter
/// includes durable task identity evidence and the receipt supplied by this
/// close, because a restart after commit moves the lease boundary forward but
/// must never turn the already-known delivery into somebody else's residue.
///
/// Returns `None` — "unknowable" — when the merge-base or the rev-list
/// cannot be computed, so the caller falls back to the whole-branch count
/// rather than treating unknown Git state as "nothing attributable".
pub(crate) fn count_task_attributable_unmerged_commits(
    repo_path: &std::path::Path,
    commit_ish: &str,
    parent_branch: &str,
    window: &TaskCommitReceiptWindow,
    receipt: Option<&str>,
) -> Option<u32> {
    use crate::bounded_process::Command;

    if !is_safe_git_refname(commit_ish) || !is_safe_git_refname(parent_branch) {
        return None;
    }

    let merge_base_out = Command::new("git")
        .args(["merge-base", parent_branch, commit_ish])
        .current_dir(repo_path)
        .output()
        .ok()?;
    if !merge_base_out.status.success() {
        return None;
    }
    let merge_base = String::from_utf8_lossy(&merge_base_out.stdout)
        .trim()
        .to_string();
    if merge_base.is_empty() {
        return None;
    }

    // Git parses `@<epoch>` as an absolute timestamp, so no locale- or
    // timezone-dependent formatting is involved.
    // cas-fdc9 (GH #66): exclude the remote-tracking target too. Measuring
    // this task's commits against a stale local ref alone counts work that
    // already landed on `origin/<parent>` as stranded. Do not give rev-list
    // `--since`: a known task receipt may predate a restart's new lease and
    // must still be visible for attribution below.
    let range = format!("{merge_base}..{commit_ish}");
    let origin_parent = format!("origin/{parent_branch}");
    let origin_parent_exists = git_ref_exists(repo_path, &origin_parent);
    // One record per commit: committer epoch, id, then the message, so the
    // task-id attribution below costs no subprocess per commit.
    let mut args = vec!["log", "--format=%ct %H%x1f%B%x1e", range.as_str()];
    if origin_parent_exists {
        args.push("--not");
        args.push(origin_parent.as_str());
    }
    args.push("--");
    let count_out = Command::new("git")
        .args(&args)
        .current_dir(repo_path)
        .output()
        .ok()?;
    if !count_out.status.success() {
        return None;
    }
    let known_commits = window
        .identity
        .known_commits
        .iter()
        .map(String::as_str)
        .chain(receipt)
        .collect::<std::collections::HashSet<_>>();
    let cutoff = window.not_before.timestamp() - COMMIT_RECEIPT_CLOCK_SKEW_SECS;
    let task_id = window.identity.task_id.as_deref();
    // cas-08f9: a merge-recovery restart moves the lease boundary past a
    // rebase the worker already made, and the rebase gave the delivery new
    // ids that no retained anchor matches. A commit whose message names the
    // task is still this task's delivery, unless the target already carries
    // an equivalent patch (the delivery landed as a cherry-pick or rebase).
    let mut integrated_patches: Option<std::collections::HashSet<String>> = None;
    let stdout = String::from_utf8_lossy(&count_out.stdout);
    stdout
        .split('\u{1e}')
        .map(str::trim)
        .filter(|record| !record.is_empty())
        .map(|record| {
            let (header, message) = record.split_once('\u{1f}')?;
            let (timestamp, sha) = header.trim().split_once(' ')?;
            let timestamp = timestamp.parse::<i64>().ok()?;
            Some((timestamp, sha.trim(), message))
        })
        .try_fold(0u32, |count, entry| {
            let (timestamp, sha, message) = entry?;
            let names_task =
                task_id.is_some_and(|task_id| message_references_task(message, task_id));
            // cas-2664: the same worker's next task commits on this lane after
            // this task parked. Those commits name their own task; they are
            // not this task's stranded delivery.
            let next_task_work = !known_commits.contains(sha)
                && task_id.is_some()
                && message_claims_other_task(message, task_id);
            let attributable = !next_task_work
                && (timestamp >= cutoff
                    || known_commits.contains(sha)
                    || (names_task
                        && !integrated_patches
                            .get_or_insert_with(|| {
                                patch_equivalent_on_targets(
                                    repo_path,
                                    commit_ish,
                                    parent_branch,
                                    origin_parent_exists.then_some(origin_parent.as_str()),
                                )
                            })
                            .contains(sha)));
            Some(count + u32::from(attributable))
        })
}

/// cas-08f9: commits on `commit_ish` whose patch is already on `parent_branch`
/// (or its remote-tracking ref), per `git cherry`. Unknowable Git state yields
/// an empty set, so a commit that names the task stays attributed (the guard
/// fails closed).
pub(super) fn patch_equivalent_on_targets(
    repo_path: &std::path::Path,
    commit_ish: &str,
    parent_branch: &str,
    origin_parent: Option<&str>,
) -> std::collections::HashSet<String> {
    use crate::bounded_process::Command;

    let mut equivalent = std::collections::HashSet::new();
    for upstream in std::iter::once(parent_branch).chain(origin_parent) {
        let Ok(output) = Command::new("git")
            .args(["cherry", upstream, commit_ish])
            .current_dir(repo_path)
            .output()
        else {
            continue;
        };
        if !output.status.success() {
            continue;
        }
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            if let Some(sha) = line.strip_prefix("- ") {
                equivalent.insert(sha.trim().to_string());
            }
        }
    }
    equivalent
}

/// cas-e33f (GH #1004): agents that held this task before a transfer,
/// recovered from the audit notes the transfer path writes
/// (`Handoff from <agent> to …` and a supervisor force-transfer's
/// `released live lease from '<agent>'`). Legacy tasks transferred before
/// `handoff_branches` existed have only this record. Most recent first.
pub(super) fn handoff_prior_holders(notes: &str) -> Vec<&str> {
    let mut holders = Vec::new();
    for line in notes.lines().rev() {
        let holder = if let Some((_, rest)) = line.split_once("] Handoff from ") {
            rest.split_once(" to ").map(|(holder, _)| holder)
        } else if let Some((_, rest)) = line.split_once("released live lease from '") {
            rest.split_once('\'').map(|(holder, _)| holder)
        } else {
            None
        };
        if let Some(holder) = holder.map(str::trim).filter(|holder| {
            !holder.is_empty() && !holder.contains(char::is_whitespace)
        }) {
            if !holders.contains(&holder) {
                holders.push(holder);
            }
        }
    }
    holders
}

/// cas-73b8: `factory/<assignee>-<task-id>` when it exists locally, else
/// `origin/factory/<assignee>-<task-id>` when only the remote has it.
pub(crate) fn worker_task_branch_ref(
    repo_path: &std::path::Path,
    assignee: &str,
    task_id: &str,
) -> Option<String> {
    let branch = crate::factory_isolation::worker_task_branch(assignee, task_id);
    if !is_safe_git_refname(&branch) {
        return None;
    }
    if git_ref_exists(repo_path, &branch) {
        return Some(branch);
    }
    let remote = format!("origin/{branch}");
    git_ref_exists(repo_path, &remote).then_some(remote)
}

/// cas-e33f (GH #1004): whether this task changed hands after work began —
/// a recorded handoff branch, a commit-time `parked_branch` that is not the
/// current assignee's, or a transfer audit note.
pub(crate) fn task_changed_hands(task: &Task) -> bool {
    let own = task
        .assignee
        .as_deref()
        .map(|assignee| format!("factory/{assignee}"));
    // cas-73b8: the assignee's own per-task branch is not a handoff.
    let own_task = task
        .assignee
        .as_deref()
        .map(|assignee| crate::factory_isolation::worker_task_branch(assignee, &task.id));
    let foreign =
        |branch: &str| own.as_deref() != Some(branch) && own_task.as_deref() != Some(branch);
    task.deliverables
        .handoff_branches
        .iter()
        .any(|branch| foreign(branch))
        || task
            .deliverables
            .parked_branch
            .as_deref()
            .is_some_and(foreign)
        || !handoff_prior_holders(&task.notes).is_empty()
}

/// cas-e33f (GH #1004): the branch that holds this task's commits.
///
/// Normally that is the assignee's own `factory/<assignee>`. After a
/// handoff (worker → supervisor) the new assignee has no such branch; the
/// commits live on the original worker's branch instead. Candidates, in
/// order: the commit-time `parked_branch`, the assignee's branches, recorded
/// handoff branches (most recent first), then branches named by transfer
/// audit notes — each checked locally, then as `origin/<branch>`. Returns
/// `None` when none of the recorded candidates resolves. A released task
/// retains its recorded delivery even though it no longer has an assignee.
pub(crate) fn task_delivery_branch(repo_path: &std::path::Path, task: &Task) -> Option<String> {
    let unique = task_delivery_branch_candidates(task);
    unique.into_iter().find_map(|branch| {
        [branch.clone(), format!("origin/{branch}")].into_iter()
            .find(|reference| git_ref_exists(repo_path, reference))
    })
}

/// The branch names that may hold `task`'s commits, in
/// [`task_delivery_branch`] order, deduplicated and refname-safe: the
/// recorded parked branch, the assignee's per-task and own branches, then
/// handoff branches and prior holders' branches.
pub(super) fn task_delivery_branch_candidates(task: &Task) -> Vec<String> {
    let mut candidates = Vec::new();
    if task.status == TaskStatus::AwaitingMerge {
        candidates.extend(task.deliverables.parked_branch.clone());
    }
    if let Some(assignee) = task.assignee.as_deref() {
        candidates.push(crate::factory_isolation::worker_task_branch(assignee, &task.id));
        candidates.extend(task.deliverables.factory_branch_start.as_ref()
            .filter(|start| start.assignee == assignee).map(|start| start.branch.clone()));
        candidates.push(format!("factory/{assignee}"));
    }
    candidates.extend(task.deliverables.parked_branch.clone());
    candidates.extend(task.deliverables.handoff_branches.iter().rev().cloned());
    candidates.extend(
        handoff_prior_holders(&task.notes)
            .into_iter()
            .map(|holder| format!("factory/{holder}")),
    );
    // cas-d9d38: an approved rebind records its lane only as the start
    // boundary (for example a `-redelivery` suffix). Last, so earlier
    // candidates keep their precedence.
    candidates.extend(task.deliverables.factory_branch_start.as_ref().map(|start| start.branch.clone()));
    let mut unique: Vec<String> = Vec::new();
    for candidate in candidates {
        if is_safe_git_refname(&candidate) && !unique.contains(&candidate) {
            unique.push(candidate);
        }
    }
    unique
}

/// cas-6c33: a branch spelled as its remote-tracking ref (`origin/<name>`) is
/// still the branch `<name>`. Fetching it, or building `origin/` around it,
/// as spelled names refs that do not exist.
pub(crate) fn remote_branch_name(branch: &str) -> &str {
    branch.strip_prefix("origin/").unwrap_or(branch)
}

/// cas-6c33: the tip a peer machine's lane delivers. For a pushed delivery
/// that is origin's branch, refreshed now: the closer's cached local branch
/// and `origin/` ref can be older than what the peer pushed, so neither is
/// ever the review boundary, and a failed refresh binds no lane at all. A
/// `local_merge` lane, or a project with no origin, is authoritative locally.
pub(super) fn peer_lane_tip(
    repo: &std::path::Path,
    branch: &str,
    delivery_mode: cas_types::DeliveryMode,
) -> Option<String> {
    // A remote-only lane is measured as `origin/<lane>`; fetch and read it as `<lane>`.
    let branch = remote_branch_name(branch);
    if let Some(tip) = super::super::merge_close::published_lane_tip(repo, branch) {
        return Some(tip);
    }
    if delivery_mode == cas_types::DeliveryMode::LocalMerge || !origin_remote_configured(repo) {
        return resolve_branch_sha(repo, branch)
            .or_else(|| resolve_branch_sha(repo, &format!("origin/{branch}")));
    }
    (crate::git_evidence::fetch_parent_branch_result(repo, branch) == crate::git_evidence::BoundedFetch::Succeeded)
        .then(|| resolve_branch_sha(repo, &format!("refs/remotes/origin/{branch}^{{commit}}")))
        .flatten()
}

/// cas-e33f: the branch every close-time git probe for `task` should name —
/// [`task_delivery_branch`] for a task that changed hands, otherwise the
/// assignee's own `factory/<assignee>` exactly as before.
pub(crate) fn close_measured_factory_branch(
    repo_path: &std::path::Path,
    task: &Task,
    assignee: &str,
) -> String {
    // cas-73b8: a worker whose `factory/<assignee>` is frozen for another
    // task's parked delivery commits this task on its per-task branch. When
    // that branch exists (locally, else on origin) it is the one to measure;
    // the frozen branch holds the other task's commits.
    resolve_close_delivery_branch(repo_path, task, assignee)
        .unwrap_or_else(|_| crate::factory_isolation::worker_task_branch(assignee, &task.id))
}

/// cas-44e93: the pushed tip of `measured_branch` when `tip`, the commit a
/// close would park as the delivery anchor, is not on `origin/<branch>`.
/// cas-e460 parked a local-only child of its pushed tip; the merge reads the
/// pushed branch and refused it. `None` when origin contains the tip, the
/// branch was never pushed, the measurement already reads origin, or the
/// supervisor merges the local branch (`local_merge`).
pub(crate) fn unpushed_delivery_tip(
    repo_path: &std::path::Path,
    measured_branch: &str,
    tip: &str,
    delivery_mode: cas_types::DeliveryMode,
) -> Option<String> {
    if delivery_mode == cas_types::DeliveryMode::LocalMerge
        || measured_branch.starts_with("origin/")
        || !is_safe_git_refname(measured_branch)
    {
        return None;
    }
    let remote = format!("origin/{measured_branch}");
    let pushed = resolve_branch_sha(repo_path, &format!("{remote}^{{commit}}"))?;
    (!git_commit_is_ancestor(repo_path, tip, &pushed)).then_some(pushed)
}

/// cas-176e (GH #2136): `measured_branch` was never pushed. No cached
/// `origin/<branch>` exists and a live `ls-remote` of origin succeeds without
/// listing it, so the merge would reach for a commit GitHub does not have and
/// refuse only after a full review cycle. An unreachable or absent origin is
/// unknown, not never-pushed, and does not refuse.
pub(crate) fn never_pushed_delivery_branch(
    repo_path: &std::path::Path,
    measured_branch: &str,
    delivery_mode: cas_types::DeliveryMode,
) -> bool {
    if delivery_mode == cas_types::DeliveryMode::LocalMerge
        || measured_branch.starts_with("origin/")
        || !is_safe_git_refname(measured_branch)
        || resolve_branch_sha(repo_path, &format!("origin/{measured_branch}^{{commit}}")).is_some()
    {
        return false;
    }
    let remote_ref = format!("refs/heads/{measured_branch}");
    let mut command = crate::bounded_process::Command::new("git");
    command
        .current_dir(repo_path)
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["ls-remote", "--heads", "--refs", "origin", &remote_ref]);
    let timeout = std::time::Duration::from_secs(10);
    crate::bounded_process::run_command(&mut command, crate::bounded_process::Deadline::after(timeout), timeout)
        .is_ok_and(|output| output.status.success() && output.stdout.iter().all(u8::is_ascii_whitespace))
}

// gate-audit[forward]: G-59 Pure renderer; park caller tags unpushed delivery refusal.
/// `pushed` is the cached origin tip, or `None` when the branch was never pushed.
pub(super) fn unpushed_delivery_tip_refusal(branch: &str, tip: &str, pushed: Option<&str>) -> String {
    let [push] = match crate::worktree::GitOperations::git_remedies([&["push", "-u", "origin", branch]]) {
        Ok(commands) => commands,
        Err(refusal) => return refusal,
    };
    let Some(pushed) = pushed else {
        return format!(
            "CLOSE REFUSED: the delivery tip `{tip}` on `{branch}` was never pushed; origin has no `{branch}`. \
             The merge reads the published branch, so review would approve a commit it cannot merge. \
             Run `{push}` and close again."
        );
    };
    format!(
        "CLOSE REFUSED: the delivery tip `{tip}` on `{branch}` is absent from the cached origin ref. \
         The cached tip is `{pushed}` (`origin/{branch}`); live publication was not checked here. The merge reads the published \
         branch, so a local-only commit cannot become this task's delivery anchor. \
         Verify origin, then push if needed (`{push}`) and close again, or check out the recorded \
         tip `{pushed}` and close from there."
    )
}

/// Prefer a preservation ref to a reused lane only while its immutable anchor
/// is integrated. A moved local branch must be measured live, never hidden by
/// a stale origin ref; an unmerged old anchor cannot displace a current receipt.
pub(super) fn anchored_parked_delivery_branch(repo: &std::path::Path, task: &Task) -> Option<String> {
    let parked = task.deliverables.parked_branch.as_deref()?;
    let anchor = task.deliverables.factory_branch_anchor.as_deref()?;
    if !is_safe_git_refname(parked) {
        return None;
    }
    let branch = if git_ref_exists(repo, &format!("refs/heads/{parked}")) {
        parked.to_string()
    } else {
        format!("origin/{parked}")
    };
    if resolve_branch_sha(repo, &branch).as_deref() != Some(anchor) {
        return None;
    }
    let target = task.deliverables.work_target.as_ref()?.target_branch.trim();
    if !is_safe_git_refname(target) {
        return None;
    }
    [target.to_string(), format!("origin/{target}")].into_iter()
        .any(|target| git_commit_is_ancestor(repo, anchor, &target))
        .then_some(branch)
}

/// A persisted park identifies the delivery before any current lane inference.
/// Squash integration need not retain the anchor's ancestry on the target.
/// Selection does not authorize close: start attribution, publication, receipt
/// and content gates still validate the selected delivery.
pub(super) fn recorded_parked_delivery_branch(repo: &std::path::Path, task: &Task) -> Result<Option<String>, String> {
    let Some(parked) = task.deliverables.parked_branch.as_deref().filter(|branch| is_safe_git_refname(branch)) else {
        return Ok(None);
    };
    let Some(branch) = [parked.to_string(), format!("origin/{parked}")].into_iter()
        .find(|branch| git_ref_exists(repo, branch)) else {
        return Ok(None);
    };
    let identity = task_commit_identity(task, None);
    let holds_anchor = task.deliverables.factory_branch_anchor.as_deref()
        .is_some_and(|anchor| git_commit_is_ancestor(repo, anchor, &branch));
    // cas-0876 preserved a completed (including squash-integrated) delivery.
    // A historical ref that lacks the current anchor, or an unintegrated
    // prior continuation, cannot override the active worker's receipt.
    let integrated = task.deliverables.factory_branch_anchor.as_deref()
        .zip(task.deliverables.work_target.as_ref())
        .is_some_and(|(anchor, target)| {
            commit_is_merged_into_parent(repo, anchor, &target.target_branch)
                || find_squash_tree_match(repo, anchor, &target.target_branch).is_some()
        });
    if !holds_anchor || !integrated { return Ok(None); }
    if !holds_anchor && matches!(task_attribution::branch_task_claims(repo, &branch, &identity), Some((None, Some(_)))) {
        return Err(format!("DELIVERY BRANCH UNRESOLVED: recorded parked branch {branch} belongs to another task"));
    }
    let mut measured = task.clone();
    if let Some(start) = measured.deliverables.factory_branch_start.as_mut() {
        start.branch = parked.to_string();
    }
    task_attribution::started_delivery(repo, &measured)?;
    Ok(Some(branch))
}

/// cas-03738: cas-195e pushed a throwaway proof branch under its per-task
/// name, switched back to its recorded lane and closed; close parked the proof
/// branch. The GH #1353 redirect is for a worker that moved onto its per-task
/// branch. When the recorded lane is the checkout, the per-task branch is not,
/// and the lane carries this task's started delivery, the lane is the delivery.
pub(super) fn checked_out_lane_delivers(repo: &std::path::Path, task: &Task, assignee: &str, per_task: &str) -> bool {
    let per_task = per_task.strip_prefix("origin/").unwrap_or(per_task);
    let lane = format!("factory/{assignee}");
    let Ok(worktrees) = crate::worktree::GitOperations::new(repo.to_path_buf()).list_worktrees() else {
        return false;
    };
    let checked_out = |branch: &str| worktrees.iter().any(|worktree| worktree.branch.as_deref() == Some(branch));
    checked_out(&lane) && !checked_out(per_task)
        && task_attribution::started_delivery(repo, task).ok().flatten().is_some()
}

/// [`close_measured_factory_branch`], refusing instead of binding to another
/// task's delivery (cas-93db). A worker's plain `factory/<assignee>` whose
/// recent commits claim another task, and none this one, is that task's
/// delivery: closing this task against it measured cas-0906's merged tip as
/// cas-1451's. The worker's per-task branches (`factory/<assignee>-*`) are
/// searched for the one whose commits claim this task instead; a plain branch
/// holding this task's recorded anchor is still this task's lane. `Err`
/// carries the refusal when nothing claims the task.
pub(crate) fn resolve_close_delivery_branch(
    repo_path: &std::path::Path,
    task: &Task,
    assignee: &str,
) -> Result<String, String> {
    // A reviewed correction can resume the actual worker lane while a stale
    // preservation ref still names A. The recorded B boundary wins over that
    // ref only when the ref cannot carry B; a later task still cannot replace
    // a parked source whose tip has moved beyond its immutable anchor.
    if let Some(parked) = verified_delivery::tracked_correction_branch(repo_path, task, assignee)
    {
        let mut measured = task.clone();
        if let Some(start) = measured.deliverables.factory_branch_start.as_mut() {
            start.branch = parked.clone();
        }
        return Ok(task_attribution::started_delivery(repo_path, &measured)?
            .map(|delivery| delivery.branch).unwrap_or(parked));
    }
    if let Some(branch) = recorded_parked_delivery_branch(repo_path, task)? {
        return Ok(branch);
    }
    // GH #1353: older starts recorded the reusable lane before the worker
    // cut its own per-task branch. That lane may still back another task's
    // open PR. Measure the task lane, keeping the original base and all
    // start-to-delivery ownership checks on the branch actually delivered.
    if task.deliverables.factory_branch_start.as_ref().is_some_and(|start| {
        start.branch == format!("factory/{assignee}")
    }) && let Some(branch) = worker_task_branch_ref(repo_path, assignee, &task.id)
        && !checked_out_lane_delivers(repo_path, task, assignee, &branch)
    {
        let mut measured = task.clone();
        measured.deliverables.factory_branch_start.as_mut().expect("start checked above")
            .branch = branch.strip_prefix("origin/").unwrap_or(&branch).to_string();
        // cas-f45f (GH #1888): a ref merely named for this task is not its
        // delivery. Redirect only when it carries this start's delivered work;
        // otherwise the recorded start lane is measured below.
        if let Some(delivery) = task_attribution::started_delivery(repo_path, &measured)? {
            return Ok(delivery.branch);
        }
    }
    // cas-db91 (GH #1698): a lane bound by rebind (e.g. `-r2`) before its
    // first commit is still this task's lane. The per-task name may hold the
    // earlier build; never fall back to it while the recorded start exists.
    if let Some(delivery) = task_attribution::validated_started_delivery(repo_path, task)?
        && (!delivery.commits.is_empty()
            || task.deliverables.factory_branch_start.as_ref()
                .is_some_and(|start| start.branch != format!("factory/{assignee}")))
    {
        return Ok(delivery.branch);
    }
    if let Some(branch) = worker_task_branch_ref(repo_path, assignee, &task.id) {
        return Ok(branch);
    }
    let own = format!("factory/{assignee}");
    let own_ref = if git_ref_exists(repo_path, &own) {
        own.clone()
    } else if task_changed_hands(task) {
        return Ok(task_delivery_branch(repo_path, task).unwrap_or(own));
    } else if git_ref_exists(repo_path, &format!("origin/{own}")) {
        format!("origin/{own}")
    } else {
        return Ok(own);
    };
    if task
        .deliverables
        .factory_branch_anchor
        .as_deref()
        .is_some_and(|anchor| git_commit_is_ancestor(repo_path, anchor, &own_ref))
    {
        return Ok(own);
    }
    let identity = TaskCommitIdentity {
        superseded_commits: Vec::new(),
        approved_merge_parents: Vec::new(),
        start_base: None,
        task_id: Some(task.id.clone()),
        known_commits: task.deliverables.factory_branch_anchor.clone().into_iter().collect(),
    };
    let Some((None, Some(foreign))) =
        task_attribution::branch_task_claims(repo_path, &own_ref, &identity)
    else {
        return Ok(own);
    };
    // cas-cfa5: a worker whose only commit merges `main` into its target
    // delivers that merge on its own branch, though every commit it brings
    // claims another task. Park and merge the real branch, never an absent
    // per-task ref the push guard forbids.
    if let Some(target) = task
        .deliverables
        .work_target
        .as_ref()
        .map(|target| target.target_branch.trim())
        .filter(|target| !target.is_empty())
        && merge_only_delivery(repo_path, &own_ref, target)
    {
        return Ok(own);
    }
    let prefix = format!("factory/{assignee}-");
    let listed = crate::bounded_process::Command::new("git")
        .args([
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname:short)",
            &format!("refs/heads/{prefix}*"),
            &format!("refs/remotes/origin/{prefix}*"),
        ])
        .current_dir(repo_path)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
        .unwrap_or_default();
    for branch in listed.lines().map(str::trim).filter(|branch| !branch.is_empty()) {
        if is_safe_git_refname(branch)
            && let Some((Some(_), _)) =
                task_attribution::branch_task_claims(repo_path, branch, &identity)
        {
            return Ok(branch.to_string());
        }
    }
    // GH #1180: a transferred task retains its original delivery even when
    // the recipient already has a lane for another task. Recover the recorded
    // parked/handoff branches here as well as when the recipient has no lane.
    // A recycled source that now belongs only to another task is not evidence.
    if task_changed_hands(task) {
        let own_task = crate::factory_isolation::worker_task_branch(assignee, &task.id);
        for candidate in task_delivery_branch_candidates(task)
            .into_iter()
            .filter(|branch| branch != &own && branch != &own_task)
        {
            for branch in [candidate.clone(), format!("origin/{candidate}")] {
                if !git_ref_exists(repo_path, &branch) {
                    continue;
                }
                let holds_anchor = task.deliverables.factory_branch_anchor.as_deref()
                    .is_some_and(|anchor| git_commit_is_ancestor(repo_path, anchor, &branch));
                if holds_anchor || matches!(
                    task_attribution::branch_task_claims(repo_path, &branch, &identity),
                    Some((Some(_), _)) | Some((None, None))
                ) {
                    return Ok(branch);
                }
            }
        }
    }
    let task_branch = crate::factory_isolation::worker_task_branch(assignee, &task.id);
    let caller = crate::mcp::tools::core::guidance::caller_prefix();
    // GH #2357: H-40 admits a lane push only when the local and remote
    // names match, so name the per-task branch locally before publishing it.
    let [name, push] = crate::worktree::GitOperations::git_remedies([
        &["branch", &task_branch, &own_ref],
        &["push", "origin", &task_branch],
    ])?;
    Err(format!(
        "⚠️ DELIVERY BRANCH UNRESOLVED\n\n\
         task close rejected: task {id} has no branch of its own. `{task_branch}` does not \
         exist, no `{prefix}*` branch has a commit claiming {id}, and `{own}` ends in another \
         task's delivery ({foreign}) with no commit claiming {id}. Cassy will not measure \
         another task's delivery as this one.\n\n\
         If the current lane tip is {id}'s delivery, publish that exact tip with \
         `{name}` and `{push}`, then retry \
         `{caller}task action=close id={id}`. Otherwise recover {id}'s actual delivery first; \
         do not publish another task's work under its name.",
        id = task.id,
    ))
}

/// cas-cfa5: whether `lane`'s tip is a merge-only delivery onto `target`:
/// a merge commit whose first parent is already on the target (locally or on
/// origin), so it fast-forwards the target, and whose tree differs from that
/// first parent, so it delivers something. A worker that merges `main` into
/// the epic delivers exactly that commit; every non-merge commit it brings
/// claims another task, which is why ordinary attribution cannot see it.
/// Unknown targets, non-merge tips and empty merges are never merge-only.
pub(crate) fn merge_only_delivery(repo: &std::path::Path, lane: &str, target: &str) -> bool {
    if !is_safe_git_refname(lane) || !is_safe_git_refname(target) {
        return false;
    }
    let targets: Vec<String> = [target.to_string(), format!("origin/{target}")]
        .into_iter()
        .filter(|reference| git_ref_exists(repo, reference))
        .collect();
    if targets.is_empty() {
        return false;
    }
    let Ok(parents) = git_stdout_lines(repo, &["rev-list", "--parents", "-n", "1", lane]) else {
        return false;
    };
    let commits: Vec<&str> = parents
        .first()
        .map(|line| line.split_whitespace().collect())
        .unwrap_or_default();
    let [tip, first_parent, _merged, ..] = commits.as_slice() else {
        return false;
    };
    if !targets
        .iter()
        .any(|reference| git_commit_is_ancestor(repo, first_parent, reference))
    {
        return false;
    }
    let tree = |commit: &str| resolve_branch_sha(repo, &format!("{commit}^{{tree}}"));
    matches!((tree(tip), tree(first_parent)), (Some(tip), Some(first)) if tip != first)
}

/// A generic start can precede allocation of its real task lane. That lane
/// may replace the recorded source only after proving every local/origin
/// source commit since the immutable start belongs to a sibling. Unknown,
/// unnamed and own commits retain the recorded source and its ordinary gates.
pub(super) fn no_delivery_source_is_empty_or_sibling_only(repo: &std::path::Path, task: &Task) -> bool {
    let Some(start) = task.deliverables.factory_branch_start.as_ref() else { return false; };
    let identity = task_commit_identity(task, None);
    if task.assignee.as_deref() != Some(start.assignee.as_str())
        || task.deliverables.work_target.as_ref() != Some(&start.work_target)
        || !identity.known_commits.is_empty()
        || !is_safe_git_refname(&start.branch)
        || !crate::mcp::tools::core::task::repo_context::repo_answers_to(repo, &start.work_target.repo_selector)
    {
        return false;
    }
    let Ok(output) = crate::bounded_process::Command::new("git")
        .args(["for-each-ref", "--format=%(objectname)",
            &format!("refs/heads/{}", start.branch),
            &format!("refs/remotes/origin/{}", start.branch)])
        .current_dir(repo).measurement_output()
    else { return false; };
    if !output.status.success() || !output.stderr.is_empty() { return false; }
    let Ok(inventory) = String::from_utf8(output.stdout) else { return false; };
    let tips: std::collections::HashSet<_> = inventory.lines().collect();
    if tips.is_empty() { return false; }
    for tip in tips {
        if !git_commit_is_ancestor(repo, &start.base_sha, tip) { return false; }
        let Some(history) = crate::git_evidence::git_text(repo, &[
            "log", "-n", "201", "--format=%H%x1f%s%x1e",
            &format!("{}..{tip}", start.base_sha), "--",
        ]) else { return false; };
        let records: Vec<_> = history.split('\u{1e}').map(str::trim).filter(|record| !record.is_empty()).collect();
        if records.len() > 200 { return false; }
        for record in records {
            let Some((sha, subject)) = record.split_once('\u{1f}') else { return false; };
            if identity.matches_known_commit(sha) || !message_claims_other_task(subject, Some(&task.id)) {
                return false;
            }
        }
    }
    true
}

/// cas-f43d: no tracked change and no untracked file outside `.cas`.
pub(super) fn checkout_is_clean(worktree: &std::path::Path) -> bool {
    crate::bounded_process::Command::new("git").arg("-C").arg(worktree)
        .args(["status", "--porcelain", "--", ".", ":(exclude).cas", ":(exclude).cas/**"])
        .output().is_ok_and(|out| out.status.success() && out.stdout.is_empty())
}

/// Whether the task has any durable delivery or handoff evidence that makes a
/// no-delivery close ineligible. Retarget safety uses the same evidence gate:
/// only an otherwise empty source can have its recorded start rebound.
pub(crate) fn has_recorded_no_delivery_state(task: &Task, receipt: Option<&str>) -> bool {
    recorded_no_delivery_state(task, receipt, false)
}

/// `prior_cycle` exempts only the code identity a reopen retained from an
/// ended delivery cycle; the caller must prove that identity landed.
pub(super) fn recorded_no_delivery_state(task: &Task, receipt: Option<&str>, prior_cycle: bool) -> bool {
    let delivery = &task.deliverables;
    task.execution_note.is_some()
        || task.branch.is_some()
        || receipt.is_some()
        || !handoff_prior_holders(&task.notes).is_empty()
        || (!prior_cycle && (has_recorded_code_delivery(task)
            || delivery.parked_branch.is_some()
            || delivery.review_envelope.is_some()
            || delivery.green_merge_commit.is_some()))
        || delivery.factory_branch_anchor.is_some()
        || !delivery.handoff_branches.is_empty()
        || delivery.integration_batch.is_some()
        || delivery.delivery_pr_number.is_some()
        || delivery.negative_result.is_some()
        || delivery.evidence_only.is_some()
        || delivery.merge_conflicted
        || delivery.declined_factory_branch_anchors.as_ref().is_some_and(|anchors| !anchors.is_empty())
}

/// GH #1695: a reopen ends the delivery cycle and keeps its commits as
/// history. A revalidation cycle that delivers nothing may declare
/// no_delivery only when that retained identity is already on the target.
/// Returns the retained tips when the task has that shape; landing is
/// measured by the caller.
pub(super) fn prior_cycle_tips(task: &Task) -> Option<Vec<String>> {
    let delivery = &task.deliverables;
    if delivery.delivery_cycle == 0 || delivery.factory_branch_start.is_none() {
        return None;
    }
    let mut tips: Vec<String> = delivery.historical_factory_branch_anchors.iter()
        .chain(&delivery.commit_hash)
        .chain(&delivery.merge_commit)
        .chain(&delivery.delivery_pr_merge_commit)
        .chain(&delivery.green_merge_commit)
        .map(|tip| tip.trim().to_string())
        .filter(|tip| !tip.is_empty())
        .collect();
    tips.sort_unstable();
    tips.dedup();
    (!tips.is_empty()).then_some(tips)
}

/// Refusals retain the measured commit identities and containing refs, including
/// remote-only work. An unreachable recorded commit still refuses, explicitly.
pub(super) fn no_delivery_commit_refusal(
    repo: &std::path::Path,
    commits: &[String],
    refs: &std::collections::HashMap<String, String>,
) -> String {
    let evidence = commits.iter().map(|commit| {
        let mut branches: Vec<_> = refs.iter()
            .filter(|(_, tip)| git_commit_is_ancestor(repo, commit, tip))
            .map(|(reference, _)| reference.as_str()).collect();
        branches.sort_unstable();
        format!("{commit} [{}]", if branches.is_empty() {
            "no reachable branch found".into()
        } else { branches.join(", ") })
    }).collect::<Vec<_>>().join("; ");
    format!("task-attributed commits are recorded: {evidence}")
}

/// Prove absence for a fresh no_delivery declaration, rather than interpreting
/// an empty diff (or a failed Git probe) as permission to bypass delivery gates.
/// Inspect both local and origin refs: a merged local lane cannot hide a newer
/// remote delivery. All measurements use immutable IDs from one ref inventory.
// gate-audit[evidence_only]: selector Disposition measurement excludes mutually exclusive declarations; does not waive delivery policy.
// gate-audit[negative_result]: selector Disposition measurement excludes mutually exclusive declarations; does not waive delivery policy.
pub(super) fn measure_no_delivery(
    repo: &std::path::Path,
    task: &Task,
    target: &str,
    receipt: Option<&str>,
    window: Option<&TaskCommitReceiptWindow>,
    supervisor_source_recovery: bool,
) -> Result<String, String> {
    let delivery = &task.deliverables;
    const RECORDED: &str = "recorded delivery, methodology or handoff evidence exists; use the ordinary close contract.";
    let prior_tips = prior_cycle_tips(task);
    if recorded_no_delivery_state(task, receipt, prior_tips.is_some()) {
        return Err(RECORDED.into());
    }
    let window = window.ok_or("task attribution is unavailable")?;
    // A successful inventory distinguishes truly absent refs from failed
    // existence probes. Every present relevant ref must also resolve/read.
    let output = crate::bounded_process::Command::new("git")
        .args(["for-each-ref", "--format=%(refname) %(objectname)", "refs/heads/", "refs/remotes/"])
        .current_dir(repo).measurement_output()
        .map_err(|_| "Git ref inventory is unavailable")?;
    if !output.status.success() || !output.stderr.is_empty() {
        return Err("Git ref inventory failed; missing delivery cannot be proven".into());
    }
    let inventory = String::from_utf8(output.stdout).map_err(|_| "Git ref inventory is unreadable")?;
    let mut refs = std::collections::HashMap::new();
    for line in inventory.lines() {
        let (name, sha) = line.split_once(' ').ok_or("Git ref inventory is malformed")?;
        refs.insert(name.to_string(), sha.to_string());
    }
    let origin_target = format!("refs/remotes/origin/{target}");
    let target_ref = if task.delivery_mode != cas_types::DeliveryMode::LocalMerge
        && refs.contains_key(&origin_target)
    {
        origin_target
    } else {
        target.to_string()
    };
    let resolve_target = || resolve_branch_sha(repo, &format!("{target_ref}^{{commit}}"))
        .ok_or("integration target is unavailable");
    // The landed prior cycle is the only identity exempt from absence; any
    // unlanded retained tip keeps the ordinary close contract.
    let landed = match prior_tips.as_ref() {
        Some(tips) => {
            let target_sha = resolve_target()?;
            if !tips.iter().all(|tip| git_commit_is_ancestor(repo, tip, &target_sha)) {
                return Err(RECORDED.into());
            }
            tips.clone()
        }
        None => Vec::new(),
    };
    let is_landed = |commit: &str| landed.iter().any(|tip| git_commit_is_ancestor(repo, commit, tip));
    let unlanded: Vec<String> = window.identity.known_commits.iter()
        .filter(|commit| !is_landed(commit)).cloned().collect();
    if !unlanded.is_empty() {
        return Err(no_delivery_commit_refusal(repo, &unlanded, &refs));
    }
    let target_sha = resolve_target()?;
    let source = task.deliverables.factory_branch_start.as_ref();
    let source_identity_mismatch = source.is_some_and(|start|
        task.assignee.as_deref() != Some(start.assignee.as_str())
            || delivery.work_target.as_ref() != Some(&start.work_target));
    if source_identity_mismatch && !supervisor_source_recovery {
        return Err("recorded task source does not match its delivery identity".into());
    }
    let mut measured = Vec::new();
    // A validated start positively identifies this task's lane. The shared
    // checkout and reusable worker branch can now belong to A or C; neither
    // supplies B's delivery evidence. Legacy tasks without a start retain
    // their conservative inventory instead of guessing that work is absent.
    let candidates = if let Some(start) = source {
        vec![start.branch.clone()]
    } else {
        let head = resolve_branch_sha(repo, "HEAD^{commit}").ok_or("checkout HEAD is unavailable")?;
        measured.push(("HEAD".to_string(), head));
        task_delivery_branch_candidates(task)
    };
    for candidate in candidates {
        for reference in [format!("refs/heads/{candidate}"), format!("refs/remotes/origin/{candidate}")] {
            if let Some(sha) = refs.get(&reference) {
                measured.push((reference, sha.clone()));
            }
        }
    }
    if source_identity_mismatch || measured.is_empty() {
        // GH #2256: an explicit supervisor declaration can prove absence after
        // peer ownership changes. Never rewrite the start or infer absence from
        // approval/empty diffs. The original base must be integrated in this
        // same repository, and every reachable branch must lack task claims.
        let start = source.filter(|start| supervisor_source_recovery
            && delivery.work_target.as_ref().is_some_and(|target|
                target.repo_selector == start.work_target.repo_selector)
            && crate::mcp::tools::core::task::repo_context::repo_answers_to(
                repo, &start.work_target.repo_selector)
            && is_safe_git_refname(&start.branch)
            && matches!(start.base_sha.len(), 40 | 64)
            && start.base_sha.bytes().all(|byte| byte.is_ascii_hexdigit())
            && git_commit_is_ancestor(repo, &start.base_sha, &target_sha))
            .ok_or("recorded task source is unavailable or mismatched; an integrated source base in the same repository is required")?;
        let mut args = vec!["log", "--format=%H%x1f%B%x1e", "--regexp-ignore-case",
            "--fixed-strings", "--grep", task.id.as_str()];
        args.extend(refs.values().map(String::as_str));
        args.push("--");
        let history = crate::git_evidence::git_text(repo, &args)
            .ok_or("reachable branch attribution is unavailable")?;
        let mut commits = Vec::new();
        for record in history.split('\u{1e}').map(str::trim).filter(|record| !record.is_empty()) {
            let (sha, message) = record.split_once('\u{1f}')
                .ok_or("reachable branch attribution is unreadable")?;
            if message_references_task(message, &task.id)
                && !task_attribution::commit_claims_another_task(repo, sha, &window.identity)
            {
                commits.push(sha.to_string());
            }
        }
        if !commits.is_empty() {
            return Err(no_delivery_commit_refusal(repo, &commits, &refs));
        }
        if measured.is_empty() {
            measured.push((format!("recorded source base {}", start.branch), start.base_sha.clone()));
        }
    }
    for (reference, sha) in &measured {
        if !matches!(known_unmerged_factory_commits(repo, sha, &target_sha), KnownUnmergedCount::KnownZero) {
            return Err(format!("{reference}@{sha} has unmerged work or unreadable history"));
        }
        if !landed.is_empty() {
            // The landed cycle is on every measured tip; only this cycle's
            // graph, after its start and beyond the landed tips, may be empty.
            let start = delivery.factory_branch_start.as_ref().ok_or(RECORDED)?;
            let mut args = vec!["log".to_string(), "--format=%H%x1f%B%x1e".into(),
                sha.clone(), target_sha.clone(), format!("^{}", start.base_sha)];
            args.extend(landed.iter().map(|tip| format!("^{tip}")));
            args.push("--".into());
            let history = crate::git_evidence::git_text(repo, &args.iter().map(String::as_str).collect::<Vec<_>>())
                .ok_or("revalidation cycle history is unavailable")?;
            let mut commits = Vec::new();
            for record in history.split('\u{1e}').map(str::trim).filter(|record| !record.is_empty()) {
                let (commit, message) = record.split_once('\u{1f}')
                    .ok_or("revalidation cycle history is unreadable")?;
                if message_references_task(message, &task.id)
                    && !task_attribution::commit_claims_another_task(repo, commit, &window.identity)
                {
                    commits.push(commit.to_string());
                }
            }
            if !commits.is_empty() {
                return Err(no_delivery_commit_refusal(repo, &commits, &refs));
            }
            continue;
        }
        if !matches!(task_attribution::branch_task_claims(repo, sha, &window.identity), Some((None, _))) {
            return Err(format!("{reference}@{sha} contains task commits or unreadable ownership"));
        }
        // Check task-life attribution on each measured tip as well as its
        // recent ownership. A net-empty diff alone never proves no delivery.
        if task_attribution::has_delivery_commits(repo, &target_sha, window, sha) != Some(false)
        {
            return Err(format!("{reference}@{sha} has task delivery commits or unknown attribution"));
        }
    }
    Ok(format!(
        "Measured repo={} target={target_ref}@{target_sha}; no recorded delivery, task-attributed commits or unmerged commits across [{}].",
        repo.display(), measured.iter().map(|(reference, sha)| format!("{reference}@{sha}")).collect::<Vec<_>>().join(", "),
    ))
}

/// GH #1133, #1147, #1151: whether a `no-code` task has no commit of its own.
/// Such a task delivers through its portable proof, so close resolves no
/// delivery branch for it. The worker's lane may end in another task's
/// delivery, and an anchor recorded for that delivery by an earlier park is
/// not this task's either. Own commits are explicit: a commit receipt, a
/// recorded code delivery, an anchor not claimed by another
/// task, a commit on the lane naming this task, or an unmerged lane commit
/// that does not claim another task (unnamed work may be this task's, see
/// cas-2387). Any of those keeps every ordinary delivery gate. An allocated
/// per-task branch is judged by the same history rules as the worker's lane.
///
/// GH #1167: once a supervisor has cleared a no-code task's work target
/// (proof_scope_fix target_repo=""), nothing can be merged on its behalf, so
/// only worker-lane commits that name this task count as its own; an unnamed
/// lane commit does not. A retained delivery anchor stays binding either way
/// (cas-3067). cas-3b42: a task that simply never had a work target (a
/// trunk-fallback task) is not reviewed; it keeps the cas-2387 rule.
pub(crate) fn no_code_task_without_own_commits(
    repo_path: &std::path::Path,
    task: &Task,
    target: &str,
    receipt: Option<&str>,
) -> bool {
    no_code_task_without_own_commits_judged(
        repo_path,
        task,
        target,
        receipt,
        task.deliverables.work_target.is_none() && task.deliverables.work_target_cleared,
    )
}

/// [`no_code_task_without_own_commits`] with the lane rule explicit.
/// `named_only` counts only worker-lane commits that name this task as its
/// own (a supervisor-reviewed path: a cleared work target, or evidence_only);
/// otherwise unnamed lane work may be this task's (cas-2387).
pub(crate) fn no_code_task_without_own_commits_judged(
    repo_path: &std::path::Path,
    task: &Task,
    target: &str,
    receipt: Option<&str>,
    named_only: bool,
) -> bool {
    task.execution_note.as_deref() == Some("no-code")
        && task_without_own_commits_judged(repo_path, task, target, receipt, named_only)
}

/// [`no_code_task_without_own_commits_judged`] without the declared
/// methodology: whether the task has no commit of its own, by the same
/// explicit evidence. cas-b38a: a supervisor's evidence_only review of an
/// operations task that never declared a methodology uses it, so a task whose
/// work was a pull request elsewhere closes on that evidence.
pub(crate) fn task_without_own_commits_judged(
    repo_path: &std::path::Path,
    task: &Task,
    target: &str,
    receipt: Option<&str>,
    named_only: bool,
) -> bool {
    let delivery = &task.deliverables;
    if task.task_type == TaskType::Epic
        || receipt.is_some()
        || delivery.integration_batch.is_some()
        || !delivery.files_changed.is_empty()
        || delivery.commit_hash.is_some()
        || delivery.merge_commit.is_some()
        || delivery.delivery_pr_merge_commit.is_some()
    {
        return false;
    }
    let identity = TaskCommitIdentity {
        superseded_commits: Vec::new(),
        approved_merge_parents: Vec::new(),
        start_base: None,
        task_id: Some(task.id.clone()),
        known_commits: Vec::new(),
    };
    if delivery
        .factory_branch_anchor
        .iter()
        .chain(&delivery.historical_factory_branch_anchors)
        .any(|anchor| !task_attribution::commit_claims_another_task(repo_path, anchor, &identity))
    {
        return false;
    }
    // GH #1177: allocating a per-task branch does not create a delivery.
    // It may still contain only inherited foreign work, including the commit
    // an earlier false park recorded as this no-code task's anchor. Judge its
    // history by the same ownership rules as the plain and handoff lanes.
    let lanes = task.assignee.as_deref().into_iter().flat_map(|assignee| {
        worker_task_branch_ref(repo_path, assignee, &task.id)
            .into_iter()
            .chain(std::iter::once(format!("factory/{assignee}")))
    }).chain(delivery.parked_branch.clone())
        .chain(delivery.handoff_branches.iter().cloned());
    for lane in lanes {
        let lane = lane.strip_prefix("origin/").unwrap_or(&lane).to_string();
        for reference in [lane.clone(), format!("origin/{lane}")] {
            if !is_safe_git_refname(&reference) || !git_ref_exists(repo_path, &reference) {
                continue;
            }
            if !matches!(
                task_attribution::branch_task_claims(repo_path, &reference, &identity),
                Some((None, _))
            ) || (!named_only
                && task_attribution::lane_commits_all_claim_other_tasks(
                    repo_path, &reference, target, &identity,
                    task_attribution::released_trunk_ref(repo_path, target)
                        .filter(|reference| reference.starts_with("refs/remotes/"))
                        .as_deref(),
                ) != Some(true))
            {
                return false;
            }
        }
    }
    true
}
