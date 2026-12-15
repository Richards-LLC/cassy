//! Commit receipt windows and validation, close notes and the zero-commit close gate.
use super::*;

// ---------------------------------------------------------------------------
// cas-8f8f: epic-close per-child merge-state gate + diagnostic
// ---------------------------------------------------------------------------

/// One row in the epic_status diagnostic / epic-close gate report.
///
// ---------------------------------------------------------------------------
// cas-ee2b: zero-commit close gate (case 3)
// ---------------------------------------------------------------------------

/// Outcome of the cas-ee2b zero-commit ambiguity gate (case 3).
#[derive(Debug)]
pub(crate) enum ZeroCommitCloseOutcome {
    /// Close may proceed — either the task is not a code-expecting type,
    /// has an execution_note signalling intentional no-code work, has
    /// committed docs-only changes (count > 0).
    Proceed,
    /// Close may proceed because a worker-supplied receipt was validated
    /// against the current task work cycle. Carries the audit-note body.
    ProceedWithReceipt(String),
    /// Close rejected — ambiguous zero-commit close on a code task with
    /// no execution_note. Carries the user-facing rejection message.
    AmbiguousCodeTask(String),
}

pub(super) const COMMIT_RECEIPT_CLOCK_SKEW_SECS: i64 = 5;

/// Build the Git date filter used when attributing commits to a task.
///
/// Git interprets a negative `@<epoch>` value as a different date expression
/// (currently effectively "now"), not as an epoch before Unix time. Omit the
/// filter for synthetic/legacy task fixtures whose adjusted floor is at or
/// before Unix epoch, while real positive task floors retain their clock-skew
/// allowance.
pub(super) fn task_commit_receipt_since(task_floor: chrono::DateTime<chrono::Utc>) -> Option<String> {
    let earliest_epoch = task_floor
        .timestamp()
        .saturating_sub(COMMIT_RECEIPT_CLOCK_SKEW_SECS);
    (earliest_epoch > 0).then(|| format!("@{earliest_epoch}"))
}

/// Durable lower bound used to attribute a receipt to one task work cycle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TaskCommitReceiptWindow {
    pub supervisor_override_reason: Option<String>,
    pub not_before: chrono::DateTime<chrono::Utc>,
    pub basis: &'static str,
    /// cas-9596 (GH #82): lower bound of the task's ENTIRE life, not just the
    /// current cycle. A restart moves `not_before` forward without producing
    /// any commits; work from an earlier cycle of the same task still sits
    /// above this floor and must remain valid evidence.
    pub task_floor: chrono::DateTime<chrono::Utc>,
    /// Evidence used to recognize an earlier cycle's commit as this task's own.
    pub identity: TaskCommitIdentity,
}

/// Prefer the most recent claim/transfer (the current work cycle), falling
/// back to task creation when lease history is unavailable.
pub(crate) fn resolve_task_commit_receipt_window(
    task_created_at: chrono::DateTime<chrono::Utc>,
    lease_history: &[cas_store::LeaseHistoryEntry],
    identity: TaskCommitIdentity,
) -> TaskCommitReceiptWindow {
    let cycle_start = lease_history
        .iter()
        .filter(|entry| matches!(entry.event_type.as_str(), "claimed" | "transferred"))
        .map(|entry| entry.timestamp)
        .max();
    match cycle_start {
        Some(timestamp) if timestamp > task_created_at => TaskCommitReceiptWindow {
            supervisor_override_reason: None,
            not_before: timestamp,
            basis: "latest task lease claim/transfer",
            task_floor: task_created_at,
            identity,
        },
        _ => TaskCommitReceiptWindow {
            supervisor_override_reason: None,
            not_before: task_created_at,
            basis: "task creation time (lease-history fallback)",
            task_floor: task_created_at,
            identity,
        },
    }
}

/// cas-127f: true when `commit_ish` is an ancestor of the authoritative
/// parent view. This is deliberately a topology predicate: callers that
/// authorize delivery must additionally use [`delivery_is_proven_on_parent`].
///
/// Used to distinguish "never committed" from "committed, MERGE REQUIRED
/// parked an anchor, supervisor already integrated those commits" — after
/// a successful merge, `count_worker_branch_commits` is 0 even though real
/// work landed on the parent. Fail closed on any git error.
pub(crate) fn commit_is_merged_into_parent(
    repo_path: &std::path::Path,
    commit_ish: &str,
    parent_branch: &str,
) -> bool {
    if commit_ish.is_empty() || !is_safe_git_refname(parent_branch) {
        return false;
    }
    // Reject option-injection on the commit-ish too (full SHAs are fine;
    // leading `-` is not a valid commit ref for our purposes).
    if commit_ish.starts_with('-') {
        return false;
    }
    if git_commit_is_ancestor(repo_path, commit_ish, parent_branch) {
        return true;
    }
    let origin_parent = format!("origin/{parent_branch}");
    git_ref_exists(repo_path, &origin_parent)
        && git_commit_is_ancestor(repo_path, commit_ish, &origin_parent)
}

/// Observe a plain supervisor Git merge on the declared target, including
/// its refreshed remote-tracking ref when the local branch is stale. Return
/// the exact tested target tip, not just a reachability boolean, for the
/// immutable merge-observation audit. Git failures never authorize repair.
pub(crate) fn observed_merged_delivery_tip(
    repo: &std::path::Path,
    delivery: &str,
    target: &str,
) -> Option<String> {
    if !is_safe_git_refname(delivery) || !is_safe_git_refname(target) {
        return None;
    }
    let _ = fetch_parent_branch_best_effort(repo, target);
    for candidate in [format!("origin/{target}"), target.to_string()] {
        let Some(tip) = resolve_branch_sha(repo, &candidate) else {
            continue;
        };
        if git_commit_is_ancestor(repo, delivery, &tip) {
            return Some(tip);
        }
    }
    None
}

/// Delivery authorization companion to [`commit_is_merged_into_parent`].
/// Reachability alone is insufficient for a close/receipt decision; the
/// delivery must be present or explicitly superseded on the target.
pub(super) fn delivery_is_proven_on_parent(
    repo_path: &std::path::Path,
    commit_ish: &str,
    parent_branch: &str,
    owner: Option<&str>,
) -> bool {
    let owners = owner.into_iter().collect::<Vec<_>>();
    matches!(
        delivery_content_presence_in_parent(repo_path, commit_ish, parent_branch, &owners),
        DeliveryContentPresence::Present { .. } | DeliveryContentPresence::Superseded { .. }
    )
}

