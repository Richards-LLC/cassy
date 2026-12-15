//! Pushed task receipts, the declared pre-close hook and parked anchor advances.
use super::*;

// gate-audit[forward]: G-41 Pre-close context validation supplies the enclosing hook gate.
pub(super) fn target_only_receipt_lint_parent(
    repo: &std::path::Path,
    receipt: &str,
) -> Result<String, String> {
    resolve_branch_sha(repo, &format!("{receipt}^1")).ok_or_else(|| {
        format!(
            "PRE-CLOSE HOOK CONTEXT REJECTED: target-only receipt {receipt} has no resolvable \
             first parent, so structural lint cannot establish a non-empty delivery range."
        )
    })
}

/// Return whether `tip` carries a non-empty change attributable to `task`.
///
/// A parked anchor is durable task identity even after a supervisor-directed
/// rebase rewrites its object id. Prefer the task id in the current commit
/// message, then fall back to patch equivalence with the parked anchor when
/// that historical object is still available. The first-parent diff must be
/// non-empty in either case; target ancestry alone is not delivery evidence.
pub(super) fn task_tip_has_non_empty_attributed_diff(
    repo_path: &std::path::Path,
    task: &cas_types::Task,
    tip: &str,
    parked_anchor: Option<&str>,
) -> bool {
    use crate::bounded_process::Command;

    if !git_ref_exists(repo_path, tip) {
        return false;
    }
    let tip_parent = format!("{tip}^1");
    let diff = Command::new("git")
        .args(["diff", "--name-only", &tip_parent, tip, "--"])
        .current_dir(repo_path)
        .output();
    let has_non_empty_diff = matches!(
        diff,
        Ok(output) if output.status.success()
            && String::from_utf8_lossy(&output.stdout)
                .lines()
                .any(|line| !line.trim().is_empty())
    );
    if !has_non_empty_diff {
        return false;
    }

    let identity = task_commit_identity(task, None);
    commit_is_task_attributable(repo_path, tip, &identity)
        || parked_anchor.is_some_and(|anchor| commits_have_equivalent_patch(repo_path, anchor, tip))
}

/// Compare the first-parent patches of two commits. Rebase changes commit
/// ids and can change context, while the stable patch id preserves the task's
/// delivery identity when the original anchor remains as a dangling object.
pub(super) fn commits_have_equivalent_patch(repo_path: &std::path::Path, left: &str, right: &str) -> bool {
    use std::io::Write;
    use crate::bounded_process::Command;
    use std::process::Stdio;

    if left.is_empty()
        || right.is_empty()
        || left.starts_with('-')
        || right.starts_with('-')
        || !git_ref_exists(repo_path, left)
        || !git_ref_exists(repo_path, right)
    {
        return false;
    }

    let patch_id = |commit: &str| {
        let parent = format!("{commit}^1");
        let diff = Command::new("git")
            .args(["diff", &parent, commit, "--"])
            .current_dir(repo_path)
            .output()
            .ok()
            .filter(|output| output.status.success())?;
        if diff.stdout.is_empty() {
            return None;
        }
        let mut patch_id = Command::new("git")
            .args(["patch-id", "--stable"])
            .current_dir(repo_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        patch_id.stdin.as_mut()?.write_all(&diff.stdout).ok()?;
        let output = patch_id.wait_with_output().ok()?;
        if !output.status.success() {
            return None;
        }
        String::from_utf8_lossy(&output.stdout)
            .split_whitespace()
            .next()
            .map(str::to_string)
    };

    patch_id(left) == patch_id(right)
}

// gate-audit[forward]: G-41 Pure pre-close refusal renderer; no acceptance path.
pub(super) fn stale_rebased_anchor_rejection(
    task_id: &str,
    parked_anchor: &str,
    current_tip: Option<&str>,
    parent_branch: &str,
) -> String {
    let retry = current_tip
        .map(|tip| {
            format!(
                " The current worker branch tip is `{tip}`. If that commit carries this task's work, park it with `{tool_prefix}task action=close id={task_id} commit_receipt={tip}`; the supervisor merges the delivery into `{parent_branch}`."
            , tool_prefix = crate::mcp::tools::core::guidance::caller_prefix())
        })
        .unwrap_or_else(|| {
            " No task-owned replacement tip was established; the shared checkout's HEAD is not a delivery receipt.".to_string()
        });
    format!(
        "PRE-CLOSE HOOK CONTEXT REJECTED: recorded task anchor `{parked_anchor}` is no longer reachable from the validated task worktree branch after a history rewrite. No close-time executable gate was run. {retry}\n\nIf the current tip cannot be merged or its task attribution is unclear, ask the supervisor to verify the delivery and re-anchor/reconcile task `{task_id}` before retrying close."
    )
}

/// The HEAD commit of each checkout of `repo_path` whose directory is named
/// for `assignee` (a System-B worker worktree is `<base>/<assignee>`).
pub(super) fn worker_worktree_heads(repo_path: &std::path::Path, assignee: &str) -> Vec<(String, String)> {
    if !is_safe_path_component(assignee) {
        return Vec::new();
    }
    let Ok(output) = crate::bounded_process::Command::new("git")
        .args(["worktree", "list", "--porcelain"])
        .current_dir(repo_path)
        .measurement_output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let mut heads = Vec::new();
    let mut path: Option<String> = None;
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        if let Some(worktree) = line.strip_prefix("worktree ") {
            path = Some(worktree.to_string());
        } else if let Some(head) = line.strip_prefix("HEAD ")
            && let Some(worktree) = path.take()
            && std::path::Path::new(&worktree)
                .file_name()
                .is_some_and(|name| name == assignee)
        {
            heads.push((worktree, head.trim().to_string()));
        }
    }
    heads
}

