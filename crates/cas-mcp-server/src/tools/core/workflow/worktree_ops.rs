use crate::tools::core::imports::*;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use crate::bounded_process::Command;
use std::time::Duration;

pub mod branch_ci;
mod epic_ci;
mod landing_candidate;
mod landing_receipt;
mod lifecycle;
pub(in crate::tools::core) use lifecycle::FactoryWorktreeCleanup;
mod merge_attempt;
mod merge_source;
pub mod merge_target;

use branch_ci::*;
use merge_target::*;
pub use crate::tools::core::task::lifecycle::close_ops::delivery_branch_resolution::task_delivery_branch_matches;
pub use branch_ci::delivery_tip_ci_conclusion;
pub use branch_ci::{delivery_ci_pending, retry_ci_status, standing_ci_reads};
pub use branch_ci::check_suite_passed;
pub use landing_candidate::{REVIEW_HOLD_REASONS, candidate_ci_status, stage_parked, withdraw};
pub(crate) use branch_ci::{delivery_tip_rust_tests};

// Epic close has stricter required-check and exact-tree rules than lane CI.
pub(crate) use epic_ci::epic_tip_ci_proof;

#[derive(Debug, Clone)]
struct DeliverySupervisorAuthority {
    agent_id: String,
}

fn derive_delivery_supervisor_authority(
    agent: &cas_types::Agent,
) -> Result<DeliverySupervisorAuthority, &'static str> {
    if agent.role != cas_types::AgentRole::Supervisor || !agent.is_alive() {
        return Err("only a live server-registered Supervisor may resume transactional delivery");
    }
    Ok(DeliverySupervisorAuthority {
        agent_id: agent.id.clone(),
    })
}


/// Check whether `path` looks like a live git worktree (has a `.git` entry
/// — a file for linked worktrees, pointing back at the main repo's
/// worktree admin dir).
///
/// Used to confirm a System B (`spawn_workers isolate=true`) worktree
/// actually exists at its resolved path before `worktree_merge` acts on
/// it (cas-1d11). Returns `false` for a path that doesn't exist or isn't a
/// git worktree — an unknowable worktree is not treated as a false
/// positive.
fn is_git_worktree(path: &Path) -> bool {
    path.join(".git").exists()
}

/// Active statuses that count as "this worker still has work tied to an epic"
/// for merge-target inference when the supervisor omits `task_id` (cas-0b32).
fn assignee_task_is_merge_relevant(status: cas_types::TaskStatus) -> bool {
    use cas_types::TaskStatus::*;
    matches!(status, Open | InProgress | Blocked | AwaitingMerge)
}

/// Remediation block shared by merge-target rejections (cas-0b32).
fn merge_target_remediation(assignee: &str) -> String {
    format!(
        "Remediation:\n\
         1. Prefer an explicit task: `factory action=worktree_merge id={assignee} \
         task_id=<task-id>` (or `id=factory/{assignee}`).\n\
         2. Standalone / trunk merges require explicit intent: pass `allow_trunk=true` \
         (and `task_id` when merging a non-epic task). `force=true` only bypasses dirty \
         worktree protection — it does NOT authorize trunk.\n\
         Session `focus_epic` is a display filter and never authorizes a merge target. \
         Cassy never relies on a silent default to main/master/staging."
    )
}

/// Defense-in-depth for both registered (System A) and factory (System B)
/// worktrees: once an epic is closed, its branch must not advance silently and
/// invalidate the close receipt. Task-based System B resolution rejects this
/// earlier; this final target check covers stored worktree records too.
fn reject_closed_epic_merge_target(
    task_store: &dyn cas_store::TaskStore,
    cas_root: &Path,
    repo: &Path,
    target_branch: &str,
) -> Result<(), McpError> {
    use crate::tools::core::task::repo_context;
    let closed_epics = task_store
        .list(None)
        .map_err(|error| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!(
                "Failed to validate merge target {target_branch} against closed epics: {error}"
            )),
            data: None,
        })?
        .into_iter()
        .filter(|task| {
            task.task_type == cas_types::TaskType::Epic
                && task.is_terminal()
                && (repo_context::effective_epic_branch(task) == Some(target_branch)
                    || task.deliverables.work_target.as_ref().is_some_and(|target| {
                        target.target_branch == target_branch
                            && repo_context::repo_answers_to(repo, &target.repo_selector)
                            && repo_context::effective_epic_branch_in_repo(cas_root, repo, task) == Some(target_branch)
                    }))
        })
        .map(|task| task.id)
        .collect::<Vec<_>>();

    if closed_epics.is_empty() {
        return Ok(());
    }

    Err(McpError {
        code: ErrorCode::INVALID_PARAMS,
        message: Cow::from(format!(
            "merge target {target_branch} belongs to closed epic(s) {} — refusing to \
             advance the branch after its close receipt",
            closed_epics.join(", ")
        )),
        data: None,
    })
}

/// cas-369f: decide whether `worktree_merge` should remove the worktree after
/// merging. Pure — unit-tested.
///
/// Rules:
/// - Explicit `cleanup` request always wins (end-of-lane consume vs preserve).
/// - `force` is **not** consulted here (dirty-tree only; cas-0b32 / cas-369f).
/// - System B (`spawn_workers isolate=true` factory workers): default **preserve**
///   so mid-epic merges do not ENOENT the live worker cwd.
/// - System A: fall back to config `cleanup_on_close`.
pub(crate) fn resolve_worktree_merge_cleanup(
    requested_cleanup: Option<bool>,
    is_system_b: bool,
    config_cleanup_on_close: bool,
) -> bool {
    if let Some(c) = requested_cleanup {
        return c;
    }
    if is_system_b {
        false
    } else {
        config_cleanup_on_close
    }
}

fn worktree_merge_cleanup_note(do_cleanup: bool) -> &'static str {
    if do_cleanup {
        " Worktree removed (cleanup=true)."
    } else {
        " Worktree preserved for this merge. A later shutdown_workers may remove it when clean and all tasks are terminal; pass cleanup=true to remove it now."
    }
}