/// Validate a worker-supplied task commit receipt.
///
/// The receipt accepts the hexadecimal abbreviations Git users normally copy,
/// but normalizes them to one full immutable commit ID before validation. The
/// object must be a commit with a non-empty merge-aware file diff, the
/// committer timestamp must fall inside the current task work cycle, and the
/// commit must already be reachable from the resolved parent branch (local or
/// origin), and its first-parent tree effect must still be present or have an
/// explicit post-integration evolution on the current target. This is evidence
/// for the merge-before-close case only; it does not mutate the task's durable
/// commit-time anchor.
pub(crate) fn resolve_task_commit_receipt_sha(
    repo_path: &std::path::Path,
    receipt: &str,
) -> Result<String, String> {
    use crate::bounded_process::Command;

    let receipt = receipt.trim();
    if !(4..=64).contains(&receipt.len()) || !receipt.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!(
            "receipt format invalid: expected 4 to 64 hexadecimal characters; received {} characters",
            receipt.len()
        ));
    }

    // Caller input is restricted to ASCII hex before it reaches Git. Resolve
    // the submitted object first so type errors remain distinguishable from
    // unknown/ambiguous abbreviations.
    let resolved = Command::new("git")
        .args(["rev-parse", "--verify", "--quiet", receipt])
        .current_dir(repo_path)
        .measurement_output()
        .map_err(|error| format!("failed to resolve the commit receipt: {error}"))?;
    if !resolved.status.success() {
        return Err(format!(
            "receipt resolution failed: hexadecimal value `{receipt}` does not uniquely resolve to a commit (it is unknown or ambiguous)"
        ));
    }
    let full_object = String::from_utf8_lossy(&resolved.stdout).trim().to_string();
    if !matches!(full_object.len(), 40 | 64)
        || !full_object
            .chars()
            .all(|character| character.is_ascii_hexdigit())
    {
        return Err("git returned an invalid full commit object ID".to_string());
    }
    if !full_object
        .to_ascii_lowercase()
        .starts_with(&receipt.to_ascii_lowercase())
    {
        return Err(format!(
            "receipt resolution failed: hexadecimal value `{receipt}` resolved as a ref name rather than an object-ID prefix"
        ));
    }

    // rev-parse's peel intentionally follows annotated tags. A receipt is
    // stricter: its submitted object itself must be a commit, never a tag or
    // tree whose meaning depends on an extra dereference step.
    let object_type = Command::new("git")
        .args(["cat-file", "-t", &full_object])
        .current_dir(repo_path)
        .measurement_output()
        .map_err(|error| format!("failed to inspect the receipt object type: {error}"))?;
    if !object_type.status.success() {
        return Err(format!(
            "receipt resolution failed: hexadecimal value `{receipt}` does not uniquely resolve to a commit (it is unknown or ambiguous)"
        ));
    }
    let object_type = String::from_utf8_lossy(&object_type.stdout)
        .trim()
        .to_string();
    if object_type != "commit" {
        return Err(format!(
            "receipt object type invalid: `{receipt}` resolves to a {object_type} object, not a commit"
        ));
    }

    let commit_object = format!("{full_object}^{{commit}}");
    let commit = Command::new("git")
        .args(["rev-parse", "--verify", "--quiet", &commit_object])
        .current_dir(repo_path)
        .measurement_output()
        .map_err(|error| format!("failed to peel the receipt commit: {error}"))?;
    if !commit.status.success() {
        return Err(format!(
            "receipt resolution failed: `{receipt}` could not be peeled to a commit"
        ));
    }
    let full_commit = String::from_utf8_lossy(&commit.stdout).trim().to_string();
    if full_commit != full_object {
        return Err("git resolved the receipt to a different commit object".to_string());
    }

    Ok(full_commit)
}

/// cas-4b22: the timed-out dispatch a shipped override close may pass. It
/// needs a merged PR or merge-queue run on record, a commit_receipt that is the
/// task's own anchor or recorded merge commit and is contained in
/// origin/<target>, and a reason naming the exact timed-out dispatch.
pub(super) fn shipped_timeout_waiver(
    cas_root: &std::path::Path,
    task: &Task,
    receipt: Option<&str>,
    reason: Option<&str>,
) -> Option<String> {
    let (receipt, reason) = (receipt?.trim(), reason?);
    let shipped = &task.deliverables;
    if shipped.delivery_pr_merged_at.is_none()
        && shipped.delivery_pr_merge_commit.is_none()
        && shipped.green_merge_commit.is_none()
    {
        return None;
    }
    let dispatch = cas_store::get_latest_verification_dispatch(cas_root, &task.id).ok()??;
    let timed_out = match dispatch.state {
        cas_types::VerificationDispatchState::TimedOut => true,
        cas_types::VerificationDispatchState::Pending
        | cas_types::VerificationDispatchState::Claimed => dispatch.deadline_at <= chrono::Utc::now(),
        _ => false,
    };
    if !timed_out || !reason.contains(&dispatch.id) || !is_safe_git_refname(receipt) {
        return None;
    }
    let (repo, target) = crate::qa_batch::task_context(cas_root, task).ok()?;
    let receipt = crate::qa_batch::commit(&repo, receipt)?;
    // Only this task's own delivery or recorded merge proves it shipped.
    let own = [
        shipped.factory_branch_anchor.as_deref(),
        shipped.delivery_pr_merge_commit.as_deref(),
        shipped.green_merge_commit.as_deref(),
        shipped.merge_commit.as_deref(),
    ];
    if !own.into_iter().flatten().any(|rev| crate::qa_batch::commit(&repo, rev).as_deref() == Some(receipt.as_str())) {
        return None;
    }
    let origin = crate::qa_batch::commit(&repo, &format!("origin/{target}"))?;
    (crate::qa_batch::ancestor(&repo, &receipt, &origin) == Some(true)).then_some(dispatch.id)
}

/// A squash may replace the source commit's identity, but must preserve its
/// complete tree and already be reachable on the declared integration target.
/// Keep source anchors unchanged so review and proof scope still name the work.
pub(super) fn target_reachable_squash_of(
    repo: &std::path::Path,
    source: &str,
    receipt: &str,
    target: &str,
) -> bool {
    if !is_safe_git_refname(source)
        || !is_safe_git_refname(receipt)
        || !commit_is_merged_into_parent(repo, receipt, target)
    {
        return false;
    }
    squash_preserves_tree(repo, source, receipt)
}

pub(super) fn squash_preserves_tree(repo: &std::path::Path, source: &str, receipt: &str) -> bool {
    if git_commit_parent_count(repo, receipt) != 1 {
        return false;
    }
    let source_tree = resolve_branch_sha(repo, &format!("{source}^{{tree}}"));
    source_tree.is_some()
        && source_tree == resolve_branch_sha(repo, &format!("{receipt}^{{tree}}"))
}