/// cas-f1f4 (GH #1087): where a parked anchor that the live target does not
/// yet contain is still the task's delivery, for a close that has no
/// validated task worktree (a supervisor close, for one). A stacked delivery
/// — task B committed on top of task A's tip — leaves A's anchor behind the
/// worker's HEAD, and the close must still park A for merge. The anchor
/// counts when it is an ancestor of the assignee's worker worktree HEAD or of
/// one of the task's delivery branches, locally or on origin. Returns the
/// ref it was found under, or `None` when it is unreachable from all of them.
pub(super) fn parked_anchor_delivery_ref(
    repo_path: &std::path::Path,
    task: &Task,
    anchor: &str,
) -> Option<String> {
    if let Some(assignee) = task.assignee.as_deref() {
        for (worktree, head) in worker_worktree_heads(repo_path, assignee) {
            if git_commit_is_ancestor(repo_path, anchor, &head) {
                return Some(format!("worker worktree {worktree} HEAD"));
            }
        }
    }
    for branch in task_delivery_branch_candidates(task) {
        for refname in [format!("refs/heads/{branch}"), format!("refs/remotes/origin/{branch}")] {
            if git_ref_exists(repo_path, &refname)
                && git_commit_is_ancestor(repo_path, anchor, &refname)
            {
                return Some(refname);
            }
        }
    }
    None
}