/// Short SHA for receipt prose; passes anything shorter through unchanged.
fn short_sha(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

/// cas-5ee0 (GH #137): render the merge receipt's push-state line. Pure —
/// unit-tested.
///
/// A `worktree_merge` that moves only the LOCAL target ref is invisible to the
/// task-close merge-state guard, which measures ancestry against BOTH
/// `<target>` and `origin/<target>`. When the local ref moved and origin did
/// not, every close of a task delivered by that merge bounces with
/// "N commit(s) from this task not on <target>" until someone pushes by hand.
/// The receipt must therefore never claim a bare "Merged" without saying
/// whether the merge is actually visible on the remote.
pub(crate) fn describe_target_push_state(
    target_branch: &str,
    outcome: &crate::worktree::git::TargetPushOutcome,
) -> String {
    use crate::worktree::git::TargetPushOutcome;

    let remote_branch = format!("origin/{target_branch}");
    let [push, fetch, merge] = if matches!(
        outcome,
        TargetPushOutcome::ProtectedDefaultBranch { .. }
            | TargetPushOutcome::NonFastForward { .. }
            | TargetPushOutcome::NotPushed { .. }
    ) {
        match crate::worktree::GitOperations::git_remedies([
            &["push", "origin", target_branch],
            &["fetch", "origin", target_branch],
            &["merge", &remote_branch],
        ]) {
            Ok(commands) => commands,
            Err(refusal) => return refusal,
        }
    } else {
        Default::default()
    };
    let target_branch = crate::worktree::GitOperations::visible_git_label(target_branch);
    match outcome {
        // Local-only repository: there is no remote ref for anything
        // downstream to disagree with, so the local ref IS authoritative.
        // Stating it keeps the receipt unambiguous without crying wolf.
        TargetPushOutcome::NoRemote => format!(
            "\nPush state: no `origin` remote configured — local {target_branch} is authoritative."
        ),
        // A branch that was never published has no remote ref for the close
        // guard to consult — it skips its `origin/<parent>` check when the ref
        // is absent — so the local ref is authoritative and no push is owed.
        TargetPushOutcome::RemoteBranchAbsent => format!(
            "\nPush state: origin/{target_branch} does not exist — {target_branch} is a \
             local-only branch; local ref is authoritative (no remote branch created)."
        ),
        TargetPushOutcome::AlreadyCurrent { sha } => format!(
            "\nPush state: origin/{target_branch} already at {} (nothing to push).",
            short_sha(sha)
        ),
        TargetPushOutcome::Pushed { sha } => format!(
            "\nPush state: pushed {target_branch} -> origin/{target_branch} ({}).",
            short_sha(sha)
        ),
        TargetPushOutcome::ProtectedDefaultBranch {
            sha,
            remote_sha,
            reason,
        } => {
            let remote = remote_sha.as_deref().map(short_sha).unwrap_or("unresolved");
            format!(
                "\n\nPROTECTED_DEFAULT_BRANCH_REQUIRES_PR: GitHub rules rejected the direct \
                 push of {target_branch} at {} (origin/{target_branch}: {remote}). Retry the \
                 landing through a pull request; repeating `{push}` \
                 cannot satisfy the ruleset.\nGitHub evidence: {reason}",
                short_sha(sha)
            )
        }
        TargetPushOutcome::NonFastForward {
            sha,
            remote_sha,
            reason,
        } => {
            let remote = remote_sha
                .as_deref()
                .map(short_sha)
                .unwrap_or("(no origin ref)");
            format!(
                "\n\n⚠️  NOT PUSHED — THIS MERGE IS LOCAL ONLY (origin moved).\n\
                 Local {target_branch} is at {}; cached origin/{target_branch} is at {remote}. \
                 Git rejected a non-fast-forward update: origin was AHEAD of, or diverged from, \
                 this local history at the push attempt. Fetch to read its current tip.\n\
                 `{push}` CANNOT succeed until the two are \
                 reconciled.\n\
                 REQUIRED NEXT STEP: {fetch} && {merge}   (from a checkout on {target_branch}), then re-run \
                 worktree_merge or push. Never force-push {target_branch}.\n\
                 git's rejection: {reason}",
                short_sha(sha)
            )
        }
        TargetPushOutcome::NotPushed {
            sha,
            remote_sha,
            reason,
        } => {
            let local = sha.as_deref().map(short_sha).unwrap_or("unresolved");
            let remote = remote_sha
                .as_deref()
                .map(short_sha)
                .unwrap_or("(no origin ref)");
            format!(
                "\n\n⚠️  PUSH NOT CONFIRMED — PUBLICATION UNKNOWN.\n\
                 Local {target_branch} is at {local}; cached origin/{target_branch} is at {remote}. \
                 This attempt did not confirm publication or the live remote tip.\n\
                 Task close measures merge evidence against BOTH {target_branch} and \
                 origin/{target_branch}, and other checkouts only ever see origin. Until this \
                 is published, closes for work delivered by this merge can be rejected with \
                 \"commit(s) from this task not on {target_branch}\".\n\
                 Read the live remote first; if it still lacks this tip, retry: {push}\n\
                 Automatic push did not land: {reason}"
            )
        }
    }
}

/// cas-72c5: a detached candidate whose push failed left the local target where
/// it was, so advice to push or merge that branch would publish nothing. Name the
/// candidate and both refs; a retried worktree_merge re-reads origin and rebuilds it.
fn describe_unpublished_candidate(
    target: &str,
    local_target: Option<&str>,
    outcome: &crate::worktree::git::TargetPushOutcome,
) -> (String, Option<serde_json::Value>) {
    use crate::worktree::git::TargetPushOutcome;

    let (code, headline, candidate, origin_target, reason) = match outcome {
        TargetPushOutcome::NonFastForward { sha, remote_sha, reason } => (
            "merge_candidate_origin_moved", "NOT PUSHED — ORIGIN MOVED",
            Some(sha.as_str()), remote_sha.as_deref(), reason,
        ),
        TargetPushOutcome::NotPushed { sha, remote_sha, reason } => (
            "merge_candidate_unconfirmed", "PUSH NOT CONFIRMED — PUBLICATION UNKNOWN",
            sha.as_deref(), remote_sha.as_deref(), reason,
        ),
        // A protected default branch keeps its pull request route.
        _ => return (describe_target_push_state(target, outcome), None),
    };
    let short = |sha: Option<&str>| sha.map_or("unresolved", short_sha).to_string();
    let label = crate::worktree::GitOperations::visible_git_label(target);
    let text = format!(
        "\n\n⚠️  {headline}.\n\
         The merge is a detached candidate, {}. This attempt did not move local {label}, which is \
         at {}; cached origin/{label} is at {}.\n\
         REQUIRED NEXT STEP: resolve the push failure below, then retry worktree_merge. It reads \
         origin again before merging.\n\
         Push failure: {reason}",
        short(candidate), short(local_target), short(origin_target),
    );
    let receipt = serde_json::json!({
        "code": code, "next_action": "retry_worktree_merge", "target": target, "candidate": candidate,
        "local_target": local_target, "origin_target": origin_target, "push_failure": reason,
    });
    (text, Some(receipt))
}

pub(super) fn target_preparation_error(target: &str, reason: impl std::fmt::Display) -> McpError {
    CasCore::error(ErrorCode::INTERNAL_ERROR, crate::gates::tag("G-110", format!(
        "Cannot prepare merge target {target} from origin: {reason}. No merge was attempted."
    )))
}

/// One receipt line describing what reconciling the target with origin did.
///
/// A fast-forward is reported rather than silent: the operator's local target
/// moved, and a merge receipt that hides that is how a supervisor loses track
/// of which commits their branch actually carries.
/// The refusal for a target that genuinely diverged from origin.
///
/// Extracted from the merge flow (cas-26c7) so the safety claims in it are
/// testable without driving a whole merge: it must refuse before any merge, it
/// must keep the fetch/merge/retry recovery that actually works when origin
/// holds commits the caller lacks, and it must keep forbidding a force-push.
/// The ahead-only state deliberately does NOT reach this text, because the
/// recovery it prescribes is a no-op when `behind` is zero.
pub(super) fn target_diverged_error(
    ci_prefix: &str,
    target: &str,
    local: &str,
    remote: &str,
    ahead: u32,
    behind: u32,
) -> String {
    let refuse = |message| crate::gates::tag("G-110", message);
    let remote_branch = format!("origin/{target}");
    let [fetch, merge] = match crate::worktree::GitOperations::git_remedies([
        &["fetch", "origin", target],
        &["merge", &remote_branch],
    ]) {
        Ok(commands) => commands,
        Err(refusal) => return refuse(refusal),
    };
    let target = crate::worktree::GitOperations::visible_git_label(target);
    refuse(format!(
        "{ci_prefix}TARGET_DIVERGED_FROM_ORIGIN: local {target} is at {} with \
         {ahead} commit(s) origin does not have, while origin/{target} is at {} \
         with {behind} commit(s) you do not have. NO MERGE WAS ATTEMPTED.\n\n\
         A merge now would produce a push that origin rejects, leaving an \
         unpublished merge commit on your local {target}.\n\n\
         Reconcile first, from a checkout on {target}:\n\
         1. `{fetch}`\n\
         2. `{merge}`   (resolve any conflicts)\n\
         3. re-run this worktree_merge\n\n\
         Never force-push {target}: the {behind} remote commit(s) belong to \
         someone else's landed work.",
        short_sha(local),
        short_sha(remote),
    ))
}

/// Fold any stale-checkout warnings from the last merge into the receipt.
///
/// cas-0f04. A merge that declined to refresh a linked checkout of the target
/// returns success; without this the operator would read that success and
/// never learn a checkout was left behind, which is the same silent-state
/// defect the merge fix removes, one layer up. Drains one-shot, so a checkout
/// already reported is not reported again by the next merge.
fn append_stale_checkout_notes(receipt: &mut String, manager: &crate::worktree::WorktreeManager) {
    for note in manager.git().take_stale_checkout_notes() {
        receipt.push_str(&note);
    }
}

fn describe_target_reconcile(
    target_branch: &str,
    reconcile: &crate::worktree::git::TargetReconcile,
) -> String {
    use crate::worktree::git::TargetReconcile;

    match reconcile {
        TargetReconcile::NoRemote | TargetReconcile::AlreadyCurrent { .. } => String::new(),
        TargetReconcile::FastForwarded {
            from,
            to,
            commits_gained,
        } => format!(
            "\nTarget sync: fast-forwarded {target_branch} {} -> {} ({commits_gained} commit(s) \
             from origin) before merging.",
            short_sha(from),
            short_sha(to)
        ),
        TargetReconcile::PreparationFailed { reason } => format!(
            "\n⚠️  Target sync: could not prepare local {target_branch} from origin: {reason}."
        ),
        TargetReconcile::FetchFailed { local, reason } => {
            let local = local.as_deref().map(short_sha).unwrap_or("unresolved");
            format!(
                "\n⚠️  Target sync: could not fetch origin/{target_branch}: {reason}. Merged \
                 against local {target_branch} at {local} without verifying it against origin; \
                 the push may be rejected as non-fast-forward."
            )
        }
        // A containment-only receipt preserves an unpublished local target.
        TargetReconcile::AheadOfRemote {
            local,
            remote,
            ahead,
        } => format!(
            "\nTarget sync: local {target_branch} is {ahead} commit(s) ahead of origin/\
             {target_branch} ({} vs {}) and origin holds nothing it lacks, so this is not a \
             divergence. These existing target commits remain local and require a separate \
             explicit publication decision.",
            short_sha(local),
            short_sha(remote)
        ),
        // Refused before the merge, so it never reaches a receipt.
        TargetReconcile::Diverged { .. } => String::new(),
    }
}

/// A delivery merge never grants publication authority over existing target
/// work. Preserve both refs and name the exact unpublished commit range.
fn target_ahead_error(repo: &std::path::Path, target: &str, local: &str, remote: &str) -> String {
    let range = format!("{remote}..{local}");
    let commits = crate::git_evidence::git_text(repo, &["log", "--format=%H %s", &range, "--"])
        .unwrap_or_else(|| format!("{range} (commit listing unavailable)"));
    format!(
        "TARGET_AHEAD_OF_ORIGIN: local {target} at {local} contains unrelated unpublished commits beyond origin/{target} at {remote}. No target push was attempted.\n\nLocal-only commits:\n{commits}\n\nReview and publish this existing target work separately with explicit authorization, or preserve it on another branch before restoring the target to origin. Then retry worktree_merge. Both target refs and the delivery source are retained."
    )
}

/// The delivery's own commits (and its one integration merge) are authorized;
/// other unpublished target history needs a separate publication decision.
fn unrelated_target_history(
    repo: &std::path::Path,
    git: &crate::worktree::GitOperations,
    target: &str,
    local: &str,
    source: &str,
) -> Option<String> {
    let remote = git.resolve_commit(&format!("origin/{target}"))?;
    if local == remote || !git.is_ancestor(&remote, local) { return None; }
    let delivery_only = (|| {
        let source = git.resolve_commit(source)?;
        let other = crate::git_evidence::git_text(repo,
            &["rev-list", "--max-count=2", local, "--not", &remote, &source, "--"])?;
        if other.is_empty() { return Some(true); }
        if other != local { return Some(false); }
        let parents = crate::git_evidence::git_text(repo, &["show", "-s", "--format=%P", local, "--"])?;
        Some(parents == format!("{remote} {source}"))
    })().unwrap_or(false);
    (!delivery_only).then(|| target_ahead_error(repo, target, local, &remote))
}

/// Render the typed, resumable PR handoff for a GH013-protected default branch.
///
/// This is deliberately a refusal rather than implicit PR creation/merge: the
/// interactive supervisor must see the PR URL and required-check status before
/// choosing to merge it. No `--auto` or admin bypass is prescribed.
fn protected_default_branch_pr_error(
    source_branch: &str,
    target_branch: &str,
    outcome: &crate::worktree::git::TargetPushOutcome,
    task_id: Option<&str>,
) -> Option<String> {
    use crate::worktree::git::TargetPushOutcome;

    let TargetPushOutcome::ProtectedDefaultBranch {
        sha,
        remote_sha,
        reason,
    } = outcome
    else {
        return None;
    };
    let remote = remote_sha.as_deref().map(short_sha).unwrap_or("unresolved");

    let remote_branch = format!("origin/{target_branch}");
    let mut body_args = vec!["worktree", "pr-body"];
    if let Some(id) = task_id {
        body_args.extend(["--task", id]);
    }
    body_args.extend([
        "--base",
        &remote_branch,
        "--head",
        source_branch,
        "--output",
        "pr-body.md",
    ]);
    let title = format!("Review {source_branch}");
    let [repeat_push, push, body, create, fetch] =
        match crate::worktree::GitOperations::shell_remedies([
            ("git", &["push", "origin", target_branch][..]),
            ("git", &["push", "-u", "origin", source_branch]),
            ("cas", body_args.as_slice()),
            (
                "gh",
                &[
                    "pr",
                    "create",
                    "--base",
                    target_branch,
                    "--head",
                    source_branch,
                    "--title",
                    &title,
                    "--body-file",
                    "pr-body.md",
                ],
            ),
            ("git", &["fetch", "origin", target_branch]),
        ]) {
            Ok(commands) => commands,
            Err(refusal) => return Some(refusal),
        };
    let target_branch = crate::worktree::GitOperations::visible_git_label(target_branch);
    Some(format!(
        "PROTECTED_DEFAULT_BRANCH_REQUIRES_PR\n\n\
         The local merge completed, but GitHub rules rejected the direct push to the \
         protected default branch `{target_branch}`. Local {target_branch}: {}; \
         origin/{target_branch}: {remote}. Repeating `{repeat_push}` \
         cannot satisfy this ruleset. Use the source branch for the PR route.\n\n\
         Run these commands from the repository root:\n\
         1. `{push}`\n\
         2. `{body}`\n\
         3. `PR_URL=$({create})`\n\
         4. `gh pr view \"$PR_URL\" --json url,number,statusCheckRollup`\n\
         5. Surface that PR URL and required-check status to the supervisor.\n\
         6. After the required checks are green: `gh pr merge \"$PR_URL\" --merge`\n\
         7. `{fetch}`, then retry this `worktree_merge` so Cassy \
         can reconcile and close the delivery.\n\n\
         GitHub evidence:\n{reason}",
        short_sha(sha)
    ))
}

/// The no-dispatch path owns only the newly attempted merge, never an
/// existing or concurrently advanced target. Preserve the exact pre-merge ref.
fn restore_unreviewed_protected_merge(
    operations: &crate::worktree::GitOperations,
    target: &str,
    base: Option<&str>,
    attempted: Option<&str>,
    source: Option<&str>,
    outcome: &crate::worktree::git::TargetPushOutcome,
) -> String {
    let (Some(base), Some(attempted), Some(source), crate::worktree::git::TargetPushOutcome::ProtectedDefaultBranch { sha, .. }) = (base, attempted, source, outcome) else {
        return "No new local merge was owned by this attempt; no history was rewound.".into();
    };
    // Publication may observe a later writer after the merge returned. It
    // owns neither that commit nor subsequent progress containing this source.
    let parent = operations.first_parent(sha);
    if sha != attempted || parent.as_deref().is_some_and(|parent| operations.is_ancestor(source, parent)) {
        return "Local rollback declined: subsequent target progress was preserved; inspect the target before retrying.".into();
    }
    // A writer before the actual merge belongs to its first parent. Restore
    // that real base rather than discarding progress after the earlier probe.
    let base = if sha == source { base } else { parent.as_deref().unwrap_or(base) };
    match super::premerge_verification::restore_unpublished_merge(operations, target, base, sha) {
        Ok(()) => format!("Unconfirmed merge restored locally to {base}. Source retained for the PR route."),
        Err(error) => format!("Local rollback declined: {error}. Concurrent history and working edits were preserved; inspect the target before retrying."),
    }
}

/// A refused landing owns only the local merge made by this attempt.
fn restore_refused_landing(
    operations: &crate::worktree::GitOperations,
    target: &str,
    base: Option<&str>,
    attempted: Option<&str>,
    refusal: String,
) -> String {
    let (Some(base), Some(attempted)) = (base, attempted) else { return refusal };
    match super::premerge_verification::restore_unpublished_merge(operations, target, base, attempted) {
        Ok(()) => format!("{refusal}. Unpublished local merge restored to {base}."),
        Err(error) => format!("{refusal}. Local rollback declined: {error}. Inspect the target before retrying."),
    }
}

fn delivery_observation_failure_message(
    worktree_id: &str,
    task_id: &str,
    error: impl std::fmt::Display,
) -> String {
    format!(
        "WorkTarget merge completed, but its delivery observation could not be finalized: {error}. \
         Retry `worktree_merge id={worktree_id} task_id={task_id}`; observation writes are \
         idempotent, and retry continues through verification-dispatch creation."
    )
}

fn delivery_observation_intent_failure_message(
    worktree_id: &str,
    task_id: &str,
    error: impl std::fmt::Display,
) -> String {
    format!(
        "WorkTarget recovery intent could not be recorded before merge: {error}. No Git merge \
         was attempted. Retry `worktree_merge id={worktree_id} task_id={task_id}`."
    )
}

fn has_pending_delivery_observation_recovery(
    cas_root: &Path,
    worktree_id: &str,
    task_id: Option<&str>,
    task: Option<&cas_types::Task>,
    source_branch: &str,
    target_branch: &str,
    git: &crate::worktree::GitOperations,
) -> Result<bool, McpError> {
    let (Some(task_id), Some(task)) = (task_id, task) else {
        return Ok(false);
    };
    if task.status != cas_types::TaskStatus::AwaitingMerge
        || task.deliverables.parked_branch.as_deref() != Some(source_branch)
        || task
            .deliverables
            .work_target
            .as_ref()
            .is_none_or(|target| target.target_branch.as_str() != target_branch)
    {
        return Ok(false);
    }
    let Some(source_tip) = git.resolve_commit(source_branch) else { return Ok(false); };
    cas_store::has_pending_observed_delivery_merge(
        cas_root,
        task_id,
        source_branch,
        target_branch,
        &source_tip,
    )
    .map_err(|error| McpError {
        code: ErrorCode::INTERNAL_ERROR,
        message: Cow::from(delivery_observation_failure_message(
            worktree_id,
            task_id,
            error,
        )),
        data: None,
    })
}

/// Translate worktree merge failures into supervisor-actionable MCP errors.
///
/// The low-level merge layer owns cleanup and path discovery; this callable
/// surface explains the resulting state and the safe recovery choices.
fn worktree_merge_mcp_error(
    error: crate::worktree::WorktreeError,
    source_branch: &str,
    target_branch: &str,
) -> McpError {
    use crate::worktree::{GitError, WorktreeError};

    let remedies = crate::worktree::GitOperations::git_remedies([
        &["merge", "--abort"],
        &[
            "worktree",
            "add",
            "--detach",
            "/tmp/cas-merge",
            target_branch,
        ],
        &["merge", source_branch],
        &["worktree", "remove", "/tmp/cas-merge"],
    ]);
    // A rendering refusal must not replace the original merge class or cause.
    let (abort_advice, detached_advice) = match &remedies {
        Ok([abort, add, merge, remove]) => (
            format!("run `{abort}` in the shared target checkout"),
            format!("`{add}`, run `{merge}` there, then move the branch ref and `{remove}`."),
        ),
        Err(_) => (
            "abort it by hand in the shared target checkout".to_string(),
            "use a temporary worktree, merge there by hand, then move the branch ref and remove the temporary worktree.".to_string(),
        ),
    };
    // Git details already contain structural line breaks (porcelain/status or
    // stderr). Keep those rows, but escape controls and hidden text within each.
    let visible_details = |details: &str| {
        details
            .split('\n')
            .map(crate::worktree::GitOperations::visible_git_label)
            .collect::<Vec<_>>()
            .join("\n")
    };
    let source_branch = crate::worktree::GitOperations::visible_git_label(source_branch);
    let target_branch = crate::worktree::GitOperations::visible_git_label(target_branch);
    let mut message = match error {
        WorktreeError::Git(GitError::MergeConflictPaths(paths)) => format!(
            "CONTENT CONFLICT: {source_branch} cannot be merged into {target_branch}. \
             Conflicting paths: {}.\n\n\
             The shared checkout was left at or restored to its pre-merge state; this \
             attempt left no MERGE_HEAD or staged conflict.\n\n\
             Manual options:\n\
             1. Resolve on {source_branch} by rebasing or merging {target_branch}, then retry.\n\
             2. Use a temporary worktree for {target_branch}, merge {source_branch} there, \
             resolve and commit the conflicts, then remove the temporary worktree.",
            paths
                .iter()
                .map(|path| crate::worktree::GitOperations::visible_git_label(path))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        WorktreeError::Git(GitError::MergeConflict) => format!(
            "CONTENT CONFLICT: {source_branch} cannot be merged into {target_branch}; \
             Git did not report the conflicting paths.\n\n\
             The shared checkout was left at or restored to its pre-merge state; this \
             attempt left no MERGE_HEAD or staged conflict.\n\n\
             Manual options:\n\
             1. Resolve on {source_branch} by rebasing or merging {target_branch}, then retry.\n\
             2. Use a temporary worktree for {target_branch}, merge {source_branch} there, \
             resolve and commit the conflicts, then remove the temporary worktree."
        ),
        WorktreeError::Git(GitError::MergeInProgress(details)) => {
            let details = visible_details(&details);
            format!(
                "PRE-EXISTING MERGE RESIDUE: the shared target checkout already has \
             MERGE_HEAD and unresolved index state: {details}.\n\n\
             worktree_merge did not attempt {source_branch}. Resolve and commit the \
             existing merge, or {abort_advice}, \
             before retrying the merge into {target_branch}."
            )
        }
        WorktreeError::Git(GitError::MergeCheckoutDirty(details)) => {
            let details = visible_details(&details);
            format!(
                "PRE-EXISTING TARGET CHECKOUT RESIDUE: the shared target checkout has \
             tracked changes on paths this merge would write: {details}.\n\n\
             worktree_merge did not attempt {source_branch}. Residue on paths the merge \
             does NOT touch is ignored — the merge runs in an ephemeral worktree and \
             never moves the shared checkout's HEAD — so only these intersecting paths \
             block it.\n\n\
             Sanctioned fallback:\n\
             1. Commit, stash, or move just the listed paths, then retry the merge into \
             {target_branch}.\n\
             2. Or merge out of band without touching the shared checkout: \
             {detached_advice}\n\n\
             `force=true` does not bypass shared-checkout residue."
            )
        }
        WorktreeError::Git(GitError::TargetTipChanged {
            ref branch,
            ref expected,
            ref actual,
        }) => {
            let branch = crate::worktree::GitOperations::visible_git_label(branch);
            format!(
                "TARGET TIP CHANGED: {branch} moved from {expected} to {actual} while \
                 {source_branch} was being merged.\n\n\
                 The merge ran in an ephemeral worktree and was discarded rather than \
                 published over the concurrent update — {target_branch} still points at the \
                 other writer's commit and no shared checkout was touched. Re-run the merge \
                 against the new tip."
            )
        }
        other => format!(
            "Failed to merge worktree: {}",
            visible_details(&other.to_string()),
        ),
    };
    if let Err(refusal) = remedies {
        message.push_str("\n\n");
        message.push_str(&refusal);
    }

    McpError {
        code: ErrorCode::INTERNAL_ERROR,
        message: Cow::Owned(message),
        data: None,
    }
}

/// True when `token` is the System-B worker name (bare or `factory/<name>`).
fn worker_name_token_matches(token: &str, worker: &str) -> bool {
    token == worker || token.strip_prefix("factory/") == Some(worker)
}

/// What an active task's recorded source resolves to (cas-06f53).
pub enum StartedMergeSource {
    /// Merge this recorded source.
    Merge(RemoteMergeSource),
    /// The recorded delivery is already an ancestor of the target: report it,
    /// never ask for a rebind or restore.
    AlreadyMerged { branch: String, tip: String, target: String, target_tip: String },
}

/// A task-recorded delivery recovered without claiming a local worker.
pub struct RemoteMergeSource {
    assignee: String,
    pub branch: String,
    pub anchor: String,
    parked_recovery: bool,
}

fn recorded_pushed_source(task: &cas_types::Task) -> Option<(&str, &str)> {
    if task.status != cas_types::TaskStatus::AwaitingMerge
        || task.delivery_mode != cas_types::DeliveryMode::PushBranch
    {
        return None;
    }
    let branch = task.deliverables.parked_branch.as_deref()?;
    let anchor = task.deliverables.factory_branch_anchor.as_deref()?;
    (branch.starts_with("factory/")
        && anchor.len() == 40
        && anchor.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then_some((branch, anchor))
}

fn missing_merge_worktree(
    id: &str,
    path: &Path,
    task: Option<&cas_types::Task>,
    refresh_task: &mut Option<String>,
) -> McpError {
    *refresh_task = task.filter(|task| {
        task.delivery_mode == cas_types::DeliveryMode::PushBranch
            && matches!(task.status, cas_types::TaskStatus::Open | cas_types::TaskStatus::InProgress | cas_types::TaskStatus::Blocked)
    }).map(|task| task.id.clone());
    McpError {
        code: ErrorCode::INVALID_PARAMS,
        message: Cow::from(crate::gates::tag("G-102", format!(
            "Worktree not found: {id} (checked System A worktree store and the System B path {})",
            path.display(),
        ))),
        data: None,
    }
}

fn parked_recovery_allowed(
    task: &cas_types::Task,
    agents: &dyn cas_store::AgentStore,
) -> Result<bool, McpError> {
    if let Some(assignee) = task.assignee.as_deref() {
        let assignee = assignee.strip_prefix("factory/").unwrap_or(assignee);
        let retired = crate::tools::core::task::resolve_agent_identity(agents, assignee)
            .is_some_and(|agent| agent.status == cas_types::AgentStatus::Shutdown);
        if !retired {
            return Ok(false);
        }
    }
    let lease = agents.get_lease(&task.id).map_err(|error| {
        CasCore::error(
            ErrorCode::INTERNAL_ERROR,
            format!("Cannot inspect the lease for task {}: {error}", task.id),
        )
    })?;
    Ok(!lease.is_some_and(|lease| lease.is_valid()))
}

/// Return the worktree owner and source ref for a System-B merge id.
fn delivery_merge_in_progress(holder: &crate::worktree::target_lock::LockHolder, path: &Path) -> McpError {
    McpError {
        code: ErrorCode::INVALID_REQUEST,
        message: Cow::from(format!(
            "MERGE IN PROGRESS: another merge of this delivery already holds the target lock {}: {}. \
             It reports its own outcome; this request attempted nothing. Read the task notes for that outcome before retrying.",
            path.display(), holder.describe(),
        )),
        data: Some(serde_json::json!({"reason": "delivery_merge_in_progress", "lock_path": path, "holder": holder})),
    }
}

fn system_b_merge_source(id: &str, task_id: Option<&str>) -> (String, String) {
    let token = id.strip_prefix("factory/").unwrap_or(id);
    let branch = format!("factory/{token}");
    // cas-dc08: the worker is the name whose own task ref is the known task.
    if let Some(worker) = task_id
        .and_then(|task_id| token.strip_suffix(task_id)?.strip_suffix('-'))
        .filter(|worker| crate::factory_isolation::own_task_branch_task_id(worker, &branch) == task_id)
    {
        return (worker.to_string(), branch);
    }
    (token.to_string(), branch)
}

/// Read-only Git discovery, bounded just like the subsequent exact-branch fetch.
fn merge_source_output(repo: &Path, args: &[&str]) -> Result<String, McpError> {
    let mut command = Command::new("git");
    command.args(args).current_dir(repo).env("GIT_TERMINAL_PROMPT", "0");
    let output = crate::worktree::GitOperations::run_command_bounded(
        command, Duration::from_secs(10),
    ).map_err(|error| McpError {
        code: ErrorCode::INTERNAL_ERROR,
        message: Cow::from(format!("Cannot inspect delivery branches: {error}")),
        data: None,
    })?;
    if !output.status.success() {
        return Err(McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!(
                "Cannot inspect delivery branches: {}", String::from_utf8_lossy(&output.stderr).trim(),
            )),
            data: None,
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn merge_source_refs(repo: &Path, args: &[&str]) -> Result<Vec<String>, McpError> {
    Ok(merge_source_output(repo, args)?.lines().filter_map(|line| {
        // ls-remote emits SHA<TAB>ref; for-each-ref emits just the ref.
        line.split_whitespace().last()?.strip_prefix("refs/heads/").map(str::to_owned)
    }).collect())
}

/// Requested origin refs must be read live, never from a stale tracking cache.
fn requested_merge_source_tip(repo: &Path, branch: &str, origin_only: bool) -> Result<Option<String>, McpError> {
    let git = crate::worktree::GitOperations::new(repo.to_path_buf());
    if !origin_only && let Some(tip) = git.resolve_commit(&format!("refs/heads/{branch}")) {
        return Ok(Some(tip));
    }
    if !git.has_origin_remote() {
        return Ok(None);
    }
    let refname = format!("refs/heads/{branch}");
    Ok(merge_source_output(repo, &["ls-remote", "--heads", "origin", &refname])?
        .lines().find_map(|line| {
            let (tip, name) = line.split_once('\t')?;
            (name == refname).then(|| tip.to_string())
        }))
}


/// Whether a merge source is already integrated into its target.
#[derive(Debug)]
enum Containment {
    /// Nothing to merge: the receipt names the source and target tips, and
    /// whether origin (rather than the local target) proved it (cas-8315).
    Contained { receipt: String, origin_verified: bool, target_tip: String },
    /// The source is in the local target, but origin could not be fetched,
    /// so its publication cannot be proved (cas-d8ab).
    Unverified(String),
    NotContained,
}

/// `refreshed` is the merge's one origin read (`Ok(None)`: the local target is
/// the authority). A failed refresh cannot let stale history claim publication;
/// local target advancement remains behind CI unless no merge is needed.
fn contained_merge_receipt(
    git: &crate::worktree::GitOperations,
    source: &str,
    target: &str,
    refreshed: Result<Option<String>, crate::worktree::GitError>,
) -> Containment {
    let Some(source_tip) = git.resolve_commit(source) else {
        return Containment::NotContained;
    };
    let (target_tip, authority, origin_verified) = match refreshed {
        Ok(Some(sha)) => (sha, format!("origin/{target}"), true),
        Ok(None) => match git.resolve_commit(target) {
            Some(local) => (local, target.to_string(), false),
            None => return Containment::NotContained,
        },
        Err(error) => {
            // cas-d8ab: merging an already-integrated source again cannot
            // prove anything either; it only ends in a failed push. Say what
            // is actually unknown.
            let local = git.resolve_commit(target);
            return match local {
                Some(local) if git.is_ancestor(&source_tip, &local) => Containment::Unverified(format!(
                    "⚠️ CONTAINMENT COULD NOT BE VERIFIED: {source} @ {source_tip} is already in the \
                     local {target} @ {local}, but origin/{target} could not be fetched ({error}), so \
                     Cassy cannot confirm the delivery is published. Nothing was merged or pushed. \
                     Retry this worktree_merge once origin is reachable."
                )),
                _ => Containment::NotContained,
            };
        }
    };
    contained_at(git, source, &source_tip, target, &target_tip, &authority, origin_verified)
}

fn contained_at(
    git: &crate::worktree::GitOperations,
    source: &str,
    source_tip: &str,
    target: &str,
    target_tip: &str,
    authority: &str,
    origin_verified: bool,
) -> Containment {
    if git.is_ancestor(source_tip, target_tip) {
        Containment::Contained {
            receipt: format!(
                "Already contained: nothing new to merge; the parked tip is already in {target}.\n\n\
                 Source: {source} @ {source_tip}\nTarget: {authority} @ {target_tip}"
            ),
            origin_verified,
            target_tip: target_tip.to_string(),
        }
    } else {
        Containment::NotContained
    }
}

/// cas-d8ab: the containment re-check after reconciliation reads the origin
/// tip that reconciliation just fetched, rather than fetching origin again.
/// An unreachable origin proves nothing here, so there is no receipt.
/// cas-3937: record a merge on the request's receipt, so a slow close
/// after it still answers with the merge.
fn record_published_merge(
    git: &crate::worktree::GitOperations,
    merge_commit: Option<&str>,
    target: &str,
    outcome: &crate::worktree::git::TargetPushOutcome,
) {
    // cas-3937 review: a published merge (pushed, already current, or a
    // target that is local-only by design) is the request's terminal
    // mutation. An unpublished one records nothing, so its NOT PUSHED next
    // step reaches the caller.
    use crate::worktree::git::TargetPushOutcome;
    if !outcome.is_published() {
        return;
    }
    let sha = match outcome {
        TargetPushOutcome::Pushed { sha } | TargetPushOutcome::AlreadyCurrent { sha } => Some(sha.clone()),
        _ => merge_commit.map(str::to_string).or_else(|| git.resolve_commit(target)),
    };
    if let Some(sha) = sha {
        crate::tools::service::mutation_receipt::merge_committed(
            &sha,
            target,
            outcome.push_state_label(),
        );
    }
}

/// cas-3937 test seam: stretch the work after a recorded merge, so a test
/// can prove a slow close still answers with the merge. Debug builds only.
async fn post_merge_test_delay() {
    if cfg!(debug_assertions)
        && let Some(ms) = std::env::var("CAS_TEST_POST_MERGE_DELAY_MS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
    {
        // Model the real synchronous Git/store work after publication. An
        // async sleep hid runtime starvation from the response-budget test.
        std::thread::sleep(std::time::Duration::from_millis(ms.min(10_000)));
    }
}

#[cfg(test)]
mod record_published_merge_tests {
    use super::record_published_merge;
    use crate::tools::service::mutation_receipt::{Receipt, scope};
    use crate::worktree::git::TargetPushOutcome;

    /// cas-3937 review: only a published merge (pushed, already current, or
    /// a target that is local-only by design) is a COMMITTED outcome. An
    /// unpublished one records nothing, so its NOT PUSHED next step reaches
    /// the caller instead of "COMMITTED … do not retry".
    #[tokio::test]
    async fn only_a_published_merge_is_recorded_as_committed_cas_3937() {
        let git = crate::worktree::GitOperations::new(std::env::temp_dir());
        let sha = || "abc123".to_string();
        let reason = || "rejected".to_string();
        for (outcome, committed) in [
            (TargetPushOutcome::Pushed { sha: sha() }, true),
            (TargetPushOutcome::AlreadyCurrent { sha: sha() }, true),
            (TargetPushOutcome::NoRemote, true),
            (TargetPushOutcome::RemoteBranchAbsent, true),
            (TargetPushOutcome::NonFastForward { sha: sha(), remote_sha: None, reason: reason() }, false),
            (TargetPushOutcome::NotPushed { sha: Some(sha()), remote_sha: None, reason: reason() }, false),
            (TargetPushOutcome::ProtectedDefaultBranch { sha: sha(), remote_sha: None, reason: reason() }, false),
        ] {
            let receipt = Receipt::new("factory", "worktree_merge", Some("wt"));
            scope(receipt.clone(), async { record_published_merge(&git, Some("abc123"), "epic/x", &outcome) }).await;
            assert_eq!(receipt.commit.get().is_some(), committed, "{outcome:?}");
        }
    }
}

fn contained_after_reconcile(
    git: &crate::worktree::GitOperations,
    source: &str,
    target: &str,
    reconcile: &crate::worktree::git::TargetReconcile,
) -> Option<String> {
    use crate::worktree::git::TargetReconcile;
    let source_tip = git.resolve_commit(source)?;
    let (target_tip, authority, origin_verified) = match reconcile {
        TargetReconcile::AlreadyCurrent { sha } => (sha.clone(), format!("origin/{target}"), true),
        TargetReconcile::FastForwarded { to, .. } => (to.clone(), format!("origin/{target}"), true),
        TargetReconcile::AheadOfRemote { remote, .. } => (remote.clone(), format!("origin/{target}"), true),
        TargetReconcile::NoRemote if !git.has_origin_remote() => {
            (git.resolve_commit(target)?, target.to_string(), false)
        }
        _ => return None,
    };
    match contained_at(git, source, &source_tip, target, &target_tip, &authority, origin_verified) {
        Containment::Contained { receipt, .. } => Some(receipt),
        _ => None,
    }
}

impl CasCore {
    /// A parked delivery that is already in its target and has an approved review has nothing
    /// left to merge, but its merge outcome is still owed. Record the target tip as the merge
    /// and let Cassy close it under its approval, as it does after a merge it made. Without an
    /// approved review nothing is recorded and no review is created.
    async fn close_contained_parked_delivery(
        &self,
        task: &cas_types::Task,
        branch: &str,
        target: &str,
        target_tip: &str,
    ) -> Option<crate::tools::core::task::lifecycle::merge_close::CassyMergeClose> {
        use crate::tools::core::task::lifecycle::close_ops;
        let approved = || -> Option<bool> {
            let dispatch = cas_store::get_latest_verification_dispatch(&self.cas_root, &task.id).ok()?;
            let legacy = crate::store::open_verification_store(&self.cas_root).ok()?.get_latest_for_task(&task.id).ok()?;
            let verdict = close_ops::close_cycle_verdict(&self.cas_root, dispatch.as_ref(), legacy.as_ref()).ok()??;
            Some(verdict.status == cas_types::VerificationStatus::Approved)
        };
        if task.status != cas_types::TaskStatus::AwaitingMerge
            || task.deliverables.parked_branch.as_deref() != Some(branch)
            || task.deliverables.work_target.as_ref().is_none_or(|work| work.target_branch.as_str() != target)
            || !approved().unwrap_or(false)
        {
            return None;
        }
        let outcome = close_ops::as_contained_reconcile_close(crate::async_runtime::heap_future(|| {
            self.close_after_published_merge(&task.id, target_tip, cas_types::MergeCiAdmission::Advisory, None)
        }))
        .await;
        Some(outcome)
    }

    pub fn parked_merge_source_for_task(
        &self,
        repo: &Path,
        source: &str,
        task: &cas_types::Task,
        pushed_tip: Option<&str>,
    ) -> Result<Option<String>, String> {
        if task.delivery_mode == cas_types::DeliveryMode::LocalMerge {
            return Ok(None);
        }
        let branch = source.strip_prefix("origin/").unwrap_or(source);
        let pushed = match pushed_tip {
            Some(tip) => Some(tip.to_string()),
            None => requested_merge_source_tip(repo, branch, true)
                .map_err(|error| format!("Cannot resolve pushed {branch}: {error}"))?,
        }.ok_or_else(|| crate::gates::tag("G-59", format!("Delivery branch {branch} has not been pushed")))?;
        let git = crate::worktree::GitOperations::new(repo.to_path_buf());
        let local = git.resolve_commit(&format!("refs/heads/{branch}"));
        if local.as_deref() == Some(pushed.as_str()) {
            return Ok(None);
        }
        if git.resolve_commit(&pushed).is_none() {
            git.fetch_branch(branch).map_err(|error| format!("Cannot fetch {branch}: {error}"))?;
        }
        let checkouts = git.list_worktrees().map_err(|error| format!("Cannot inspect checkouts of {branch}: {error}"))?;
        let checkout = checkouts.iter()
            .find(|checkout| checkout.branch.as_deref() == Some(branch) && checkout.path.exists())
            .map(|checkout| checkout.path.as_path());
        let local_only = local.as_deref().is_some_and(|tip| !git.is_ancestor(tip, &pushed));
        // Only a parked delivery whose pushed tip is the approved one merges over a worker
        // that kept working: its local-only commits and dirty files move to a side branch,
        // and the worker is told. Any other mismatch still refuses.
        let approved = task.status == cas_types::TaskStatus::AwaitingMerge
            && task.deliverables.parked_branch.as_deref().is_none_or(|parked| parked == branch)
            && task.deliverables.factory_branch_anchor.as_deref().is_none_or(|anchor| anchor == pushed);
        if !approved {
            if local_only {
                return Err(crate::gates::tag("G-59", format!("Local {branch} contains work absent from its pushed tip")));
            }
            if let Some(path) = checkout {
                return Err(crate::gates::tag("G-59", format!("Local {branch} is checked out at {}; pull the worker checkout before merging", path.display())));
            }
        }
        let dirty = match checkout {
            Some(path) => git.classify_dirty_status(path)
                .map(|dirty| dirty.is_blocked() || !dirty.warnings.is_empty())
                .map_err(|error| format!("Cannot inspect {}: {error}", path.display()))?,
            None => false,
        };
        if let Some(tip) = local.as_deref().filter(|_| local_only || dirty) {
            let side = format!("preserved/{branch}-{}", &tip[..tip.len().min(8)]);
            let preserved = (|| -> Result<(), String> {
                match checkout {
                    Some(path) => {
                        run_git(path, &["switch", "-c", &side])?;
                        if dirty {
                            let commit = |what: &str| run_git(path, &[
                                "-c", "user.name=Cassy", "-c", "user.email=cassy@localhost",
                                "commit", "-q", "--no-verify", "-m", &format!("{what} work preserved from {branch}"),
                            ]);
                            let has_staged = || run_git(path, &["diff", "--cached", "--quiet"]).is_err();
                            if has_staged() {
                                commit("Staged")?;
                            }
                            run_git(path, &["add", "-A"])?;
                            if has_staged() {
                                commit("Uncommitted")?;
                            }
                        }
                        Ok(())
                    }
                    None => run_git(repo, &["branch", &side, tip]),
                }
            })();
            preserved.map_err(|error| crate::gates::tag("G-59", format!("Cannot preserve local {branch} work before merging: {error}. No merge was attempted.")))?;
            self.tell_worker_of_preserved_work(task, branch, &side, &pushed, git.commits_behind(&pushed, tip).unwrap_or(0), dirty);
        } else if let Some(path) = checkout {
            // Behind and clean: nothing local to keep; the worker checkout follows the pushed tip.
            run_git(path, &["merge", "--ff-only", "-q", &pushed])
                .map_err(|error| format!("Cannot fast-forward {}: {error}", path.display()))?;
            return Ok(None);
        }
        let expected = local.unwrap_or_else(|| "0".repeat(40));
        let output = crate::bounded_process::Command::new("git")
            .args(["update-ref", &format!("refs/heads/{branch}"), &pushed, &expected])
            .current_dir(repo)
            .output()
            .map_err(|error| format!("Cannot advance {branch}: {error}"))?;
        if !output.status.success() {
            return Err(format!("Cannot advance {branch}: {}", String::from_utf8_lossy(&output.stderr).trim()));
        }
        Ok(None)
    }

    /// Best effort: the preserving move already succeeded, so a lost notice must not stop the merge.
    fn tell_worker_of_preserved_work(
        &self,
        task: &cas_types::Task,
        branch: &str,
        side: &str,
        pushed: &str,
        commits: u32,
        dirty: bool,
    ) {
        let Some(identity) = task.assignee.as_deref() else { return };
        let agent = self.open_agent_store().ok()
            .and_then(|agents| crate::tools::core::task::resolve_agent_identity(agents.as_ref(), identity));
        let name = agent.as_ref().map(|agent| agent.name.clone())
            .unwrap_or_else(|| identity.strip_prefix("factory/").unwrap_or(identity).to_string());
        let held = match (commits, dirty) {
            (0, _) => "uncommitted files".to_string(),
            (n, false) => format!("{n} local commit(s)"),
            (n, true) => format!("{n} local commit(s) and uncommitted files"),
        };
        let text = format!(
            "Task {} merges from its pushed, approved tip {pushed}. Your local {branch} held {held} beyond it, so Cassy moved them to {side} and switched your checkout there; nothing was lost. {branch} now matches the pushed tip. Start your next work from the merged target and cherry-pick from {side} if you still need it.",
            task.id,
        );
        if let Ok(queue) = crate::store::open_prompt_queue_store(&self.cas_root) {
            let session = agent.as_ref().and_then(|agent| agent.factory_session.as_deref());
            let _ = queue.enqueue_with_summary("cas", &name, &text, session, Some("Local work moved to a side branch"));
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod stale_checkout_receipt_tests {
    use super::append_stale_checkout_notes;
    use crate::worktree::WorktreeManager;
    use tempfile::TempDir;

    /// cas-0f04. Pins the seam the handler actually builds its receipt from:
    /// a warning recorded by the merge must land in the operator-visible text.
    /// Driving the real WorktreeManager means this fails if the drain stops
    /// being wired to the receipt, not merely if the note format changes.
    #[test]
    fn a_recorded_stale_checkout_lands_in_the_receipt_text() {
        let temp = TempDir::new().unwrap();
        crate::bounded_process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(temp.path())
            .output()
            .unwrap();
        let manager =
            WorktreeManager::new(temp.path(), crate::worktree::WorktreeConfig::default()).unwrap();
        manager.git().record_stale_checkout_for_test(
            "epic/target",
            std::path::Path::new("/tmp/stranded-checkout"),
            "1111111111111111111111111111111111111111",
            "2222222222222222222222222222222222222222",
            "not uptodate",
        );

        let mut receipt = String::from("Target sync: fast-forwarded.");
        append_stale_checkout_notes(&mut receipt, &manager);

        assert!(
            receipt.contains("Target sync: fast-forwarded."),
            "{receipt}"
        );
        assert!(receipt.contains("/tmp/stranded-checkout"), "{receipt}");
        assert!(receipt.contains("111111111111"), "{receipt}");
        assert!(receipt.contains("222222222222"), "{receipt}");
        assert!(
            receipt.contains("Nothing there was overwritten"),
            "{receipt}"
        );
        assert!(
            !receipt.to_lowercase().contains("read-tree") && !receipt.contains(" reset "),
            "the receipt must not hand over a recovery that erases work: {receipt}"
        );

        // One-shot: a second merge must not re-report a checkout already dealt
        // with.
        let mut second = String::new();
        append_stale_checkout_notes(&mut second, &manager);
        assert_eq!(second, "");
    }
}