// gate-audit[supervisor_override_reason]: input Delegates recorded review reasons to validated content-proof consumers; Git resolves delivery identity.
pub(crate) fn validate_task_commit_receipt(
    repo_path: &std::path::Path,
    receipt: &str,
    parent_branch: &str,
    window: &TaskCommitReceiptWindow,
) -> Result<String, String> {
    use crate::bounded_process::Command;

    let receipt = receipt.trim();
    let full_receipt = resolve_task_commit_receipt_sha(repo_path, receipt)?;

    if !commit_is_merged_into_parent(repo_path, &full_receipt, parent_branch) {
        let suggestion = find_squash_tree_match(repo_path, &full_receipt, parent_branch)
            .map(|sha| {
                format!(
                    "; however, target history contains tree-equivalent squash commit `{sha}`. Retry close with `commit_receipt={sha}`"
                )
            })
            .unwrap_or_default();
        return Err(format!(
            "the commit is not an ancestor of {parent_branch} or origin/{parent_branch}{suggestion}"
        ));
    }

    let commit_epoch_output = Command::new("git")
        .args(["show", "-s", "--format=%ct", &full_receipt, "--"])
        .current_dir(repo_path)
        .measurement_output()
        .map_err(|error| format!("failed to inspect the commit timestamp: {error}"))?;
    if !commit_epoch_output.status.success() {
        return Err("git could not inspect the commit timestamp".to_string());
    }
    let commit_epoch = String::from_utf8_lossy(&commit_epoch_output.stdout)
        .trim()
        .parse::<i64>()
        .map_err(|_| "git returned an invalid commit timestamp".to_string())?;
    // cas-9596 (GH #82 step 6): an administrative restart — supervisor clears a
    // note, worker re-`start`s, no new commits — moves the work-cycle bound past
    // a delivery that is already merged and ancestry-verified above. That
    // receipt is still this task's own work, so the cycle bound yields when the
    // commit is attributable to the task and postdates the task itself. A
    // foreign commit, or one older than the task, is still refused.
    let earliest_allowed = window.not_before.timestamp() - COMMIT_RECEIPT_CLOCK_SKEW_SECS;
    let mut prior_cycle_basis = None;
    if commit_epoch < earliest_allowed {
        if let Some(reason) = window
            .supervisor_override_reason
            .as_deref()
            .filter(|reason| !reason.trim().is_empty())
        {
            prior_cycle_basis = Some(format!(
                " Registered supervisor accepted historical receipt despite task epoch boundary. Reason: {reason}"
            ));
        } else if task_attribution::in_work_window(
            window,
            commit_epoch,
            commit_is_task_attributable(repo_path, &full_receipt, &window.identity)
                || window.identity.known_commits.iter().any(|source| {
                    target_reachable_squash_of(repo_path, source, &full_receipt, parent_branch)
                }),
        ) {
            prior_cycle_basis = Some(format!(
                " The commit predates the current work cycle beginning {} ({}), but it is \
                 attributable to an earlier work cycle of this task, postdates the task itself \
                 ({}), and is already merged — an administrative restart does not invalidate a \
                 delivery that already landed.",
                window.not_before.to_rfc3339(),
                window.basis,
                window.task_floor.to_rfc3339(),
            ));
        } else {
            return Err(format!(
                "the commit predates this task work cycle (commit epoch {commit_epoch}; \
                 earliest accepted epoch {earliest_allowed}, based on {})",
                window.basis
            ));
        }
    }

    let diff = Command::new("git")
        .args([
            "diff-tree",
            "--root",
            "--no-commit-id",
            "--name-only",
            "-r",
            "-m",
            &full_receipt,
            "--",
        ])
        .current_dir(repo_path)
        .measurement_output()
        .map_err(|error| format!("failed to inspect the commit diff: {error}"))?;
    if !diff.status.success() {
        return Err("git could not inspect the commit diff".to_string());
    }
    if diff.stdout.iter().all(|byte| byte.is_ascii_whitespace()) {
        return Err("the commit carries an empty file diff".to_string());
    }

    // Preserve the established diagnostic precedence above: malformed,
    // unmerged, historical, and empty receipts fail on their own predicates.
    // Content proof is the final delivery-authorization gate, not a
    // replacement for those topology/attribution diagnostics.
    let owners = window.identity.task_id.as_deref().into_iter().collect::<Vec<_>>();
    let drop_review = match delivery_content_presence_in_parent(
        repo_path,
        &full_receipt,
        parent_branch,
        &owners,
    ) {
        DeliveryContentPresence::Present { .. } | DeliveryContentPresence::Superseded { .. } => {
            None
        }
        DeliveryContentPresence::Dropped { paths } => {
            if let Some((_, note)) = delivery_evolution::worktree_regeneration_supersession(
                repo_path, &full_receipt, parent_branch, &paths,
            ) {
                Some(format!(" Regenerated build artifacts: {note}."))
            } else if let Some(note) = regenerated_artifact_drop_note(repo_path, &full_receipt, &paths) {
                Some(format!(" Regenerated build artifacts: {note}."))
            } else {
                let (artifact_note, paths) = without_regenerated_artifacts(repo_path, paths);
                let review = validated_delivery_drop_review(
                    repo_path,
                    &full_receipt,
                    parent_branch,
                    &paths,
                    window.supervisor_override_reason.as_deref(),
                )?;
                if review.is_none() {
                    return Err(format!(
                        "the commit is reachable from {parent_branch} or origin/{parent_branch}, but its delivery content is absent from the current target tree; dropped path(s): {}",
                        paths.join(", ")
                    ));
                }
                review.map(|review| format!(
                    " Explicit reviewed-drop authorization: {review}.{}",
                    artifact_note.map(|note| format!(" {note}.")).unwrap_or_default()
                ))
            }
        }
        DeliveryContentPresence::Unknown { reason } => {
            return Err(format!(
                "the commit's delivery content is not proven on {parent_branch} or origin/{parent_branch}: {reason}"
            ));
        }
    };
    let drop_review = drop_review.unwrap_or_default();
    Ok(format!(
        "decision: accepted commit_receipt `{receipt}` resolved to full commit `{full_receipt}` \
         as task-attributed merge evidence; \
         commit epoch {commit_epoch} accepted against the task work cycle beginning {} \
         (basis: {}; {}s clock-skew allowance), the commit is merged into \
         {parent_branch}/origin/{parent_branch}, and its merge-aware file diff is non-empty.{}",
        window.not_before.to_rfc3339(),
        window.basis,
        COMMIT_RECEIPT_CLOCK_SKEW_SECS,
        format!("{}{drop_review}", prior_cycle_basis.unwrap_or_default())
    ))
}

/// cas-da3f (GH #382): reconcile a receipt delivered to the configured
/// integration branch while the task's otherwise-authoritative epic branch is
/// merely behind it.
///
/// This is deliberately narrower than automatic epic advancement. It accepts
/// only an `epic/*` parent whose current tip is a strict ancestor of the
/// configured integration target, and only after the supplied receipt passes
/// the normal full receipt validator against that target. A missing ref,
/// equal tips, a divergent epic, or any receipt failure returns `None` so the
/// caller retains the normal, detailed rejection against the epic branch.
///
/// The success note starts with a stable machine-readable marker because an
/// accepted close must make its lagging epic visible to later `epic_status`,
/// verification, and supervisor review rather than silently normalize drift.
pub(super) fn validate_lagging_epic_receipt_on_integration_branch(
    repo_path: &std::path::Path,
    receipt: &str,
    epic_branch: &str,
    window: &TaskCommitReceiptWindow,
) -> Option<String> {
    if !epic_branch.starts_with("epic/") {
        return None;
    }

    let integration_branch = resolve_standalone_merge_target(repo_path).ok()?;
    if integration_branch == epic_branch || !is_safe_git_refname(&integration_branch) {
        return None;
    }

    // Use the freshest remote-tracking refs when present. The close worker's
    // local refs routinely lag a supervisor merge, and the note must record
    // the exact tips that supplied the clean-ancestor evidence.
    fetch_parent_branch_best_effort(repo_path, &integration_branch);
    let epic_ref = preferred_diff_target_ref(repo_path, epic_branch);
    let integration_ref = preferred_diff_target_ref(repo_path, &integration_branch);
    let epic_tip = resolve_branch_sha(repo_path, &epic_ref)?;
    let integration_tip = resolve_branch_sha(repo_path, &integration_ref)?;
    if epic_tip == integration_tip
        || !git_commit_is_ancestor(repo_path, &epic_tip, &integration_tip)
    {
        return None;
    }

    let receipt_note =
        validate_task_commit_receipt(repo_path, receipt, &integration_branch, window).ok()?;

    Some(format!(
        "decision: CAS_CLOSE_LAGGING_EPIC_RECEIPT_V1 \
         integration_branch={integration_branch} epic_branch={epic_branch} \
         epic_tip={epic_tip} integration_tip={integration_tip}; \
         receipt delivery is fully validated on the integration branch while \
         the epic branch is a clean ancestor and lags behind. {receipt_note}"
    ))
}