/// Validate an explicit recovery boundary against the live remote in the
/// task's declared repository. Local branches and cached origin refs cannot
/// authorize a retired-worker close or a reopened QA request.
/// Callers must establish live registered supervisor authority first.
// gate-audit[forward]: G-41 Receipt validation for declared pre-close context; run_declared_pre_close_hook returns the coded refusal.
pub(crate) fn validate_pushed_task_receipt(
    task: &Task,
    context: &crate::mcp::tools::core::task::repo_context::RepoContext,
    receipt: &str,
) -> Result<(String, String), String> {
    let receipt = receipt.trim();
    if !matches!(receipt.len(), 40 | 64)
        || !receipt.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err("PUSHED TASK RECEIPT REJECTED: supply the full hexadecimal commit SHA".into());
    }
    let own_task = task.assignee.as_deref()
        .map(|assignee| crate::factory_isolation::worker_task_branch(assignee, &task.id));
    let candidates = task_delivery_branch_candidates(task);
    for branch in candidates {
        // A shared worker lane is not task identity without a durable record.
        if own_task.as_deref() != Some(branch.as_str())
            && task.deliverables.parked_branch.as_deref() != Some(branch.as_str())
            && !task.deliverables.handoff_branches.contains(&branch)
            && task.deliverables.factory_branch_start.as_ref().map(|start| start.branch.as_str()) != Some(branch.as_str())
        {
            continue;
        }
        let Some(pushed) = crate::qa_pass::pushed_branch_tip(&context.repo_root, &branch) else {
            continue;
        };
        if !pushed.eq_ignore_ascii_case(receipt) {
            continue;
        }
        let refspec = format!("+refs/heads/{branch}:refs/remotes/origin/{branch}");
        if run_bounded_git_fetch(&context.repo_root, &["fetch", "--quiet", "--no-tags", "origin", &refspec])
            != BoundedFetch::Succeeded
        {
            return Err(format!("PUSHED TASK RECEIPT REJECTED: cannot fetch live task branch {branch}"));
        }
        let remote = format!("refs/remotes/origin/{branch}");
        let tip = resolve_task_commit_receipt_sha(&context.repo_root, receipt)?;
        if resolve_branch_sha(&context.repo_root, &remote).as_deref() != Some(tip.as_str()) {
            return Err("PUSHED TASK RECEIPT REJECTED: remote task tip changed during validation; retry with its current SHA".into());
        }
        fetch_parent_branch_best_effort(&context.repo_root, &context.target_branch);
        let (target, _) = preferred_live_target_ref_for_delivery(
            &context.repo_root, &context.target_branch, task.delivery_mode);
        if git_merge_base(&context.repo_root, &target, &tip).is_none() {
            return Err("PUSHED TASK RECEIPT REJECTED: delivery has no common history with the declared target".into());
        }
        let attributed = task_tip_has_non_empty_attributed_diff(
            &context.repo_root, task, &tip, task.deliverables.factory_branch_anchor.as_deref());
        let correction = task.deliverables.factory_branch_anchor.as_deref().is_some_and(|anchor| {
            parked_anchor_advance_with_target_is_attributable(
                &context.repo_root, anchor, &tip, &task.id, None, &target)
        });
        // cas-d9d38: a rebound lane is attributed the way rebind approved it,
        // by its validated start-to-tip delivery, not a parked anchor.
        let started = !attributed && !correction
            && task.deliverables.factory_branch_start.as_ref().is_some_and(|start| start.branch == branch)
            && task_attribution::started_delivery(&context.repo_root, task).ok().flatten()
                .is_some_and(|delivery| resolve_branch_sha(&context.repo_root, &delivery.branch).as_deref() == Some(tip.as_str()));
        if !attributed && !correction && !started {
            return Err(format!("PUSHED TASK RECEIPT REJECTED: {tip} is not attributable to task {}", task.id));
        }
        return Ok((branch, tip));
    }
    Err(format!(
        "PUSHED TASK RECEIPT REJECTED: {receipt} is not the live pushed tip of task {}'s per-task or recorded delivery branch in {}. Push that branch and retry; a local ref, stale origin ref, or unrelated branch is insufficient.",
        task.id, context.repo_root.display()))
}

// gate-audit[forward]: G-41 Pure diagnostic for the declared pre-close hook; does not accept a waiver.
// gate-audit[supervisor_override]: selector Alters recovery guidance only; no authorization decision.
// gate-audit[reachable_from_worktree]: selector Renders measured reachability in a refusal, never grants a bypass.
pub(super) fn pre_close_unreachable_rejection(
    task_id: &str,
    commit: &str,
    evidence_source: &str,
    target_branch: &str,
    target_ref: &str,
    target_ref_source: &str,
    reachable_from_worktree: bool,
    supervisor_override: bool,
) -> String {
    let worktree_status = if reachable_from_worktree {
        "reachable from the validated task worktree"
    } else {
        "not reachable from the validated task worktree"
    };
    let override_semantics = if supervisor_override {
        "supervisor_override=true does not bypass this pre-close context check; it is honored only by later review/verification gates that explicitly support the override, while merge and delivery-state gates remain mandatory"
    } else {
        "supervisor_override=true may be used by an authenticated supervisor for later review/verification gates that explicitly support the override, but it does not bypass this pre-close context check"
    };
    format!(
        "PRE-CLOSE HOOK CONTEXT REJECTED: task `{task_id}` commit evidence `{commit}` from {evidence_source} is {worktree_status} and is not reachable from the live target_branch `{target_branch}` resolved as `{target_ref}` ({target_ref_source}). No close-time executable gate was run. {override_semantics}."
    )
}

// gate[G-41 park as-of]: Declared pre-close hook (pre-close hook failed, unreachable, target-only, stale anchor)
// gate-audit[supervisor_override]: selector Selects a separately validated pushed-receipt recovery context; the declared pre-close hook still runs.
pub(crate) fn run_declared_pre_close_hook(
    task: &cas_types::Task,
    repo_context: &crate::mcp::tools::core::task::repo_context::RepoContext,
    worker_worktree_path: Option<&std::path::Path>,
    commit_receipt: Option<&str>,
    supervisor_override: bool,
) -> Result<cas_types::PreCloseHookEvidence, String> {
    let receipt_repo = worker_worktree_path.unwrap_or(&repo_context.repo_root);
    // cas-92da (#272 cherry-pick variant) and GH #818: refresh the declared
    // target before every context decision. A worker's local target ref can
    // remain behind a supervisor merge, while origin/<target_branch> carries
    // the live delivery. The resolver below then prefers origin/ when present.
    fetch_parent_branch_best_effort(receipt_repo, &repo_context.target_branch);
    task_attribution::started_delivery(receipt_repo, task)?;
    let (live_target_ref, live_target_source) = preferred_live_target_ref_for_delivery(
        receipt_repo,
        &repo_context.target_branch,
        task.delivery_mode,
    );
    let normalized_receipt = commit_receipt
        .map(|receipt| resolve_task_commit_receipt_sha(receipt_repo, receipt))
        .transpose()
        .map_err(|error| format!("PRE-CLOSE HOOK CONTEXT REJECTED: commit_receipt {error}"))?;
    let released_receipt = normalized_receipt.as_deref().filter(|receipt| {
        released_epic_merge_ref(receipt_repo, task, &repo_context.target_branch, receipt).is_some()
    });
    // Preserve both ordinary integration views and local_merge's local-only
    // authority. Only an epic's proven release merge gets the default-branch door.
    let target_contains = |repo: &std::path::Path, commit: &str| {
        released_receipt == Some(commit)
            || if task.task_type == TaskType::Epic || task.delivery_mode == cas_types::DeliveryMode::LocalMerge {
                git_commit_is_ancestor(repo, commit, &live_target_ref)
            } else {
                commit_is_merged_into_parent(repo, commit, &repo_context.target_branch)
            }
    };
    let derived_epic_anchor = (worker_worktree_path.is_none()
        && task.task_type == TaskType::Epic
        && normalized_receipt.is_none())
        .then(|| task.branch.as_deref())
        .flatten()
        .and_then(|epic_branch| {
            resolve_epic_close_anchor(
                receipt_repo,
                epic_branch,
                &repo_context.target_branch,
            )
            .or_else(|| {
                (is_safe_git_refname(epic_branch)
                    && resolve_branch_sha(receipt_repo, &preferred_diff_target_ref(receipt_repo, epic_branch))
                        .is_none())
                .then(|| resolve_branch_sha(receipt_repo, &live_target_ref))
                .flatten()
            })
        });
    let (execution_root, worktree_branch, task_tip, lint_parent) = match worker_worktree_path {
        Some(path) => {
            let head_branch = git_branch_name(path).ok_or_else(|| {
                "PRE-CLOSE HOOK CONTEXT REJECTED: task worktree has detached or unreadable HEAD"
                    .to_string()
            })?;
            // cas-a7ed: a parked task is measured on its own delivery branch.
            // While it awaits merge the worker's shared worktree may already
            // be on its next task's per-task branch; that checkout is neither
            // this task's evidence nor a history rewrite, and its tip is
            // never offered as this task's receipt.
            // A task that names no delivery branch keeps measuring HEAD.
            let candidates = task_delivery_branch_candidates(task);
            let own_ref: Option<String> = if task.status == TaskStatus::AwaitingMerge
                && !candidates.is_empty()
                && !candidates.contains(&head_branch)
            {
                task_delivery_branch(path, task)
            } else {
                Some("HEAD".to_string())
            };
            let measure_ref = own_ref.clone().unwrap_or_else(|| "HEAD".to_string());
            let branch = if measure_ref == "HEAD" {
                head_branch
            } else {
                measure_ref.trim_start_matches("origin/").to_string()
            };
            let parked_anchor = task.deliverables.factory_branch_anchor.as_deref();
            let own_tip = || own_ref.as_deref()
                .and_then(|own| resolve_branch_sha(path, own))
                .filter(|tip| {
                    // A shared checkout may now belong to another task. Its
                    // subject's ownership wins over incidental body mentions.
                    !task_attribution::commit_claims_another_task(
                        path, tip, &task_commit_identity(task, None),
                    ) && task_tip_has_non_empty_attributed_diff(path, task, tip, parked_anchor)
                });
            let mut reanchored = false;
            let tip = normalized_receipt
                .clone()
                .or_else(|| {
                    let anchor = parked_anchor?;
                    let current_tip = resolve_branch_sha(path, &measure_ref);
                    let anchor_reachable = git_ref_exists(path, anchor)
                        && git_commit_is_ancestor(path, anchor, &measure_ref);
                    if anchor_reachable {
                        return Some(anchor.to_string());
                    }

                    // The parked anchor may have been rewritten out of every
                    // branch by a supervisor-directed rebase. Refresh the
                    // target before deciding whether the current tip is the
                    // task's integrated replacement.
                    fetch_parent_branch_best_effort(path, &repo_context.target_branch);
                    let current_tip = current_tip?;
                    if commit_is_merged_into_parent(path, &current_tip, &repo_context.target_branch)
                        && task_tip_has_non_empty_attributed_diff(
                            path,
                            task,
                            &current_tip,
                            parked_anchor,
                        )
                    {
                        reanchored = true;
                        return Some(current_tip);
                    }
                    Some(anchor.to_string())
                })
                .or_else(|| resolve_branch_sha(path, &measure_ref))
                .ok_or_else(|| {
                    "PRE-CLOSE HOOK CONTEXT REJECTED: cannot resolve task-owned commit tip"
                        .to_string()
                })?;
            if !git_ref_exists(path, &tip) {
                if normalized_receipt.is_none()
                    && let Some(anchor) = parked_anchor
                {
                    return Err(stale_rebased_anchor_rejection(
                        &task.id,
                        anchor,
                        own_tip().as_deref(),
                        &repo_context.target_branch,
                    ));
                }
                return Err(format!(
                    "PRE-CLOSE HOOK CONTEXT REJECTED: task commit evidence `{tip}` from {} does not resolve in the validated worktree repository; live target_branch `{}` resolved as `{}` ({}). No close-time executable gate was run.",
                    if normalized_receipt.is_some() {
                        "commit_receipt"
                    } else {
                        "factory_branch_anchor"
                    },
                    repo_context.target_branch,
                    live_target_ref,
                    live_target_source,
                ));
            }
            let reachable_from_worktree = git_commit_is_ancestor(path, &tip, &measure_ref);
            let receipt_reachable_from_target =
                normalized_receipt.as_deref().is_some_and(|receipt| {
                    target_contains(path, receipt)
                });
            if !reachable_from_worktree && !receipt_reachable_from_target {
                if normalized_receipt.is_none()
                    && let Some(anchor) = parked_anchor
                {
                    return Err(stale_rebased_anchor_rejection(
                        &task.id,
                        anchor,
                        own_tip().as_deref(),
                        &repo_context.target_branch,
                    ));
                }
                return Err(pre_close_unreachable_rejection(
                    &task.id,
                    &tip,
                    if normalized_receipt.is_some() {
                        "commit_receipt"
                    } else {
                        "factory_branch_anchor"
                    },
                    &repo_context.target_branch,
                    &live_target_ref,
                    live_target_source,
                    reachable_from_worktree,
                    supervisor_override,
                ));
            }
            let lint_parent = if reanchored {
                // The target already contains the replacement tip, so diffing
                // target..tip would be empty. Its first parent is the narrow,
                // task-attributed delivery range used by the lint instead.
                target_only_receipt_lint_parent(path, &tip)?
            } else if !reachable_from_worktree && receipt_reachable_from_target {
                // A squash/cherry-pick receipt that exists only on the target
                // is itself the merge-base with that target. Diffing target
                // vs receipt is therefore empty and silently disables lint.
                // Measure the delivered commit against its first parent.
                target_only_receipt_lint_parent(path, &tip)?
            } else {
                live_target_ref.clone()
            };
            (path, Some(branch), tip, lint_parent)
        }
        None => {
            let tip = normalized_receipt
                .as_deref()
                .or(derived_epic_anchor.as_deref())
                .or(task.deliverables.factory_branch_anchor.as_deref())
                .ok_or_else(|| {
                    "PRE-CLOSE HOOK CONTEXT REJECTED: declared task repository resolved, but no \
                     task-owned worktree, commit receipt, or factory anchor identifies the code \
                     to check. Retry with commit_receipt=<merged-commit-sha> for the delivered \
                     epic tip (or a target commit carrying its content). No close-time \
                     executable gate was run."
                        .to_string()
                })?;
            if !git_ref_exists(&repo_context.repo_root, tip) {
                return Err(format!(
                    "PRE-CLOSE HOOK CONTEXT REJECTED: task commit evidence `{tip}` from {} does not resolve in the declared repository; live target_branch `{}` resolved as `{}` ({}). No close-time executable gate was run.",
                    if normalized_receipt.is_some() {
                        "commit_receipt"
                    } else {
                        "factory_branch_anchor"
                    },
                    repo_context.target_branch,
                    live_target_ref,
                    live_target_source,
                ));
            }
            // cas-f1f4 (GH #1087): an unmerged parked anchor is still the
            // task's delivery when the worker's HEAD or a delivery branch
            // carries it, e.g. under a later stacked task's commits. The close
            // then parks it for merge; the merge gate still measures it.
            let anchor_is_unmerged_delivery = || {
                normalized_receipt.is_none()
                    && derived_epic_anchor.is_none()
                    && parked_anchor_delivery_ref(&repo_context.repo_root, task, tip).is_some()
            };
            let receipt_is_pushed_recovery = supervisor_override
                && !target_contains(&repo_context.repo_root, tip)
                && normalized_receipt.is_some()
                && validate_pushed_task_receipt(task, repo_context, tip).is_ok();
            if !target_contains(&repo_context.repo_root, tip)
                && !anchor_is_unmerged_delivery()
                && !receipt_is_pushed_recovery
            {
                return Err(pre_close_unreachable_rejection(
                    &task.id,
                    tip,
                    if normalized_receipt.is_some() {
                        "commit_receipt"
                    } else {
                        "factory_branch_anchor"
                    },
                    &repo_context.target_branch,
                    &live_target_ref,
                    live_target_source,
                    false,
                    supervisor_override,
                ));
            }
            let lint_parent = if (normalized_receipt.is_some() && !receipt_is_pushed_recovery)
                || derived_epic_anchor.is_some()
                || (supervisor_override && !receipt_is_pushed_recovery
                    && task.deliverables.factory_branch_anchor.as_deref() == Some(tip))
            {
                target_only_receipt_lint_parent(&repo_context.repo_root, tip)?
            } else {
                live_target_ref.clone()
            };
            (
                repo_context.repo_root.as_path(),
                None,
                tip.to_string(),
                lint_parent,
            )
        }
    };
    match run_lightweight_structural_lint_at_tip(execution_root, Some(&lint_parent), &task_tip) {
        LightweightLintOutcome::Pass => Ok(cas_types::PreCloseHookEvidence {
            repo_selector: repo_context.repo_selector.clone(),
            target_branch: repo_context.target_branch.clone(),
            worktree_branch,
            task_tip: Some(task_tip),
        }),
        LightweightLintOutcome::Fail(message) => Err(message),
        LightweightLintOutcome::PassWithFallback(warning) => {
            tracing::warn!(task_id = %task.id, "{warning}");
            Ok(cas_types::PreCloseHookEvidence {
                repo_selector: repo_context.repo_selector.clone(),
                target_branch: repo_context.target_branch.clone(),
                worktree_branch,
                task_tip: Some(task_tip),
            })
        }
    }
}