/// Advance an open epic's shared branch only when the declared integration
/// branch cleanly contains it.  This is intentionally an audit-producing,
/// never-blocking companion to the child close gate: integration has already
/// been proven before this runs, while branch maintenance must tolerate an
/// offline remote, missing credentials, or another child closing concurrently.
///
/// The remote is advanced first with Git's ordinary non-force fast-forward
/// rule.  A rejected push is re-read once: another closer may simply have
/// advanced the epic further.  We never auto-merge or force-push divergent
/// shared epic history.
// gate-audit[forward]: G-125 Epic-close reconciliation helper; it returns a refusal to the registered parent decision.
pub(super) fn advance_clean_epic_after_child_integration(
    repo_path: &std::path::Path,
    epic_id: &str,
    epic_branch: &str,
    integration_branch: &str,
    created_as: Option<&cas_types::EpicBranchOrigin>,
) -> Option<String> {
    use crate::bounded_process::Command;

    if epic_branch == integration_branch
        || !is_safe_git_refname(epic_branch)
        || !is_safe_git_refname(integration_branch)
    {
        return None;
    }

    if !created_as.is_some_and(|origin| origin.branch == epic_branch) {
        return Some(format!(
            "decision: CAS_EPIC_ADVANCEMENT_V1 REFUSED epic={epic_id}; no factory creation provenance for the current lane. No refs advanced or pushed; child close remains valid."
        ));
    }

    fetch_parent_branch_best_effort(repo_path, epic_branch);
    fetch_parent_branch_best_effort(repo_path, integration_branch);
    let epic_ref = preferred_diff_target_ref(repo_path, epic_branch);
    let integration_ref = preferred_diff_target_ref(repo_path, integration_branch);
    let Some(epic_tip) = resolve_branch_sha(repo_path, &epic_ref) else {
        return Some(format!(
            "decision: CAS_EPIC_ADVANCEMENT_V1 REFUSED epic={epic_id} branch={epic_branch} \
             integration_branch={integration_branch}; the epic ref `{epic_ref}` could not be resolved. \
             Child close remains valid; supervisor action: restore or reconcile the epic branch."
        ));
    };
    let Some(integration_tip) = resolve_branch_sha(repo_path, &integration_ref) else {
        return Some(format!(
            "decision: CAS_EPIC_ADVANCEMENT_V1 REFUSED epic={epic_id} branch={epic_branch} \
             integration_branch={integration_branch}; the integration ref `{integration_ref}` could not be resolved. \
             Child close remains valid; supervisor action: fetch/repair the declared integration branch."
        ));
    };

    if epic_tip == integration_tip {
        return None;
    }
    if !git_commit_is_ancestor(repo_path, &epic_tip, &integration_tip) {
        return Some(format!(
            "decision: CAS_EPIC_ADVANCEMENT_V1 REFUSED epic={epic_id} branch={epic_branch} \
             epic_tip={epic_tip} integration_branch={integration_branch} integration_tip={integration_tip}; \
             the branches diverge or the epic carries commits absent from its declared integration branch. \
             Cassy will not auto-merge or overwrite shared epic history. Child close remains valid; \
             supervisor action: inspect and explicitly reconcile `{epic_branch}` with `{integration_branch}`."
        ));
    }

    let has_origin = Command::new("git")
        .args(["remote", "get-url", "origin"])
        .current_dir(repo_path)
        .output()
        .is_ok_and(|output| output.status.success());
    if !has_origin {
        return Some(
            match fast_forward_local_epic_ref(repo_path, epic_branch, &integration_tip) {
                Ok(()) => format!(
                    "decision: CAS_EPIC_ADVANCEMENT_V1 LOCAL_ONLY epic={epic_id} branch={epic_branch} \
                 advanced from {epic_tip} to declared integration `{integration_branch}` ({integration_tip}); \
                 no origin remote is configured, so there was no shared ref to push."
                ),
                Err(error) => format!(
                    "decision: CAS_EPIC_ADVANCEMENT_V1 FAILED_LOCAL epic={epic_id} branch={epic_branch} \
                 integration_branch={integration_branch}; {error}. Child close remains valid; \
                 supervisor action: reconcile the local epic ref."
                ),
            },
        );
    }

    // Closing advances an existing shared lane, never recreates a deleted one.
    match crate::worktree::GitOperations::new(repo_path.to_path_buf())
        .observe_epic_publication(epic_branch, None)
        .remote
    {
        Ok(Some(true)) => {}
        Ok(_) => {
            return Some(format!(
                "decision: CAS_EPIC_ADVANCEMENT_V1 REFUSED epic={epic_id}; current lane is absent on origin; automatic resurrection refused. No refs advanced or pushed; child close remains valid."
            ));
        }
        Err(error) => {
            return Some(format!(
                "decision: CAS_EPIC_ADVANCEMENT_V1 FAILED_REMOTE epic={epic_id}; {error}. Child close remains valid; no refs advanced or pushed."
            ));
        }
    }

    let push = Command::new("git")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "push",
            "origin",
            &format!("{integration_tip}:refs/heads/{epic_branch}"),
        ])
        .env("GIT_TERMINAL_PROMPT", "0")
        .current_dir(repo_path)
        .output();
    match push {
        Ok(output) if output.status.success() => {
            let local_note =
                match fast_forward_local_epic_ref(repo_path, epic_branch, &integration_tip) {
                    Ok(()) => String::new(),
                    Err(error) => {
                        format!(" Remote ref advanced, but local convergence was refused: {error}.")
                    }
                };
            Some(format!(
                "decision: CAS_EPIC_ADVANCEMENT_V1 ADVANCED epic={epic_id} branch={epic_branch} \
                 from {epic_tip} to declared integration `{integration_branch}` ({integration_tip}) \
                 with a non-force remote fast-forward.{local_note}"
            ))
        }
        Ok(output) => {
            // A concurrent child close commonly makes this particular source
            // SHA stale. Fetch once and accept that outcome only if the remote
            // epic now contains the integration commit we intended to publish.
            fetch_parent_branch_best_effort(repo_path, epic_branch);
            if let Some(remote_tip) =
                remote_epic_contains_integration(repo_path, epic_branch, &integration_tip)
            {
                let local_note =
                    match fast_forward_local_epic_ref(repo_path, epic_branch, &remote_tip) {
                        Ok(()) => String::new(),
                        Err(error) => format!(" Local convergence was refused: {error}."),
                    };
                return Some(format!(
                    "decision: CAS_EPIC_ADVANCEMENT_V1 CONCURRENT epic={epic_id} branch={epic_branch} \
                     already advanced remotely to {remote_tip}, which contains integration {integration_tip}; \
                     no overwrite was attempted.{local_note}"
                ));
            }
            Some(format!(
                "decision: CAS_EPIC_ADVANCEMENT_V1 FAILED_REMOTE epic={epic_id} branch={epic_branch} \
                 integration_branch={integration_branch} integration_tip={integration_tip}; non-force push \
                 was rejected and re-read did not show an equivalent concurrent advance: {}. \
                 Child close remains valid; supervisor action: inspect remote epic history and credentials.",
                String::from_utf8_lossy(&output.stderr).trim()
            ))
        }
        Err(error) => Some(format!(
            "decision: CAS_EPIC_ADVANCEMENT_V1 FAILED_REMOTE epic={epic_id} branch={epic_branch} \
             integration_branch={integration_branch}; could not start non-force push: {error}. \
             Child close remains valid; supervisor action: retry or inspect remote access."
        )),
    }
}
/// Return the fetched remote epic tip only when it contains the integration
/// commit a losing concurrent closer intended to publish.  This narrow check
/// makes a rejected non-force push idempotent without treating an unrelated
/// remote movement as success.
pub(super) fn remote_epic_contains_integration(
    repo_path: &std::path::Path,
    epic_branch: &str,
    integration_tip: &str,
) -> Option<String> {
    let remote_epic = format!("origin/{epic_branch}");
    let remote_tip = resolve_branch_sha(repo_path, &remote_epic)?;
    git_commit_is_ancestor(repo_path, integration_tip, &remote_tip).then_some(remote_tip)
}