/// cas-ba4a: whether every commit in `recorded..candidate` is `task_id`'s, so
/// `candidate` may replace the parked anchor. `candidate` must strictly
/// descend from `recorded`; no commit may name another task; and with
/// `foreign_since` (epoch seconds a sibling task's lease began) none may be
/// committed from then on. Unknown Git state answers no.
pub(crate) fn parked_anchor_advance_is_attributable(
    repo_path: &std::path::Path,
    recorded: &str,
    candidate: &str,
    task_id: &str,
    foreign_since: Option<i64>,
) -> bool {
    if commit_ids_match(recorded, candidate)
        || !is_safe_git_refname(recorded)
        || !is_safe_git_refname(candidate)
        || !git_commit_is_ancestor(repo_path, recorded, candidate)
    {
        return false;
    }
    let Ok(output) = crate::bounded_process::Command::new("git")
        .args([
            "log",
            "--format=%ct%x1f%B%x1e",
            &format!("{recorded}..{candidate}"),
        ])
        .current_dir(repo_path)
        .output()
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let log = String::from_utf8_lossy(&output.stdout);
    // A record that does not parse is unknown history: refuse.
    let Some(commits) = log
        .split('\u{1e}')
        .filter(|record| !record.trim().is_empty())
        .map(|record| {
            let (epoch, message) = record.trim_start().split_once('\u{1f}')?;
            Some((epoch.trim().parse::<i64>().ok()?, message))
        })
        .collect::<Option<Vec<_>>>()
    else {
        return false;
    };
    !commits.is_empty()
        && commits.iter().all(|(epoch, message)| {
            !message_claims_other_task(message, Some(task_id))
                && foreign_since.is_none_or(|since| {
                    *epoch < since.saturating_sub(COMMIT_RECEIPT_CLOCK_SKEW_SECS)
                })
        })
}