/// Advance the local branch with a compare-and-swap only when it can move
/// forward.  Remote success must never overwrite local-only epic work.
pub(super) fn fast_forward_local_epic_ref(
    repo_path: &std::path::Path,
    epic_branch: &str,
    target_tip: &str,
) -> Result<(), String> {
    use crate::bounded_process::Command;

    let current = resolve_branch_sha(repo_path, epic_branch)
        .ok_or_else(|| format!("local epic ref `{epic_branch}` is unavailable"))?;
    if current == target_tip {
        return Ok(());
    }
    if !git_commit_is_ancestor(repo_path, &current, target_tip) {
        return Err(format!(
            "local epic tip {current} is not an ancestor of target {target_tip}; refusing overwrite"
        ));
    }
    let update = Command::new("git")
        .args([
            "update-ref",
            &format!("refs/heads/{epic_branch}"),
            target_tip,
            &current,
        ])
        .current_dir(repo_path)
        .output()
        .map_err(|error| format!("could not update local epic ref: {error}"))?;
    if update.status.success() {
        Ok(())
    } else {
        Err(format!(
            "local compare-and-swap failed: {}",
            String::from_utf8_lossy(&update.stderr).trim()
        ))
    }
}

/// Find a commit already on the target whose complete tree equals the
/// submitted branch tip. This is the exact shape produced by a squash merge:
/// the original commit is not an ancestor, but the resulting snapshot is.
pub(crate) fn find_squash_tree_match(
    repo_path: &std::path::Path,
    source_commit: &str,
    parent_branch: &str,
) -> Option<String> {
    use crate::bounded_process::Command;

    let source_tree = Command::new("git")
        .args(["show", "-s", "--format=%T", source_commit, "--"])
        .current_dir(repo_path)
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let source_tree = String::from_utf8_lossy(&source_tree.stdout)
        .trim()
        .to_string();
    if source_tree.is_empty() {
        return None;
    }
    for target in [parent_branch.to_string(), format!("origin/{parent_branch}")] {
        if !git_ref_exists(repo_path, &target) {
            continue;
        }
        let history = Command::new("git")
            .args(["log", "--format=%H %T", &target, "--"])
            .current_dir(repo_path)
            .output()
            .ok()?;
        if !history.status.success() {
            continue;
        }
        if let Some(sha) = String::from_utf8_lossy(&history.stdout)
            .lines()
            .filter_map(|line| line.split_once(' '))
            .find_map(|(sha, tree)| (tree == source_tree).then(|| sha.to_string()))
        {
            return Some(sha);
        }
    }
    None
}

/// Owns the persisted note boundary for one close request. Every helper that
/// persists audit notes uses this tracker, including upkeep and epic adoption.
pub(super) struct CloseNoteTracker<'a> {
    pub(super) store: &'a dyn cas_store::TaskStore,
    pub(super) persisted_bytes: usize,
    pub(super) override_codes: std::collections::BTreeSet<&'static str>,
}

impl<'a> CloseNoteTracker<'a> {
    pub(super) fn new(store: &'a dyn cas_store::TaskStore, task: &Task) -> Self {
        Self { store, persisted_bytes: task.notes.len(), override_codes: Default::default() }
    }

    pub(super) fn record(&mut self, task: &mut Task, note: &str) {
        self.override_codes.extend(crate::gates::override_codes_in(note));
        if append_close_decision_note(self.store, task, note) {
            self.persisted_bytes = task.notes.len();
        }
    }

    pub(super) fn proof_warning(&mut self, root: &std::path::Path, task: &mut Task, code: &'static str, kind: &str) -> String {
        let warning = crate::gates::tag(code, format!(
            "Warning: task {} has no complete {kind}-proof receipt. Close proceeds; integration CI owns the proof.", task.id,
        ));
        self.record(task, &warning);
        crate::gates::facts::observe_refusal(root, Some(&task.id), &warning);
        warning
    }

    pub(super) fn pending<'t>(&self, task: &'t Task) -> &'t str {
        let pending = &task.notes[self.persisted_bytes..];
        pending.strip_prefix("\n\n").unwrap_or(pending)
    }
}

/// Cloud note union can reorder or deduplicate blocks without changing any
/// audit text. Match complete lines so a correction that only starts with an
/// older note cannot masquerade as retained history. Duplicate blocks have
/// the same meaning here as in the sync union; every distinct block survives.
/// cas-7c35 (GH #2322): a park replaces its earlier evidence-sync summary, so
/// a superseded summary counts as retained once a newer one is present.
pub(super) fn preserves_close_note_history(before: &str, after: &str) -> bool {
    use cas_store::task_note_markers::{compact_gate_notes, is_evidence_sync_block, is_gate_snapshot, note_blocks};
    let before = compact_gate_notes(before);
    let after = compact_gate_notes(after);
    let resynced = note_blocks(&after).into_iter().any(is_evidence_sync_block);
    note_blocks(&before).iter().all(|block| {
        is_gate_snapshot(block) || (resynced && is_evidence_sync_block(block)) || std::iter::once(0)
            .chain(after.match_indices('\n').map(|(offset, _)| offset + 1))
            .any(|start| after[start..].strip_prefix(*block)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('\n')))
    })
}

/// cas-289b: this machine's passing receipts at the parked tip. Kept out of
/// the close future, whose debug-build poll frame is already near the worker
/// stack limit.
#[inline(never)]
pub(super) fn exported_test_receipts(
    cas_root: &std::path::Path,
    repo: &std::path::Path,
    tip: Option<&str>,
    target: &str,
) -> Vec<cas_types::PortableTestReceipt> {
    tip.map(|tip| {
        crate::factory_worker_check::PassingTests::new(cas_root, repo, tip).with_target(target).portable()
    })
    .unwrap_or_default()
}

/// cas-289b: an already-parked task whose anchor advanced keeps this
/// machine's fresh receipts. Best-effort; a concurrent write wins.
#[inline(never)]
pub(super) fn keep_fresh_test_receipts(
    task_store: &dyn cas_store::TaskStore,
    task_id: &str,
    receipts: Vec<cas_types::PortableTestReceipt>,
) {
    if receipts.is_empty() {
        return;
    }
    let Ok(latest) = task_store.get(task_id) else { return };
    if latest.deliverables.test_receipts == receipts {
        return;
    }
    let mut fresh = latest.clone();
    fresh.deliverables.test_receipts = receipts;
    let _ = task_store.update_if_current(&fresh, &latest);
}

/// A long close can overlap receipt/upkeep appends or a cloud note union.
/// Refresh only retained note history or clock changes, then CAS against that row.
/// Fields other than the values `loaded` or `expected` hold, rewritten history
/// and request_changes still invalidate the snapshot. Keep the generic store and
/// replication CAS strict.
pub(super) fn update_close_snapshot_preserving_notes(
    task_store: &dyn cas_store::TaskStore,
    task: &mut Task,
    expected: &Task,
    loaded: &Task,
) -> cas_store::Result<chrono::DateTime<chrono::Utc>> {
    let pending = task.notes.strip_prefix(&expected.notes)
        .map(|suffix| suffix.strip_prefix("\n\n").unwrap_or(suffix).to_owned())
        .ok_or_else(|| cas_store::StoreError::Other(
            "close audit does not extend its expected task timeline".into(),
        ))?;
    let mut baseline = expected.clone();
    for attempt in 0..3 {
        match task_store.update_if_current(task, &baseline) {
            Ok(stamp) => {
                task.updated_at = stamp;
                if let std::borrow::Cow::Owned(notes) = cas_store::task_note_markers::compact_gate_notes(&task.notes) {
                    task.notes = notes;
                }
                return Ok(stamp);
            }
            Err(error @ cas_store::StoreError::Other(_)) if attempt < 2 => {
                let current = task_store.get(&expected.id)?;
                if !only_close_owned_changes(loaded, expected, &current)
                    || !preserves_close_note_history(&baseline.notes, &current.notes)
                {
                    return Err(error);
                }
                // Rebuild from the frozen suffix, so retries cannot duplicate
                // this close's audits or discard the intervening appends.
                task.notes = match (current.notes.is_empty(), pending.is_empty()) {
                    (_, true) => current.notes.clone(),
                    (true, false) => pending.clone(),
                    (false, false) => format!("{}\n\n{pending}", current.notes),
                };
                baseline = current;
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!("the final guarded update returns its result")
}

pub(super) fn append_close_decision_note(task_store: &dyn cas_store::TaskStore, task: &mut Task, note: &str) -> bool {
    let _phase = crate::mcp::tools::service::mutation_receipt::phase("notes");
    if task.notes.contains(note) {
        return false;
    }
    let expected = task.clone();
    let timestamp = chrono::Utc::now().format("%Y-%m-%d %H:%M");
    let formatted = format!("[{timestamp}] {note}");
    task.notes = if task.notes.is_empty() {
        formatted
    } else {
        format!("{}\n\n{formatted}", task.notes)
    };
    match update_close_snapshot_preserving_notes(task_store, task, &expected, &expected) {
        Ok(persisted_at) => {
            task.updated_at = persisted_at;
            true
        }
        Err(error) => {
            tracing::warn!(
                task_id = %task.id,
                error = %error,
                "failed to persist close decision note"
            );
            false
        }
    }
}

/// Append a non-critical close audit payload after the terminal task row has
/// committed. Dropping the request future (for example at the MCP 55s
/// deadline) must not cancel this work: the caller already has a durable close
/// outcome and can safely re-query while the note is written.
pub(super) fn append_close_decision_note_detached(
    task_store: std::sync::Arc<dyn cas_store::TaskStore>,
    task_id: String,
    note: String,
) {
    tokio::spawn(async move {
        let log_task_id = task_id.clone();
        // The close transaction can still be releasing SQLite's write lock
        // when this detached task wakes. Retry the idempotent append rather
        // than silently dropping the audit narrative on that normal race.
        for attempt in 1..=3 {
            let store = task_store.clone();
            let id = task_id.clone();
            let note = note.clone();
            let result = tokio::task::spawn_blocking(move || {
                let mut task = store.get(&id)?;
                if task.notes.contains(&note) {
                    return Ok::<(), cas_store::StoreError>(());
                }
                let timestamp = chrono::Utc::now().format("%Y-%m-%d %H:%M");
                let formatted = format!("[{timestamp}] {note}");
                task.notes = if task.notes.is_empty() {
                    formatted
                } else {
                    format!("{}\n\n{formatted}", task.notes)
                };
                task.updated_at = chrono::Utc::now();
                store.update(&task).map(|_| ())
            })
            .await;
            match result {
                Ok(Ok(())) => return,
                Ok(Err(error)) if attempt == 3 => {
                    tracing::warn!(task_id = %log_task_id, error = %error, "failed to append deferred epic close decision note after retries")
                }
                Err(error) if attempt == 3 => {
                    tracing::warn!(task_id = %log_task_id, error = %error, "deferred epic close decision note task failed after retries")
                }
                Ok(Err(error)) => {
                    tracing::debug!(task_id = %log_task_id, attempt, error = %error, "retrying deferred epic close decision note")
                }
                Err(error) => {
                    tracing::debug!(task_id = %log_task_id, attempt, error = %error, "retrying failed deferred epic close decision note task")
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(25 * attempt)).await;
        }
    });
}

pub(super) fn supervisor_merge_commit_for_receipt(
    repo_path: &std::path::Path,
    receipt: &str,
    parent_branch: &str,
) -> Option<String> {
    if !is_safe_git_refname(parent_branch) {
        return None;
    }
    let receipt = resolve_task_commit_receipt_sha(repo_path, receipt).ok()?;
    let mut targets = vec![parent_branch.to_string()];
    targets.insert(0, format!("origin/{parent_branch}"));
    let mut ancestor_candidate = None;
    for target in targets {
        if !git_ref_exists(repo_path, &target)
            || !git_commit_is_ancestor(repo_path, &receipt, &target)
        {
            continue;
        }
        let output = crate::bounded_process::Command::new("git")
            .args(["rev-list", "--parents", &target])
            .current_dir(repo_path)
            .output()
            .ok()?;
        if !output.status.success() {
            continue;
        }
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let fields = line.split_whitespace().collect::<Vec<_>>();
            if fields.len() < 3 {
                continue;
            }
            if fields[2..].contains(&receipt.as_str()) {
                return Some(fields[0].to_string());
            }
            if ancestor_candidate.is_none()
                && fields[2..]
                    .iter()
                    .any(|parent| git_commit_is_ancestor(repo_path, &receipt, parent))
            {
                ancestor_candidate = Some(fields[0].to_string());
            }
        }
    }
    ancestor_candidate
}

pub(super) fn commit_receipt_rejection(
    repo_path: &std::path::Path,
    task_id: &str,
    receipt: &str,
    parent_branch: &str,
    reason: &str,
) -> String {
    let caller = crate::mcp::tools::core::guidance::caller_prefix();
    let stop = gate_text::repeated_close_refusal_stop(task_id, caller);
    let merge_recovery = supervisor_merge_commit_for_receipt(repo_path, receipt, parent_branch)
        .map(|merge| {
            format!(
                "2. A supervisor merge commit `{merge}` carries this delivery as a merge parent. \
                 Ask the supervisor to audit that merge, then retry with \
                 `{caller}task action=close id={task_id} commit_receipt={merge}`."
            )
        })
        .unwrap_or_else(|| {
            "2. If no commit from this task's current work cycle is available, \
             ask the supervisor to audit the merge and record the close \
             decision."
                .to_string()
        });
    format!(
        "⚠️ INVALID TASK COMMIT RECEIPT\n\n\
         task close rejected: commit_receipt `{receipt}` is not valid merge \
         evidence: {reason}.\n\n\
         A close receipt must be the full SHA or an unambiguous hexadecimal \
         abbreviation of a commit produced by this \
         task, carry a non-empty file diff, already be an ancestor of \
         {parent_branch} (or origin/{parent_branch}), and still have that \
         diff's tree effect present on the current target.\n\n\
         To resolve:\n\
         1. To pick another receipt, {steps}\n\
         {merge_recovery}\n\n{stop}",
        steps = gate_text::commit_receipt_recovery_steps(task_id, parent_branch, caller),
    )
}

/// Resolve a close against the merge evidence the caller supplied, if any.
///
/// Returns `Some(outcome)` when evidence was offered — the anchor proves
/// integration (cas-127f), or the receipt is adjudicated by
/// [`validate_task_commit_receipt`] and either carries the close or is
/// rejected on its own terms. Returns `None` only when NO evidence was
/// offered, leaving the caller's heuristic to decide.
///
/// cas-cab3 (GH #128): this used to be inlined on the zero-commit path only,
/// so the no-diff path rejected merged work that came with a valid receipt —
/// the state a branch is in after the supervisor merges it and the worker
/// syncs with the epic tip. Evidence outranks the heuristic on BOTH paths;
/// one function so they cannot drift apart again.
pub(super) fn resolve_merge_evidence(
    worker_worktree_path: &std::path::Path,
    task_id: &str,
    parent_branch: &str,
    factory_branch_anchor: Option<&str>,
    commit_receipt: Option<&str>,
    commit_receipt_window: Option<&TaskCommitReceiptWindow>,
) -> Option<ZeroCommitCloseOutcome> {
    // cas-127f: merge-satisfied — parked tip is now on the parent.
    if let Some(anchor) = factory_branch_anchor {
        if delivery_is_proven_on_parent(worker_worktree_path, anchor, parent_branch, Some(task_id)) {
            return Some(ZeroCommitCloseOutcome::Proceed);
        }
        if commit_is_merged_into_parent(worker_worktree_path, anchor, parent_branch)
            && let Some(window) = commit_receipt_window
            && matches!(task_attribution::merge_tip_content_presence(
                worker_worktree_path, parent_branch, anchor, Some(window), &window.identity, None,
            ), Some(DeliveryContentPresence::Present { .. } | DeliveryContentPresence::Superseded { .. }))
        {
            return Some(ZeroCommitCloseOutcome::Proceed);
        }
    }
    let receipt = commit_receipt?;
    let Some(window) = commit_receipt_window else {
        return Some(ZeroCommitCloseOutcome::AmbiguousCodeTask(
            commit_receipt_rejection(
                worker_worktree_path,
                task_id,
                receipt,
                parent_branch,
                "task attribution window is unavailable; ask the supervisor for an audited bypass",
            ),
        ));
    };
    Some(
        match validate_task_commit_receipt(worker_worktree_path, receipt, parent_branch, window) {
            Ok(note) => ZeroCommitCloseOutcome::ProceedWithReceipt(note),
            Err(reason) => ZeroCommitCloseOutcome::AmbiguousCodeTask(commit_receipt_rejection(
                worker_worktree_path,
                task_id,
                receipt,
                parent_branch,
                &reason,
            )),
        },
    )
}

/// cas-ee2b: check whether a zero-commit close is ambiguous and should be
/// rejected.
///
/// This function is the testable core of the cas-ee2b case-3 routing. The
/// caller (`cas_task_close`) invokes it only when `!effective_has_reviewable`,
/// i.e. after the main `has_worker_committed_reviewable_changes` check
/// returned false.
///
/// Decision tree:
///
/// 1. **Docs-only commits** (`count > 0` but no reviewable files): worker
///    committed work; the reviewable-files check correctly returned false.
///    → `Proceed`. This function sees `count > 0` and returns `Proceed`.
///
/// 2. **Deliberate no-code** (`execution_note` is set, OR task type is
///    Spike/Chore/Epic):
///    → `Proceed`. No ambiguity.
///
/// 3. **Merge-satisfied** (cas-127f/cas-3d37): `factory_branch_anchor` is set
///    and that SHA is an ancestor of `parent_branch` (work was committed, the
///    PostToolUse hook captured the tip, and the supervisor merged into the
///    epic either before or after the first close), or a `commit_receipt`
///    passes [`validate_task_commit_receipt`]. → `Proceed` /
///    `ProceedWithReceipt`. Without this path, post-merge close
///    false-rejects because the worker tip is no longer *ahead of* parent
///    even though the work landed.
///
///    cas-cab3 (GH #128): this applies whether the branch has 0 commits or
///    only zero-diff sync merges. A supervisor merge followed by a sync with
///    the epic tip produces the latter, and it is what SUCCESS looks like —
///    evidence is consulted before the no-diff heuristic on both shapes.
///
/// 4. **Ambiguous zero-commit** (`count == 0`, no anchor / anchor not
///    integrated, no `execution_note`, task type is Bug/Feature/Task):
///    → `AmbiguousCodeTask(msg)`. Ask the worker to commit or set
///    `execution_note`; a supervisor must record an explicit audited decision
///    if the task is intentionally being closed without delivery evidence.
///
/// `factory_branch_anchor`: optional full tip SHA recorded after a successful
/// worker commit, with `park_task_awaiting_merge` as a legacy/fallback capture.
/// Genuine zero-commit tasks never receive an anchor.
///
/// `commit_receipt`: optional full SHA or unambiguous hexadecimal abbreviation
/// supplied on close when no automatic anchor was captured. It is accepted only after
/// [`validate_task_commit_receipt`] proves existence, current-cycle
/// attribution, non-empty merge-aware diff, and ancestry from the parent.
///
/// Returns `Proceed` on any git failure for the count path (graceful
/// degradation — not ambiguous when history is unknowable). Ancestor
/// checks fail closed (unknown integration ≠ merge-satisfied).
pub(crate) fn check_zero_commit_close(
    worker_worktree_path: &std::path::Path,
    parent_branch: &str,
    task_id: &str,
    task_type: &TaskType,
    execution_note: Option<&str>,
    _legacy_claim: bool,
    factory_branch_anchor: Option<&str>,
    commit_receipt: Option<&str>,
    commit_receipt_window: Option<&TaskCommitReceiptWindow>,
) -> ZeroCommitCloseOutcome {
    // gate[G-82 park integrity]: Zero-commit / no-diff ambiguity on a code task
    // Not a code-expecting task type → no ambiguity.
    if !matches!(
        task_type,
        TaskType::Bug | TaskType::Feature | TaskType::Task
    ) {
        return ZeroCommitCloseOutcome::Proceed;
    }
    // execution_note is set → worker explicitly signalled the no-code intent.
    if execution_note.is_some() {
        return ZeroCommitCloseOutcome::Proceed;
    }
    // Count commits: if > 0, this MAY be case 1 (docs-only) — but it can
    // also be a sync-only merge/fast-forward-forced commit (cas-9eae
    // "sync ≠ work"): `git merge --no-ff <parent>` on a branch with no
    // unique work produces a commit that advances the count while
    // contributing an empty diff. "Did HEAD move / is there a commit" is
    // not sufficient; require an actual non-empty diff vs `parent_branch`.
    let commit_count = count_worker_branch_commits(worker_worktree_path, parent_branch);
    if commit_count > 0 {
        let has_diff = !get_worker_diff_stat(worker_worktree_path, parent_branch)
            .trim()
            .is_empty();
        if has_diff {
            return ZeroCommitCloseOutcome::Proceed;
        }
        // Case 3b: commit(s) exist but the diff vs parent is empty — a
        // sync/merge-only close.
        //
        // cas-cab3 (GH #128): "sync-only" is ALSO the shape of a successful
        // post-merge close. Once the supervisor merges the factory branch and
        // the worker syncs with the epic tip, the branch legitimately holds
        // nothing but a zero-diff merge commit — the work is in the parent,
        // which is where it belongs. Consult the merge evidence (anchor /
        // receipt) FIRST, exactly as the zero-commit path below does; the
        // heuristic only decides the cases evidence cannot.
        if let Some(outcome) = resolve_merge_evidence(
            worker_worktree_path,
            task_id,
            parent_branch,
            factory_branch_anchor,
            commit_receipt,
            commit_receipt_window,
        ) {
            return outcome;
        }
        let task_type_str = format!("{task_type:?}").to_lowercase();
        let wt_display = worker_worktree_path.display();
        return ZeroCommitCloseOutcome::AmbiguousCodeTask(crate::gates::tag("G-82", format!(
            "⚠️ NO-DIFF CLOSE ON CODE TASK\n\n\
            task close rejected: this is a {task_type_str} task with no \
            execution_note, no merge evidence, and \
            {commit_count} commit(s) on the worker branch that produce an \
            EMPTY diff vs {parent_branch} (a sync/merge-only commit, e.g. \
            `git merge --no-ff` with no unique work, not task work). That \
            combination is ambiguous — either the work wasn't committed yet, \
            or this task was resolved without code.\n\n\
            📂 Worker worktree: {wt_display}\n\
            📊 Commits on branch: {commit_count} (zero-diff vs {parent_branch})\n\n\
            To resolve:\n\
            1. If you wrote code but forgot to commit: stage and commit your \
               changes, then retry close.\n\
            2. If the supervisor already merged this task's work and you then \
               synced this branch with {parent_branch}, that is exactly what \
               a finished task looks like — do NOT reset or force-push the \
               branch. Instead, {receipt_steps}\n\
            3. If this task was resolved without code (fixed by a sibling task, \
               docs-only, characterization-only), retry close with explicit \
               no-code intent and its portable proof in the same command:\n\
               `{tool_prefix}task action=close id={task_id} execution_note=no-code external_ref=<portable-reference>`\n\
            4. If this is external production work and a supervisor already \
               ran `{supervisor_prefix}verification action=external_verify`, that same live \
               registered supervisor may retry with \
               `{supervisor_prefix}task action=close id={task_id} supervisor_override=true external_verification_receipt=<dr-id> reason=\"...\"`. \
               `supervisor_override` alone does not satisfy zero-commit \
               delivery evidence.\n\n{stop}",
            tool_prefix = crate::mcp::tools::core::guidance::caller_prefix(),
            supervisor_prefix = crate::mcp::tools::core::guidance::supervisor_prefix(),
            receipt_steps = gate_text::commit_receipt_recovery_steps(
                task_id,
                parent_branch,
                crate::mcp::tools::core::guidance::caller_prefix(),
            ),
            stop = gate_text::repeated_close_refusal_stop(
                task_id,
                crate::mcp::tools::core::guidance::caller_prefix(),
            ),
        )));
    }
    if let Some(outcome) = resolve_merge_evidence(
        worker_worktree_path,
        task_id,
        parent_branch,
        factory_branch_anchor,
        commit_receipt,
        commit_receipt_window,
    ) {
        return outcome;
    }
    // Case 3: ambiguous zero-commit close.
    let task_type_str = format!("{task_type:?}").to_lowercase();
    let wt_display = worker_worktree_path.display();
    ZeroCommitCloseOutcome::AmbiguousCodeTask(crate::gates::tag("G-82", format!(
        "⚠️ ZERO-COMMIT CLOSE ON CODE TASK\n\n\
        task close rejected: this is a {task_type_str} task with no \
        execution_note and 0 commits on the \
        worker branch. That combination is ambiguous — either the work \
        wasn't committed yet, or this task was resolved without code.\n\n\
        📂 Worker worktree: {wt_display}\n\
        📊 Commits on branch: 0\n\n\
        To resolve:\n\
        1. If you wrote code but forgot to commit: stage and commit your \
           changes, then retry close.\n\
        2. If this task was resolved without code (fixed by a sibling task, \
           docs-only, characterization-only), retry close with explicit \
           no-code intent and its portable proof in the same command:\n\
           `{tool_prefix}task action=close id={task_id} execution_note=no-code external_ref=<portable-reference>`\n\
        3. If the supervisor already merged this task's work — including an \
           out-of-band merge after conflict rework cleared the old anchor — \
           {receipt_steps}\n\
        4. If this is external production work and a supervisor already ran \
           `{supervisor_prefix}verification action=external_verify`, that same live registered \
           supervisor may retry with \
           `{supervisor_prefix}task action=close id={task_id} supervisor_override=true external_verification_receipt=<dr-id> reason=\"...\"`. \
           `supervisor_override` alone does not satisfy zero-commit delivery \
           evidence.\n\n{stop}",
        tool_prefix = crate::mcp::tools::core::guidance::caller_prefix(),
        supervisor_prefix = crate::mcp::tools::core::guidance::supervisor_prefix(),
        receipt_steps = gate_text::commit_receipt_recovery_steps(
            task_id,
            parent_branch,
            crate::mcp::tools::core::guidance::caller_prefix(),
        ),
        stop = gate_text::repeated_close_refusal_stop(
            task_id,
            crate::mcp::tools::core::guidance::caller_prefix(),
        ),
    )))
}