/// Regeneration provenance names the task that introduced the generator,
/// not the task delivering these outputs. Only its canonical subject, body
/// and output paths may cross the foreign-task message fence.
pub(super) fn generated_delivery_continuation(
    repo: &std::path::Path,
    commit: &str,
    parent: &str,
    message: &str,
) -> bool {
    let (tag, outputs): (&str, &[&str]) = match message.trim().lines().next() {
        Some("build(builtins): regenerate reference-history from merged history") => (
            "cas-fb11",
            &[REFERENCE_HISTORY_LEDGER, "cas-cli/src/builtins/codex/agents/task-verifier.toml", ".codex/agents/task-verifier.toml"],
        ),
        Some("build(hub-web): regenerate dist from merged sources") => ("cas-0c988", &[]),
        _ => return false,
    };
    let provenance = message.lines().any(|line| {
        line.strip_prefix("Rebuilt by scripts/regenerate-generated-artifacts.sh after merging ")
            .and_then(|line| line.strip_suffix(&format!(" ({tag}).")))
            .is_some_and(|reference| reference == "HEAD"
                || ((9..=64).contains(&reference.len())
                    && reference.bytes().all(|byte| byte.is_ascii_hexdigit())
                    && git_commit_is_ancestor(repo, reference, parent)))
    });
    provenance && git_stdout_lines(repo, &["diff", "--name-only", "--no-renames", parent, commit, "--"])
        .is_ok_and(|paths| !paths.is_empty() && paths.iter().all(|path| {
            if tag == "cas-0c988" { path.starts_with("hub-web/dist/") }
            else { outputs.contains(&path.as_str()) }
        }))
}

/// cas-9668: an epic sync imports sibling commits without transferring the
/// task's delivery identity. Each side parent must belong to the declared
/// target or released trunk to bypass the foreign-task check; direct commits
/// and lease cutoffs still apply. The recorded anchor must lie on the first-parent chain, so a
/// supervisor's integration merge cannot become a worker continuation.
pub(super) fn parked_anchor_advance_with_target_is_attributable(
    repo_path: &std::path::Path,
    recorded: &str,
    candidate: &str,
    task_id: &str,
    foreign_since: Option<i64>,
    target_ref: &str,
) -> bool {
    let upstream: Vec<_> = task_attribution::released_trunk_ref(repo_path, target_ref).into_iter().collect();
    parked_anchor_advance_with_upstream_is_attributable(
        repo_path, recorded, candidate, task_id, foreign_since, target_ref, &upstream,
    )
}

pub(super) fn parked_anchor_advance_with_upstream_is_attributable(
    repo_path: &std::path::Path,
    recorded: &str,
    candidate: &str,
    task_id: &str,
    foreign_since: Option<i64>,
    target_ref: &str,
    upstream: &[String],
) -> bool {
    if parked_anchor_advance_is_attributable(repo_path, recorded, candidate, task_id, foreign_since)
    {
        return true;
    }
    if commit_ids_match(recorded, candidate)
        || !is_safe_git_refname(recorded)
        || !is_safe_git_refname(candidate)
        || !is_safe_git_refname(target_ref)
        || !git_commit_is_ancestor(repo_path, recorded, candidate)
    {
        return false;
    }
    let Ok(output) = crate::bounded_process::Command::new("git")
        .args([
            "log",
            "--first-parent",
            "--format=%H%x1f%P%x1f%ct%x1f%B%x1e",
            &format!("{recorded}..{candidate}"),
            "--",
        ])
        .current_dir(repo_path)
        .output()
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let log = String::from_utf8_lossy(&output.stdout);
    let Some(commits) = log
        .split('\u{1e}')
        .filter(|record| !record.trim().is_empty())
        .map(|record| {
            let (commit, rest) = record.trim_start().split_once('\u{1f}')?;
            let (parents, rest) = rest.split_once('\u{1f}')?;
            let (epoch, message) = rest.split_once('\u{1f}')?;
            Some((
                commit,
                parents.split_whitespace().collect::<Vec<_>>(),
                epoch.trim().parse::<i64>().ok()?,
                message,
            ))
        })
        .collect::<Option<Vec<_>>>()
    else {
        return false;
    };
    // cas-3d57: a sync merge of the released trunk after park is upstream,
    // under the same rule cas-985f applies before park.
    // An anchor reachable only through a side parent is a different delivery.
    commits.last().is_some_and(|(_, parents, _, _)| {
        parents
            .first()
            .is_some_and(|parent| commit_ids_match(parent, recorded))
    }) && commits.iter().all(|(commit, parents, epoch, message)| {
        let target_import = parents.len() > 1
            && parents.iter().skip(1).all(|parent| {
                git_commit_is_ancestor(repo_path, parent, target_ref)
                    || upstream.iter().any(|reference| {
                        git_commit_is_ancestor(repo_path, parent, reference.trim_start_matches('^'))
                    })
            });
        (target_import
            || (parents.len() == 1
                && (!message_claims_other_task(message, Some(task_id))
                    || (message.starts_with(REFERENCE_HISTORY_REGEN_SUBJECT)
                        && is_reference_history_regeneration(repo_path, commit))
                    || generated_delivery_continuation(repo_path, commit, parents[0], message))))
            && foreign_since
                .is_none_or(|since| *epoch < since.saturating_sub(COMMIT_RECEIPT_CLOCK_SKEW_SECS))
    })
}
