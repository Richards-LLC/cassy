//! Factory-branch merge gate and unmerged-commit measurement.
use super::*;

// ---------------------------------------------------------------------------
// cas-95ce: per-task close-time merge-state guard
// ---------------------------------------------------------------------------

/// Outcome of the cas-95ce factory-branch merge-state close gate.
///
/// Exposes only `Proceed` / `Reject` because supervisor overrides cannot skip
/// this data-state guard.
#[derive(Debug)]
pub enum MergeStateGateOutcome {
    /// Close may proceed — factory branch is merged into the parent
    /// epic branch (or the guard is structurally skipped: epic-type
    /// task, no assignee, branch missing locally, or git history
    /// unknowable).
    Proceed,
    /// cas-e74c: close may proceed because the *delivery* is proven
    /// integrated (validated `commit_receipt`) or because no commit on
    /// the lane is attributable to this task's work cycle — while the
    /// lane itself still carries unmerged residue belonging to other
    /// tasks. Carries the audit note the caller records on the task, so
    /// the residue is logged rather than fatal.
    ProceedWithNote(String),
    /// A new merge candidate is not yet delivered.
    Reject(String),
    /// Historical delivery evidence failed reconciliation. This is not an
    /// instruction to merge the current worker branch or mint a new park.
    HistoricalDeliveryRejection(String),
    /// The delivery branch cannot be resolved. Return the evidence error
    /// without a merge preflight or AwaitingMerge projection.
    Unresolved(String),
}

/// cas-e74c: evidence that scopes the merge-state guard to the closing
/// task's own delivery instead of the whole registered lane branch.
///
/// - `receipt`: the worker-supplied `commit_receipt` (if any). When it
///   validates against the parent branch it IS the delivery evidence.
/// - `window`: the task's current work-cycle lower bound (latest lease
///   claim/transfer, falling back to task creation). Commits on the lane
///   that predate it belong to other tasks and are not this task's to
///   merge.
///
/// Both `None` reproduces the pre-cas-e74c whole-branch behavior, which
/// is what the non-close callers (and the 4-arg
/// [`run_factory_branch_merge_gate`] shim) use.
#[derive(Debug, Default, Clone, Copy)]
pub struct TaskCommitAttribution<'a> {
    pub receipt: Option<&'a str>,
    pub window: Option<&'a TaskCommitReceiptWindow>,
}


pub fn run_factory_branch_merge_gate_with_attribution(
    task: &Task,
    req: &TaskCloseRequest,
    parent_branch: &str,
    repo_path: &std::path::Path,
    attribution: TaskCommitAttribution<'_>,
) -> MergeStateGateOutcome {
    run_factory_branch_merge_gate_for_delivery(task, req, parent_branch, repo_path, attribution, None)
}

pub(super) fn run_factory_branch_merge_gate_for_delivery(
    task: &Task,
    _req: &TaskCloseRequest,
    parent_branch: &str,
    repo_path: &std::path::Path,
    attribution: TaskCommitAttribution<'_>,
    validated_recovery_branch: Option<&str>,
) -> MergeStateGateOutcome {
    use crate::tools::service::mutation_receipt;
    let phase = mutation_receipt::phase("G-55");
    let receipt = mutation_receipt::current();
    let request_deadline = receipt.as_ref()
        .and_then(|receipt| receipt.close_gate_deadline.get().copied());
    let budget = epic_measurement::deadline().into_iter().chain(request_deadline)
        .map(|deadline| deadline.remaining()).fold(DELIVERY_GATE_BUDGET, std::time::Duration::min);
    let _scope = epic_measurement::Scope::new(budget);
    let outcome = (!epic_measurement::expired()).then(|| {
        run_factory_branch_merge_gate_inner(task, parent_branch, repo_path, attribution, validated_recovery_branch)
    });
    if let Some(outcome) = outcome
        && (!epic_measurement::expired()
            || matches!(&outcome, MergeStateGateOutcome::Unresolved(message) if message.ends_with("\n\n[G-56]")))
    {
        drop(phase);
        if receipt.as_ref().is_none_or(|receipt| receipt.close_gate_timeout.get().is_none())
            || matches!(&outcome, MergeStateGateOutcome::Unresolved(message) if message.ends_with("\n\n[G-56]"))
        {
            return outcome;
        }
    }
    let gate = receipt.as_ref().and_then(|receipt| receipt.close_gate_timeout.get().copied()).unwrap_or("G-55");
    delivery_gate_timeout(gate, format!(
        "CLOSE GATE TIMED OUT: {} for task {} on {parent_branch} exhausted the remaining delivery proof budget. No close or park was authorized. Retry close.",
        crate::gates::find(gate).expect("registered delivery gate").title, task.id,
    ))
}

// gate[G-55 park integrity]: Delivery merged into its target before close (factory-branch merge state)
// gate-audit[accepted_by]: close_task_with_dispositions_inner
// gate-audit[supervisor_override_reason]: input Delegates recorded review reasons to validated content-proof consumers; Git resolves delivery identity.
pub(super) fn run_factory_branch_merge_gate_inner(
    task: &Task,
    parent_branch: &str,
    repo_path: &std::path::Path,
    attribution: TaskCommitAttribution<'_>,
    validated_recovery_branch: Option<&str>,
) -> MergeStateGateOutcome {
    if task.task_type == TaskType::Epic {
        return MergeStateGateOutcome::Proceed;
    }
    if !has_delivery_to_measure(task) && attribution.receipt.is_none() {
        return MergeStateGateOutcome::Proceed;
    }
    let assignee = task.assignee.as_deref();
    // cas-cf64 (P3, option-injection hardening): reject leading-`-`
    // assignee/parent-branch names before they ever reach a git shell-out.
    // `count_unmerged_factory_commits`/`fetch_parent_branch_best_effort`
    // also fail closed on this independently (defense in depth for other
    // callers), but doing it here first gives a clear, actionable error
    // instead of a confusing "u32::MAX commits not merged" message.
    if assignee.is_some_and(|name| !is_safe_git_refname(name))
        || !is_safe_git_refname(parent_branch)
    {
        return MergeStateGateOutcome::Reject(crate::gates::tag("G-55", format!(
            "⚠️ INVALID BRANCH NAME\n\n\
             task close rejected: the assignee ({assignee:?}) or resolved parent \
             branch ({parent_branch:?}) is not a safe git ref name (empty, or \
             starts with '-'). This looks like corrupted task data or a malformed \
             call — fix the task's assignee/epic-branch fields and retry."
        )));
    }
    // Origin history only grows: a delivery the tracking ref holds is integrated.
    // Ask origin at most once, and only when cached refs cannot prove it.
    let mut origin_fetch_attempted = false;
    let refresh = |attempted: &mut bool| if !*attempted {
        *attempted = fetch_parent_branch_best_effort(repo_path, parent_branch);
    };
    if task.deliverables.integration_batch.is_some() {
        origin_fetch_attempted = fetch_parent_branch_best_effort(repo_path, parent_branch);
        if let Some(squash) = super::super::super::integration_batch::landed_batch_squash(
            task, repo_path, parent_branch, attribution.receipt,
        ) {
            let batch = task.deliverables.integration_batch.as_ref().expect("checked above");
            return MergeStateGateOutcome::ProceedWithNote(format!(
                "integration batch {}@{} delivered {} as target-reachable squash {}; the squash's own changed-path final blobs and modes match, independently of later target edits (supervisor {}).",
                batch.branch, batch.tip, batch.delivered_head, squash, batch.supervisor_id
            ));
        }
        let batch = task.deliverables.integration_batch.as_ref().expect("checked above");
        if !commit_is_merged_into_parent(repo_path, &batch.tip, parent_branch) {
            return MergeStateGateOutcome::HistoricalDeliveryRejection(format!(
                "⚠️ MERGE REQUIRED\n\nintegration batch {}@{} is staged but not proven on {}. A squash must carry exactly the batch's changed paths, final blobs and modes; extra or missing paths are refused. Publish the complete batch, then retry close (or a registered supervisor can clear merged_into to choose a different integration path).",
                batch.branch, batch.tip, parent_branch
            ));
        }
    }
    // GH #1133, #1147, #1151: a no-code task with no commit of its own is
    // delivered by its portable proof. Resolve no branch for it, so the
    // worker lane's other-task commits are neither counted nor parked here.
    if validated_recovery_branch.is_none()
        && no_code_task_without_own_commits(repo_path, task, parent_branch, attribution.receipt)
    {
        let lane = assignee.map(|name| format!("factory/{name}"))
            .unwrap_or_else(|| "recorded delivery".into());
        let lane_state = if git_ref_exists(repo_path, &lane)
            || git_ref_exists(repo_path, &format!("origin/{lane}"))
        {
            "holds no commit of this task's and was not measured as its work"
        } else {
            "is missing locally and on origin"
        };
        return match no_code_close_proof(&task.id, Some("no-code"), task.external_ref.as_deref(), false) {
            Ok(Some(proof)) => MergeStateGateOutcome::ProceedWithNote(format!(
                "decision: no-code delivery proven by external_ref `{proof}`. No delivery branch was resolved: the `{lane}` lane {lane_state}. No branch commit count was measured."
            )),
            Err(message) => MergeStateGateOutcome::Unresolved(message),
            Ok(None) => unreachable!("explicit no-code intent requires a proof"),
        };
    }
    // cas-e33f (GH #1004): after a handoff the assignee (often the
    // supervisor) has no factory branch; measure the branch that actually
    // holds the task's commits.
    // cas-93db: never measure another task's delivery as this one. A valid
    // receipt still proves an integrated delivery after its branch is gone.
    // GH #1202: retain the receipt's actual refusal. An unresolved delivery
    // is missing evidence, not a measured branch that can be parked for merge.
    let receipt_validation = attribution.receipt.map(|receipt| {
        attribution
            .window
            .ok_or_else(|| "task attribution window is unavailable".to_string())
            .and_then(|window| validate_task_commit_receipt(repo_path, receipt, parent_branch, window))
    });
    let factory_branch = match validated_recovery_branch.map(str::to_string)
        .map(Ok).unwrap_or_else(|| match assignee {
            Some(assignee) => resolve_close_delivery_branch(repo_path, task, assignee),
            None => task_delivery_branch(repo_path, task)
                .or_else(|| task_delivery_branch_candidates(task).into_iter().next())
                .or_else(|| task.deliverables.factory_branch_anchor.clone()
                    .filter(|anchor| is_safe_git_refname(anchor)))
                .ok_or_else(|| format!(
                    "DELIVERY BRANCH UNRESOLVED: released task {} retains code evidence but no recorded delivery branch or active anchor. Restore its delivery branch or retry with a validated integrated commit_receipt.", task.id)),
        }) {
        Ok(branch) => branch,
        Err(reason) => match (attribution.receipt, receipt_validation.as_ref()) {
            (Some(receipt), Some(Err(receipt_reason))) => {
                return MergeStateGateOutcome::Unresolved(commit_receipt_rejection(
                    repo_path, &task.id, receipt, parent_branch, receipt_reason,
                ));
            }
            (_, Some(Ok(_))) => assignee
                .map(|assignee| crate::factory_isolation::worker_task_branch(assignee, &task.id))
                .unwrap_or_else(|| attribution.receipt.expect("validated receipt").to_string()),
            _ => return MergeStateGateOutcome::Unresolved(reason),
        },
    };
    let fallback_content_identity = TaskCommitIdentity {
        superseded_commits: Vec::new(),
        approved_merge_parents: Vec::new(),
        start_base: None,
        task_id: Some(task.id.clone()),
        known_commits: Vec::new(),
    };
    let content_identity = attribution
        .window
        .map(|window| &window.identity)
        .unwrap_or(&fallback_content_identity);
    // A receipt is only eligible as an additional merge-tip content commit
    // after the ordinary receipt validator has established its repository,
    // target, timestamp, diff, and content predicates. A merge-tip receipt
    // is intentionally excluded later because it is not task content.
    let validated_content_receipt = attribution.receipt
        .filter(|_| receipt_validation.as_ref().is_some_and(Result::is_ok));
    // A missing local ref can still be measured through origin. Resolve
    // both before count helpers: Unknown must never become a fictitious 1.
    let origin_factory_branch = if factory_branch.starts_with("origin/") {
        factory_branch.clone()
    } else {
        format!("origin/{factory_branch}")
    };
    let branch_ref = if task.delivery_mode != cas_types::DeliveryMode::LocalMerge
        && git_ref_exists(repo_path, &origin_factory_branch)
    {
        Some(origin_factory_branch.as_str())
    } else if git_ref_exists(repo_path, &factory_branch) {
        Some(factory_branch.as_str())
    } else if git_ref_exists(repo_path, &origin_factory_branch) {
        Some(origin_factory_branch.as_str())
    } else {
        None
    };
    let live_tip = branch_ref.and_then(|branch| delivery_branch_tip(repo_path, task, branch));
    let trusted_anchor = task.deliverables.factory_branch_anchor.as_deref()
        .filter(|_| task.status == TaskStatus::AwaitingMerge || live_tip.is_none())
        .filter(|tip| git_ref_exists(repo_path, tip)
            && !attribution.receipt.is_some_and(|receipt|
                Some(receipt) == live_tip.as_deref()
                    && !commit_is_merged_into_parent(repo_path, receipt, parent_branch))
            && (branch_ref.is_none() || commit_is_merged_into_parent(repo_path, tip, parent_branch)
                || (task.status == TaskStatus::AwaitingMerge
                    && (commit_tip_tree_reachable_from(repo_path, tip, parent_branch)
                        || commit_patches_cherry_equivalent_on_parent(repo_path, tip, parent_branch)
                        || (task.delivery_mode != cas_types::DeliveryMode::LocalMerge && git_ref_exists(repo_path, &format!("origin/{parent_branch}"))
                            && (commit_tip_tree_reachable_from(repo_path, tip, &format!("origin/{parent_branch}"))
                                || commit_patches_cherry_equivalent_on_parent(repo_path, tip, &format!("origin/{parent_branch}"))))))))
        .or(live_tip.as_deref());
    let commit_ish = trusted_anchor
        .or(branch_ref)
        .unwrap_or(factory_branch.as_str());
    // cas-e33f (GH #1004): a task that changed hands and has no resolvable
    // branch left is measured by its recorded delivery anchor. With neither,
    // there are no deliverable commits to strand — the new assignee's
    // non-existent branch is not unmerged work.
    if trusted_anchor.is_none()
        && task_changed_hands(task)
        && branch_ref.is_none()
        && task.deliverables.factory_branch_anchor.is_none()
        && (assignee.is_some() || !task.deliverables.has_recorded_delivery())
        && task.execution_note.as_deref() != Some("no-code")
        && attribution.receipt.is_none()
    {
        return MergeStateGateOutcome::ProceedWithNote(format!(
            "decision: merge-state guard cleared — this task changed hands and no \
             branch holding its commits exists ({factory_branch} is absent and no \
             handoff or parked branch resolves), so there are no deliverable \
             commits to strand on {parent_branch}."
        ));
    }

    if !git_ref_exists(repo_path, commit_ish) {
        if let (Some(receipt), Some(window)) = (validated_content_receipt, attribution.window) {
            // An integrated receipt remains valid after branch cleanup.
            return match validate_task_commit_receipt(repo_path, receipt, parent_branch, window) {
                Ok(note) => MergeStateGateOutcome::ProceedWithNote(format!(
                    "{note} The factory branch `{factory_branch}` is missing locally and on origin; its delivery is proven by the receipt."
                )),
                Err(reason) => MergeStateGateOutcome::Unresolved(format!(
                    "FACTORY BRANCH MISSING: `{factory_branch}` cannot be measured and its commit_receipt no longer proves delivery: {reason}"
                )),
            };
        }
        if task.execution_note.as_deref() == Some("no-code")
            && task.deliverables.work_target.is_none()
            && task.deliverables.factory_branch_anchor.is_none()
            && attribution.receipt.is_none()
        {
            return match no_code_close_proof(
                &task.id,
                Some("no-code"),
                task.external_ref.as_deref(),
                false,
            ) {
                Ok(Some(proof)) => MergeStateGateOutcome::ProceedWithNote(format!(
                    "decision: factory branch `{factory_branch}` is missing locally and on origin. This no-code task has no active code target or delivery anchor; external_ref `{proof}` is its delivery proof. No branch commit count was measured."
                )),
                Err(message) => MergeStateGateOutcome::Unresolved(message),
                Ok(None) => unreachable!("explicit no-code intent requires a proof"),
            };
        }
        // Preserve branch-less local-only legacy stores, including an
        // unvalidated receipt on a per-task worktree branch (cas-8f1b).
        // The receipt is not integration proof: later proof/verification
        // gates still bind the delivery to that worktree's current head.
        if !origin_remote_configured(repo_path)
            && assignee.is_some()
            && task.deliverables.factory_branch_anchor.is_none()
            && task.execution_note.as_deref() != Some("no-code")
        {
            return MergeStateGateOutcome::Proceed;
        }
        if let (Some(receipt), Some(Err(reason))) = (attribution.receipt, receipt_validation.as_ref()) {
            return MergeStateGateOutcome::Unresolved(commit_receipt_rejection(
                repo_path, &task.id, receipt, parent_branch, reason,
            ));
        }
        return MergeStateGateOutcome::Unresolved(format!(
            "⚠️ FACTORY BRANCH MISSING\n\nTask {} cannot be measured: `{factory_branch}` is missing locally and on origin, and no usable delivery anchor or validated commit_receipt resolves. No branch commit count was obtained.\n\nAsk the supervisor to restore the recorded delivery evidence, or retry with commit_receipt=<integrated-delivery-sha>. If this task delivers only external work, a live registered supervisor can clear the stale code scope with `{supervisor}task action=update id={} proof_scope_fix=true target_repo=\"\" reason=\"reviewed external-only delivery\"` after recording execution_note=no-code, then close with external_ref=<portable-proof-reference>.",
            task.id,
            task.id,
            supervisor = crate::tools::core::guidance::supervisor_prefix(),
        ));
    }
    let local_merge = task.delivery_mode == cas_types::DeliveryMode::LocalMerge;
    let origin_parent_branch = format!("origin/{parent_branch}");
    // cas-1cc7: a new target may exist only on origin after a retarget.
    // Unknown local Git state is not the local-epic KnownZero exception.
    let mut stranded = match known_unmerged_factory_commits(repo_path, commit_ish, parent_branch) {
        KnownUnmergedCount::KnownZero => 0,
        KnownUnmergedCount::KnownPositive(count) => count,
        KnownUnmergedCount::Unknown => {
            refresh(&mut origin_fetch_attempted);
            match known_unmerged_factory_commits(repo_path, commit_ish, &origin_parent_branch) {
                KnownUnmergedCount::KnownZero if !local_merge => 0,
                KnownUnmergedCount::KnownPositive(count) if !local_merge => count,
                _ => return MergeStateGateOutcome::Unresolved(format!(
                    "MERGE STATE UNVERIFIABLE: delivery `{commit_ish}` could not be measured against target `{parent_branch}`{}. No integration evidence was obtained; restore the target ref and retry close.",
                    if local_merge { String::new() } else { format!(" or `{origin_parent_branch}`") },
                )),
            }
        }
    };
    let mut local_only_trunk_target = false;
    if stranded == 0 {
        // A local trunk ref is not shared integration evidence. Refresh and
        // consult origin before accepting the local zero; otherwise a worker
        // who committed on the primary checkout can merge into local `main`
        // and close successfully while origin/main remains untouched.
        let local_epic_merge = parent_branch.starts_with("epic/");
        let origin_required =
            !local_merge && !local_epic_merge && origin_remote_configured(repo_path);
        let origin_proves_delivery = || git_ref_exists(repo_path, &origin_parent_branch)
            && matches!(
                known_unmerged_factory_commits(repo_path, commit_ish, &origin_parent_branch),
                KnownUnmergedCount::KnownZero
            );
        if origin_required && !origin_proves_delivery() {
            refresh(&mut origin_fetch_attempted);
        }
        if origin_required && !origin_proves_delivery() {
            // Keep the existing local-only epic exception and local-only
            // repositories, but force a normal remote-backed trunk through
            // the rejection path when origin cannot prove the delivery.
            local_only_trunk_target = true;
            stranded = match known_unmerged_factory_commits(
                repo_path,
                commit_ish,
                &origin_parent_branch,
            ) {
                KnownUnmergedCount::KnownPositive(count) => count.max(1),
                KnownUnmergedCount::KnownZero | KnownUnmergedCount::Unknown => 1,
            };
        }
    }
    if stranded == 0 {
        if let Some(recorded_anchor) = trusted_anchor.filter(|tip| {
            task.deliverables.factory_branch_anchor.is_some()
                || attribution.receipt.is_some()
                || git_commit_parent_count(repo_path, tip) > 0
        }) {
            // The local parent ref may be stale immediately after the
            // supervisor merges a PR: a refusal from cached refs is re-judged
            // once after a refresh, which may prove a descendant branch tip.
            let judge = || anchored_delivery_content_gate(
                task,
                repo_path,
                delivery_content_anchor_at_close(
                    repo_path,
                    recorded_anchor,
                    factory_branch.as_str(),
                    parent_branch,
                    validated_content_receipt,
                ),
                parent_branch,
                attribution.window,
                content_identity,
                validated_content_receipt,
                attribution
                    .window
                    .and_then(|window| window.supervisor_override_reason.as_deref()),
            );
            let origin_before = (!origin_fetch_attempted)
                .then(|| resolve_branch_sha(repo_path, &origin_parent_branch));
            let mut outcome = judge();
            if matches!(outcome, Some(MergeStateGateOutcome::Reject(_)))
                && let Some(origin_before) = origin_before
            {
                refresh(&mut origin_fetch_attempted);
                if !epic_measurement::expired()
                    && resolve_branch_sha(repo_path, &origin_parent_branch) != origin_before
                {
                    outcome = judge();
                }
            }
            if let Some(outcome) = outcome { return outcome; }
        }
        return MergeStateGateOutcome::Proceed;
    }

    // cas-38e2: before rejecting, re-check reachability against
    // `origin/<parent_branch>` — the closing worker's LOCAL view of
    // `parent_branch` can be behind (a merge landed via a different
    // checkout/session and was pushed to origin, but this repo's local
    // ref for it hasn't caught up). A commit already reachable from
    // `origin/<parent_branch>` is genuinely integrated and must not
    // bounce off a stale local ref. See
    // BUG (live repro): worker committed+pushed, supervisor merged into
    // the epic branch and pushed it to origin, worker's close still
    // bounced MERGE REQUIRED because ITS local `parent_branch` ref
    // hadn't observed the merge.
    //
    // Best-effort `git fetch` first (refreshes `origin/<parent_branch>`
    // if a remote is configured and reachable); any failure — no
    // `origin` remote, offline, auth prompt suppressed via
    // `GIT_TERMINAL_PROMPT=0` — is swallowed and we fall back to
    // whatever `origin/<parent_branch>` already resolves to locally (or
    // nothing, if it never existed). This mirrors the graceful-
    // degradation posture of every other gate in this file: an
    // unreachable/unconfigured origin is not treated as evidence of
    // non-integration, just as "nothing extra to check."
    //
    // cas-f522: origin-parent *acceptance* must use the success-bearing
    // [`known_unmerged_factory_commits`] helper — only
    // [`KnownUnmergedCount::KnownZero`] authorizes close. The legacy
    // `count_unmerged_factory_commits == 0` fail-open treats missing
    // merge-base / failed rev-list as "merged" and would let unknowable
    // origin Git state masquerade as integration. Missing origin ref
    // simply skips this block (no rescue); KnownPositive and Unknown
    // fall through to Reject.
    if !local_merge {
        refresh(&mut origin_fetch_attempted);
    }
    if !local_merge
        && git_ref_exists(repo_path, &origin_parent_branch)
        && matches!(
            known_unmerged_factory_commits(repo_path, commit_ish, &origin_parent_branch),
            KnownUnmergedCount::KnownZero
        )
    {
        if let Some(recorded_anchor) = trusted_anchor {
            let anchor = delivery_content_anchor_at_close(
                repo_path,
                recorded_anchor,
                factory_branch.as_str(),
                parent_branch,
                validated_content_receipt,
            );
            if let Some(rejection) = anchored_delivery_content_gate(
                task,
                repo_path,
                anchor,
                parent_branch,
                attribution.window,
                content_identity,
                validated_content_receipt,
                attribution
                    .window
                    .and_then(|window| window.supervisor_override_reason.as_deref()),
            ) {
                return rejection;
            }
        }
        return MergeStateGateOutcome::Proceed;
    }

    // cas-fdc9 (GH #66): re-measure against BOTH target refs now that the
    // fetch has refreshed `origin/<parent_branch>`. The count above came from
    // the local ref alone, which a factory worktree never advances — that is
    // how a worker with one unmerged commit was told nine were stranded. A
    // commit reachable from either ref is merged; only what is on neither is
    // this branch's stranded work. Unknowable git state keeps the local
    // measurement (fail closed), and a partially-merged branch now reports the
    // real remainder instead of stale-base arithmetic.
    let remote_aware_stranded = if local_merge || local_only_trunk_target {
        None
    } else {
        count_unmerged_against_targets(repo_path, commit_ish, parent_branch)
    };
    if remote_aware_stranded == Some(0) {
        if let Some(recorded_anchor) = trusted_anchor {
            let anchor = delivery_content_anchor_at_close(
                repo_path,
                recorded_anchor,
                factory_branch.as_str(),
                parent_branch,
                validated_content_receipt,
            );
            if let Some(rejection) = anchored_delivery_content_gate(
                task,
                repo_path,
                anchor,
                parent_branch,
                attribution.window,
                content_identity,
                validated_content_receipt,
                attribution
                    .window
                    .and_then(|window| window.supervisor_override_reason.as_deref()),
            ) {
                return rejection;
            }
        }
        return MergeStateGateOutcome::Proceed;
    }
    let stranded = remote_aware_stranded.unwrap_or(stranded);

    // cas-2938 / cas-5485: when a trusted historical anchor still looks
    // stranded by ancestry (squash A→B, or rebase A→A'), accept close if
    // tip-tree, live KnownZero, or cherry-equivalent patches of the
    // *parked anchor* are on parent. Live KnownZero alone cannot cover
    // serial task B on the same factory branch; cherry-equivalence is
    // task-specific to A and cannot be satisfied by B's unmerged commits.
    // Unknown Git state never authorizes close.
    if task.status == TaskStatus::AwaitingMerge
        && task.deliverables.factory_branch_anchor.is_some()
        && commit_ish != factory_branch.as_str()
    {
        if commit_tip_tree_reachable_from(repo_path, commit_ish, parent_branch) {
            return MergeStateGateOutcome::Proceed;
        }
        if !local_merge
            && git_ref_exists(repo_path, &origin_parent_branch)
            && commit_tip_tree_reachable_from(repo_path, commit_ish, &origin_parent_branch)
        {
            return MergeStateGateOutcome::Proceed;
        }

        // cas-2938 P0 / cas-5485: live factory tip KnownZero after rewrite.
        if !local_merge
            && live_factory_tip_known_fully_merged(
                repo_path,
                factory_branch.as_str(),
                parent_branch,
                &origin_parent_branch,
            )
        {
            return MergeStateGateOutcome::Proceed;
        }

        // cas-5485 P2: rebased A' integrated while live HEAD carries later
        // unmerged B — prove parked anchor A via patch-id equivalence on
        // parent (not live HEAD zero-ahead). B cannot satisfy this check.
        if commit_patches_cherry_equivalent_on_parent(repo_path, commit_ish, parent_branch) {
            return MergeStateGateOutcome::Proceed;
        }
        if !local_merge
            && git_ref_exists(repo_path, &origin_parent_branch)
            && commit_patches_cherry_equivalent_on_parent(
                repo_path,
                commit_ish,
                &origin_parent_branch,
            )
        {
            return MergeStateGateOutcome::Proceed;
        }
    }

    // cas-e74c (GH #80): a valid `commit_receipt` IS the delivery evidence.
    // When it resolves to a commit of this work cycle that carries a
    // non-empty diff and is already reachable from `parent_branch` (or
    // `origin/<parent_branch>`), the task's work has landed — regardless of
    // what else the reused lane branch is still carrying. That residue
    // belongs to other tasks (or to a supervisor decision not to merge the
    // lane at all); it is logged on the closing task, not made fatal.
    // Without this, a cherry-pick delivery from a dirty lane could never
    // close: merging the lane would land unrelated commits on the target,
    // and the receipt path — documented for exactly this case — did not
    // exempt the close.
    let mut receipt_rejection_reason: Option<String> = None;
    if let Some(receipt) = attribution.receipt {
        match attribution.window {
            Some(window) => {
                match validate_task_commit_receipt(repo_path, receipt, parent_branch, window) {
                    Ok(note) => {
                        return MergeStateGateOutcome::ProceedWithNote(format!(
                            "{note} merge-state guard: cleared by delivery receipt; \
                             {factory_branch} still carries {stranded} commit(s) not on \
                             {parent_branch}, which are not attributable to this task's \
                             delivery and remain the lane's own residue."
                        ));
                    }
                    Err(reason) => {
                        // cas-da3f (GH #382): an un-targeted child of an epic
                        // can be squash-delivered to the configured integration
                        // branch while its epic ref has not yet advanced. The
                        // normal receipt validation above correctly rejects that
                        // receipt against the epic, but the delivery is not
                        // missing. Permit this narrow shape only when the epic
                        // is a clean ancestor of the integration target and the
                        // same receipt passes every existing validator there.
                        // A divergent epic stays fail-closed: advancing it needs
                        // an explicit conflict/authority decision, not a close
                        // gate side effect.
                        // gate[G-57 close-after-merge integrity]: Lagging epic integration receipt
                        if let Some(note) = validate_lagging_epic_receipt_on_integration_branch(
                            repo_path,
                            receipt,
                            parent_branch,
                            window,
                        ) {
                            return MergeStateGateOutcome::ProceedWithNote(format!(
                                "{note} merge-state guard: cleared by delivery receipt; \
                                 {factory_branch} still carries {stranded} commit(s) not on \
                                 {parent_branch}, which are not attributable to this task's \
                                 delivery and remain the lane's own residue."
                            ));
                        }
                        receipt_rejection_reason = Some(reason);
                    }
                }
            }
            None => {
                receipt_rejection_reason =
                    Some("task attribution window is unavailable".to_string());
            }
        }
    }

    // cas-e74c (GH #62 symptoms 3-4): scope the guard to commits made
    // inside this task's own work cycle. A reused lane branch routinely
    // carries commits from prior (already closed, already merged-elsewhere)
    // tasks; demanding that the closing task merge them to its own target
    // is both wrong and, for a zero-commit task, impossible to satisfy.
    // Unknowable Git state falls back to the whole-branch count (fail
    // closed), and commits this task actually made still reject below.
    let attributable = attribution.window.and_then(|window| {
        count_task_attributable_unmerged_commits(
            repo_path,
            commit_ish,
            parent_branch,
            window,
            attribution.receipt,
        )
    });
    if attributable == Some(0) {
        // GH #1028: a supervisor can attach work that was committed before
        // task creation. With no receipt there is no way to distinguish that
        // delivery from old lane residue. Require an explicit commit identity
        // before an override can dismiss the unmerged branch as unrelated.
        if attribution
            .window
            .is_some_and(|window| window.supervisor_override_reason.is_some())
            && attribution.receipt.is_none()
            && task.execution_note.as_deref() != Some("no-code")
            // cas-2664: a recorded delivery anchor already merged into the
            // target identifies this task's delivery; what remains on the
            // lane is other work, not pre-task delivery to classify.
            && !task
                .deliverables
                .factory_branch_anchor
                .as_deref()
                .is_some_and(|anchor| commit_is_merged_into_parent(repo_path, anchor, parent_branch))
        {
            return MergeStateGateOutcome::Reject(format!(
                "⚠️ MERGE REQUIRED\n\nTask {} has {stranded} unmerged commit(s) on {factory_branch}, \
                 but none can be attributed to its work window. A supervisor override \
                 cannot classify pre-task delivery as unrelated residue without a \
                 commit_receipt. Retry with commit_receipt=<delivery-tip-sha> so the \
                 delivery is checked for merge and QA evidence, or record explicit \
                 no-code intent with its external proof.",
                task.id
            ));
        }
        return MergeStateGateOutcome::ProceedWithNote(format!(
            "decision: merge-state guard cleared — no commit on {factory_branch} is \
             attributable to this task's work cycle (basis: {}). The branch still \
             carries {stranded} commit(s) not on {parent_branch}; that residue \
             belongs to other tasks and is recorded here rather than blocking this \
             close.",
            attribution
                .window
                .map(|window| window.basis)
                .unwrap_or("task work cycle"),
        ));
    }
    let stranded = attributable.unwrap_or(stranded);
    if branch_ref.is_none() {
        return MergeStateGateOutcome::Unresolved(format!(
            "⚠️ FACTORY BRANCH MISSING\n\nTask {} has a resolvable recorded delivery `{commit_ish}` with {stranded} measured commit(s) not on {parent_branch}, but `{factory_branch}` is missing locally and on origin. Ask the supervisor to restore the branch from the recorded delivery or provide a validated integrated commit_receipt. The missing branch itself was not counted or parked for merge.",
            task.id,
        ));
    }

    // cas-c631: `epic/<slug>` branches are created locally by the supervisor
    // (see cas-supervisor EPIC workflow) and the epic ships to `main` as a
    // single PR once complete, not per-worker. Telling a worker to "open a PR
    // targeting {parent_branch}" when `parent_branch` is an epic branch sends
    // them at a `gh pr create --base epic/<slug>` call that is wrong even when
    // it would succeed. Detect that case by the naming convention (cheap,
    // deterministic, matches the same `starts_with("epic/")` check used
    // elsewhere for epic branches, e.g. `mcp/tools/mod.rs` and
    // `worktree/manager/epic_ops.rs`) and hand the worker a
    // supervisor-merge-request handoff instead of PR instructions.
    //
    // cas-355d (GH #141): the *naming* convention selects the handoff STYLE,
    // but it must not stand in for a *push-state* claim. The original wording
    // asserted "{parent_branch} is a local-only epic branch (not pushed to
    // origin) ... the PR will fail" unconditionally — and this factory does
    // push epic branches, so workers were told to fix a push that had already
    // happened while the real gap (their branch not merged into the epic tip)
    // went unnamed. State only what was verified: resolve
    // `origin/<parent_branch>` (already fetched and computed above at
    // `origin_parent_branch`) and emit the local-only sentence only when that
    // ref genuinely does not exist. Text-honesty only — the gate DECISION is
    // unchanged either way.
    let parent_is_epic_branch = parent_branch.starts_with("epic/");
    let parent_published_on_origin = git_ref_exists(repo_path, &origin_parent_branch);
    let branch_tip = resolve_branch_sha(repo_path, &factory_branch)
        .unwrap_or_else(|| "unresolved at close rejection".to_string());
    // cas-aa47 (GH #202 remainder): the observed close bounce has not yet
    // reproduced under a test fixture, so a future rejection must state the
    // exact ref state this invocation saw. This is diagnostic-only: all gate
    // decisions above remain untouched.
    let local_target_tip =
        resolve_branch_sha(repo_path, parent_branch).unwrap_or_else(|| "unresolved".to_string());
    let origin_target_tip = resolve_branch_sha(repo_path, &origin_parent_branch)
        .unwrap_or_else(|| "absent".to_string());
    let unreachable_commits =
        unmerged_commit_shas_against_targets(repo_path, commit_ish, parent_branch, 12);
    let unreachable_display = if unreachable_commits.is_empty() {
        "unresolved".to_string()
    } else {
        unreachable_commits.join(",")
    };
    let diagnostic_receipt = format!(
        "Close-gate receipt: targets={parent_branch}@{local_target_tip},\
         {origin_parent_branch}@{origin_target_tip}; unreachable=[{unreachable_display}]; \
         origin_fetch_attempted={origin_fetch_attempted}."
    );

    let [push, merge, ancestry, pr, wrong_pr] =
        match crate::worktree::GitOperations::shell_remedies([
            ("git", &["push", "origin", &factory_branch][..]),
            ("git", &["merge", "--no-ff", &factory_branch]),
            (
                "git",
                &[
                    "merge-base",
                    "--is-ancestor",
                    &factory_branch,
                    &origin_parent_branch,
                ],
            ),
            (
                "gh",
                &[
                    "pr",
                    "create",
                    "--base",
                    parent_branch,
                    "--head",
                    &factory_branch,
                ],
            ),
            ("gh", &["pr", "create", "--base", parent_branch]),
        ]) {
            Ok(commands) => commands,
            Err(refusal) => return MergeStateGateOutcome::Reject(crate::gates::tag("G-55", refusal)),
        };
    let epic_push_state_step = if parent_published_on_origin {
        format!(
            "2. A cached origin ref for {parent_branch} exists ({origin_parent_branch} \
             resolves); this alone does not verify live publication. {factory_branch} is \
             not merged into the epic tip yet. Do NOT run \
             `{wrong_pr}` anyway: epic branches integrate \
             via a supervisor merge (step 4), and the epic ships to main as one PR \
             once complete.\n"
        )
    } else {
        format!(
            "2. {parent_branch} has no cached origin ref \
             ({origin_parent_branch} does not resolve); live publication is unknown for this epic \
             branch — do NOT run `{wrong_pr}`. Epic integration uses the supervisor merge below; a PR may \
             fail for want of a base ref.\n"
        )
    };

    // cas-dc1b (M03): the push step exists only for push_branch delivery.
    let durable_step = if local_merge {
        format!(
            "3. Do NOT push: delivery mode is local_merge, so {factory_branch} stays \
             local and the supervisor merges it from this checkout.\n"
        )
    } else {
        format!(
            "3. Push {factory_branch} to origin so your commit is durable: \
             `{push}`\n"
        )
    };
    // cas-90e8 (M73): the pieces shared across delivery shapes come from one
    // renderer each; this site only chooses the steps.
    let caller = crate::tools::core::guidance::caller_prefix();
    let drain = gate_text::inbox_drain_step(caller);
    let merge_request =
        gate_text::merge_request_call(caller, &task.id, &factory_branch, &branch_tip);
    let retry = format!("`{caller}task action=close id={}`", task.id);
    let exits = gate_text::merge_gate_exits_paragraph(
        &task.id,
        crate::tools::core::guidance::supervisor_prefix(),
    );
    let remediation = if parent_is_epic_branch {
        format!(
            "Remediation:\n\
             1. {drain}\n\
             {epic_push_state_step}\
             {durable_step}\
             4. Close again with {retry} to park it, then ask your supervisor to merge \
             {factory_branch} into {parent_branch}: {merge_request}. The supervisor \
             merges with `{merge}`; the merge verdict closes the task.\n\n\
             {exits}"
        )
    } else if local_merge {
        // cas-dc1b (M03): local_merge keeps the factory branch local and the
        // PreToolUse guard denies `git push origin`, so neither a push nor a
        // PR is a step this worker can take. The supervisor merges the local
        // branch; the worker asks for that merge and re-closes.
        format!(
            "Remediation (delivery mode local_merge — do NOT push origin; the \
             supervisor merges your local branch):\n\
             1. {drain}\n\
             2. Commit everything on {factory_branch}; leave it local.\n\
             3. Close again with {retry} to park it, then ask your supervisor to merge it \
             into {parent_branch}: {merge_request}. The merge verdict closes the task.\n\n\
             {exits}"
        )
    } else {
        format!(
            "Remediation:\n\
             1. {drain}\n\
             2. Push {factory_branch} to its remote: `{push}`\n\
             3. Open a PR targeting {parent_branch}: \
             `{pr}`\n\
             4. Merge the PR. Cassy already measured this branch against both \
             {parent_branch} and origin/{parent_branch}, so fetching again will not \
             change the count. To check a merge you believe landed: \
             `{ancestry}`.\n\
             5. Retry {retry}.\n\n\
             {exits}"
        )
    };

    // cas-e74c: when a receipt was supplied but did not validate, say why —
    // otherwise the worker sees a bare MERGE REQUIRED and cannot tell that
    // their receipt was even considered.
    let receipt_note = match receipt_rejection_reason {
        Some(reason) => format!(
            "\nThe supplied commit_receipt was not accepted as merge evidence: \
             {reason}.\n"
        ),
        None => String::new(),
    };

    MergeStateGateOutcome::Reject(format!(
        "⚠️ MERGE REQUIRED\n\n\
         task close rejected: {factory_branch} has {stranded} commit(s) from this task \
         not on {parent_branch}.\n{diagnostic_receipt}\n{receipt_note}\n\
         The branch must be merged into {parent_branch} before closing. This \
         guard cannot be bypassed (use of supervisor_override=true does not \
         skip merge-state checks — it is a data-state guard, not a review \
         gate).\n\n\
         {remediation}",
    ))
}

/// Count commits reachable from `factory_branch` but not from
/// `parent_branch`, within the git repository rooted at `repo_path`.
///
/// Returns 0 (treated as "merged" by [`run_factory_branch_merge_gate`])
/// when:
/// - The factory branch ref does not resolve locally (worker may
///   have pushed-and-pruned, or never pushed in this checkout).
/// - The merge-base between the two refs cannot be computed.
/// - `git rev-list --count` fails or returns an unparseable value.
///
/// Mirrors the shell-out style of
/// [`check_additive_only_branch_violations`] — no external git crate.
///
/// cas-cf64 (P3, option-injection hardening): returns `u32::MAX`
/// ("maximally stranded", forcing the caller to Reject) instead of the
/// usual graceful-degradation `0` when either ref fails
/// [`is_safe_git_refname`] — a ref starting with `-` reaching
/// `git merge-base`/`git rev-list` would be parsed as an option, not a ref
/// name. This is a deliberate departure from this function's normal
/// fail-open-to-0 posture: an invalid ref here means corrupted task data
/// or a malformed call, and the safe direction for a close-integrity gate
/// is to refuse, not to silently treat unparseable input as "merged".
pub fn count_unmerged_factory_commits(
    repo_path: &std::path::Path,
    factory_branch: &str,
    parent_branch: &str,
) -> u32 {
    use crate::bounded_process::Command;

    if !is_safe_git_refname(factory_branch) || !is_safe_git_refname(parent_branch) {
        return u32::MAX;
    }

    // Resolve merge-base explicitly so we get a clean failure signal
    // when either ref can't be resolved (vs. silently comparing
    // against the wrong base via the `a..b` revspec).
    let merge_base_out = Command::new("git")
        .args(["merge-base", parent_branch, factory_branch])
        .current_dir(repo_path)
        .measurement_output();
    let merge_base = match merge_base_out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        _ => return 0,
    };
    if merge_base.is_empty() {
        return 0;
    }

    let count_range = format!("{parent_branch}..{factory_branch}");
    let count_out = Command::new("git")
        .args(["rev-list", "--count", &count_range])
        .current_dir(repo_path)
        .measurement_output();
    match count_out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
            .trim()
            .parse::<u32>()
            // Saturate on overflow so an implausibly large count
            // still maps to "stranded" (Reject), not 0 (Proceed).
            // Unreachable in practice but the semantically correct
            // direction for an unparseable count.
            .unwrap_or(u32::MAX),
        _ => 0,
    }
}


/// cas-5485 / cas-2938: true when the live factory tip is **known** fully
/// merged into `parent_branch` or `origin/<parent>` (KnownZero only).
///
/// This is the auditable "refresh to current factory tip" acceptance proof
/// used when a parked pre-rebase (or pre-squash) anchor still looks
/// stranded by ancestry. Does not treat Unknown as merged.
pub(super) fn live_factory_tip_known_fully_merged(
    repo_path: &std::path::Path,
    factory_branch: &str,
    parent_branch: &str,
    origin_parent_branch: &str,
) -> bool {
    if matches!(
        known_unmerged_factory_commits(repo_path, factory_branch, parent_branch),
        KnownUnmergedCount::KnownZero
    ) {
        return true;
    }
    git_ref_exists(repo_path, origin_parent_branch)
        && matches!(
            known_unmerged_factory_commits(repo_path, factory_branch, origin_parent_branch),
            KnownUnmergedCount::KnownZero
        )
}

/// cas-5485 P2: true when every commit unique to `commit_ish` (vs
/// `parent_ref`) has a patch-id-equivalent commit on `parent_ref`
/// (`git cherry` marks them `-`).
///
/// Used when a parked pre-rebase tip A was rewritten to A' and A' is
/// integrated, but the live factory HEAD carries later unmerged work B
/// (so live KnownZero cannot clear). Equivalence is evaluated against
/// the **parked task anchor**, never against live HEAD — so B cannot
/// satisfy task A.
///
/// Fail-closed: missing refs, unsafe names, failed `git cherry`, empty
/// output (no positive evidence), or any `+` (non-equivalent) line →
/// false.
pub fn commit_patches_cherry_equivalent_on_parent(
    repo_path: &std::path::Path,
    commit_ish: &str,
    parent_ref: &str,
) -> bool {
    use crate::bounded_process::Command;

    if !is_safe_git_refname(commit_ish) || !is_safe_git_refname(parent_ref) {
        return false;
    }
    if !git_ref_exists(repo_path, commit_ish) || !git_ref_exists(repo_path, parent_ref) {
        return false;
    }

    // `git cherry <upstream> <head>` lists commits reachable from head but
    // not upstream; prefix `-` = equivalent patch on upstream, `+` = not.
    let cherry_out = Command::new("git")
        .args(["cherry", parent_ref, commit_ish])
        .current_dir(repo_path)
        .measurement_output();
    let Ok(o) = cherry_out else {
        return false;
    };
    if !o.status.success() {
        return false;
    }

    let stdout = String::from_utf8_lossy(&o.stdout);
    let mut saw_equivalent = false;
    for line in stdout.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        // Lines look like "+ <sha>" or "- <sha>".
        if t.starts_with('+') {
            return false;
        }
        if t.starts_with('-') {
            saw_equivalent = true;
            continue;
        }
        // Unrecognized cherry output is not evidence of equivalence.
        return false;
    }
    // Empty output is not positive proof (already-ancestor cases are
    // handled by the primary ancestry path; fail closed here).
    saw_equivalent
}

/// cas-fdc9 (GH #66): count commits on `commit_ish` that are on NEITHER the
/// local `parent_branch` ref NOR its remote-tracking `origin/<parent_branch>`.
///
/// A factory worktree is cut with whatever the local target ref pointed at and
/// never advances it. On a repository whose target moves often, that ref is
/// stale within minutes, so a count measured against it is arithmetic about a
/// base nobody merges into — the reported "9 commits not on staging" when
/// exactly one was unmerged. Both refs are consulted because either one can be
/// the current truth: origin is ahead when merges land elsewhere, and the local
/// ref is ahead for a local-only epic branch that is never pushed.
///
/// Returns `None` when git cannot answer (missing ref, failed rev-list), so
/// callers keep their existing fail-closed local measurement instead of
/// treating "couldn't tell" as "nothing stranded".
pub(crate) fn count_unmerged_against_targets(
    repo_path: &std::path::Path,
    commit_ish: &str,
    parent_branch: &str,
) -> Option<u32> {
    use crate::bounded_process::Command;

    if !is_safe_git_refname(commit_ish) || !is_safe_git_refname(parent_branch) {
        return None;
    }
    if !git_ref_exists(repo_path, commit_ish) || !git_ref_exists(repo_path, parent_branch) {
        return None;
    }

    let origin_parent = format!("origin/{parent_branch}");
    let count_range = format!("{parent_branch}..{commit_ish}");
    let mut args = vec!["rev-list", "--count", count_range.as_str()];
    if git_ref_exists(repo_path, &origin_parent) {
        args.push("--not");
        args.push(origin_parent.as_str());
    }

    let out = Command::new("git")
        .args(&args)
        .current_dir(repo_path)
        .measurement_output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

/// Return a bounded list of commits on `commit_ish` that are reachable from
/// neither close-gate target. Used only to make a rejection self-diagnosing;
/// an empty result is deliberately not interpreted as merge evidence.
pub(super) fn unmerged_commit_shas_against_targets(
    repo_path: &std::path::Path,
    commit_ish: &str,
    parent_branch: &str,
    limit: usize,
) -> Vec<String> {
    use crate::bounded_process::Command;

    if limit == 0
        || !is_safe_git_refname(commit_ish)
        || !is_safe_git_refname(parent_branch)
        || !git_ref_exists(repo_path, commit_ish)
        || !git_ref_exists(repo_path, parent_branch)
    {
        return Vec::new();
    }

    let origin_parent = format!("origin/{parent_branch}");
    let limit = format!("--max-count={limit}");
    let count_range = format!("{parent_branch}..{commit_ish}");
    let mut args = vec!["rev-list", limit.as_str(), count_range.as_str()];
    if git_ref_exists(repo_path, &origin_parent) {
        args.push("--not");
        args.push(origin_parent.as_str());
    }
    let Ok(out) = Command::new("git")
        .args(&args)
        .current_dir(repo_path)
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|sha| sha.len() == 40 && sha.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .map(str::to_string)
        .collect()
}


/// cas-2938: true when the tip tree of `commit_ish` appears on `parent_ref`.
///
/// Clean GitHub squash-merges rewrite the commit SHA (so ancestry fails)
/// but preserve the factory tip tree as the squash commit's tree. Scanning
/// parent history for that tree object is the content-level equivalence
/// check that lets an AwaitingMerge task clear after squash without
/// requiring the pre-squash SHA to be an ancestor.
///
/// Returns false on any resolution failure (missing ref, unsafe name,
/// empty tree sha) — fail closed toward "not integrated" so the live-ref
/// path / Reject can still decide.
pub(super) fn commit_tip_tree_reachable_from(
    repo_path: &std::path::Path,
    commit_ish: &str,
    parent_ref: &str,
) -> bool {
    use crate::bounded_process::Command;

    if !is_safe_git_refname(commit_ish) || !is_safe_git_refname(parent_ref) {
        return false;
    }
    if !git_ref_exists(repo_path, commit_ish) || !git_ref_exists(repo_path, parent_ref) {
        return false;
    }

    let tree_out = Command::new("git")
        .args(["rev-parse", &format!("{commit_ish}^{{tree}}")])
        .current_dir(repo_path)
        .measurement_output();
    let tree = match tree_out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        _ => return false,
    };
    if tree.is_empty() || !tree.chars().all(|c| c.is_ascii_hexdigit()) {
        return false;
    }

    // Walk parent history for any commit whose tree matches the anchor tip.
    // `--pretty=%T` emits one tree SHA per commit; exact-line match avoids
    // substring false positives from longer hashes (full SHA is fixed length).
    let log_out = Command::new("git")
        .args(["log", "--pretty=%T", parent_ref])
        .current_dir(repo_path)
        .measurement_output();
    match log_out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
            .lines()
            .any(|line| line.trim() == tree),
        _ => false,
    }
}

/// Is `commit` reachable from any of `trunk_refs`?
///
/// Used to classify a commit in an anchor's range as inherited spawn base
/// rather than task work (cas-2a99 / GH #131).
pub(super) fn commit_reachable_from_any(
    repo_path: &std::path::Path,
    commit: &str,
    trunk_refs: &[String],
) -> bool {
    use crate::bounded_process::Command;

    if !is_safe_git_refname(commit) {
        return false;
    }
    trunk_refs.iter().any(|trunk| {
        matches!(
            Command::new("git")
                .args(["merge-base", "--is-ancestor", commit, trunk])
                .current_dir(repo_path)
                .measurement_status(),
            Ok(status) if status.success()
        )
    })
}

/// The repository's trunk refs — `origin/<default>` and local `<default>` —
/// for spawn-base classification (cas-2a99 / GH #131).
///
/// Returns only refs that actually resolve. An empty result means trunk is
/// unknowable here, and every caller must then fall back to its stricter
/// pre-existing behaviour rather than treating "no trunk" as "nothing is
/// inherited" — otherwise an unresolvable trunk would silently widen the
/// exclusion set to everything.
pub(super) fn resolve_trunk_refs(repo_path: &std::path::Path) -> Vec<String> {
    let Ok(default_branch) = resolve_close_gate_default_branch(repo_path) else {
        return Vec::new();
    };
    [format!("origin/{default_branch}"), default_branch]
        .into_iter()
        .filter(|r| git_ref_exists(repo_path, r))
        .collect()
}

/// cas-2a99 (GH #131): does the anchor's own TASK WORK have a patch-equivalent
/// on `parent_ref`, ignoring commits it merely inherited from its spawn base?
///
/// [`commit_patches_cherry_equivalent_on_parent`] requires EVERY commit unique
/// to the anchor to be cherry-equivalent on the parent. A factory worktree is
/// cut from whatever trunk pointed at when the worker spawned, so an anchor's
/// range routinely contains commits that were never this task's work — in the
/// #131 incident, a docs commit inherited from the spawn base, dropped by the
/// worker's rebase and never landed on the epic. One such commit made the
/// whole proof fail and reported a fully merged child as carrying stranded
/// commits, hard-blocking the epic's close.
///
/// The discriminator is reachability from trunk: a commit already reachable
/// from `origin/<default>` or local `<default>` is inherited spawn base BY
/// DEFINITION and cannot be work this task produced on its factory branch.
/// Those are excluded from the required-equivalence set. EVERY remaining
/// commit must still be cherry-equivalent on the parent, so a genuinely
/// dropped work commit — never trunk-reachable — still poisons the proof and
/// still blocks. That property is the fence around this deliberate loosening.
///
/// Fail-closed in every ambiguous direction: unsafe/missing refs, a failed
/// `git cherry`, unrecognized cherry output, an unresolvable trunk, or an
/// absence of any positively-equivalent commit all return `false`.
pub fn anchor_work_patches_equivalent_on_parent(
    repo_path: &std::path::Path,
    commit_ish: &str,
    parent_ref: &str,
) -> bool {
    use crate::bounded_process::Command;

    if !is_safe_git_refname(commit_ish) || !is_safe_git_refname(parent_ref) {
        return false;
    }
    if !git_ref_exists(repo_path, commit_ish) || !git_ref_exists(repo_path, parent_ref) {
        return false;
    }

    // No resolvable trunk → nothing can be classified as inherited, so this
    // degrades to the strict whole-range check rather than excluding blindly.
    let trunk_refs = resolve_trunk_refs(repo_path);

    let cherry_out = Command::new("git")
        .args(["cherry", parent_ref, commit_ish])
        .current_dir(repo_path)
        .measurement_output();
    let Ok(o) = cherry_out else {
        return false;
    };
    if !o.status.success() {
        return false;
    }

    let stdout = String::from_utf8_lossy(&o.stdout);
    let mut saw_equivalent = false;
    for line in stdout.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if let Some(sha) = t.strip_prefix('+') {
            let sha = sha.trim();
            // Inherited spawn-base commit: not this task's work, so its
            // absence from the parent is not evidence of stranded work.
            if !trunk_refs.is_empty() && commit_reachable_from_any(repo_path, sha, &trunk_refs) {
                continue;
            }
            // A non-trunk-reachable commit with no equivalent on the parent
            // is real work that did not land. Refuse.
            return false;
        }
        if t.starts_with('-') {
            saw_equivalent = true;
            continue;
        }
        // Unrecognized cherry output is not evidence of equivalence.
        return false;
    }
    // Empty output, or a range consisting only of inherited base commits, is
    // not positive proof that this task's work landed.
    saw_equivalent
}


/// cas-ba4a: resolve `sha` to a commit, fetching it from `origin` by SHA
/// through the bounded runner when this checkout lacks it (a force-pushed or
/// deleted lane, or a squash-merged PR whose head lives only on the remote).
/// The error says why it could not be resolved.
pub(crate) fn resolve_or_fetch_commit(
    repo_path: &std::path::Path,
    sha: &str,
) -> Result<String, String> {
    let resolve = || resolve_branch_sha(repo_path, &format!("{sha}^{{commit}}"));
    if let Some(head) = resolve() {
        return Ok(head);
    }
    if !is_safe_git_refname(sha) || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("it is not a commit SHA, so it was not fetched".to_string());
    }
    if !origin_remote_configured(repo_path) {
        return Err("this checkout has no origin remote to fetch it from".to_string());
    }
    Err(
        match run_bounded_git_fetch(repo_path, &["fetch", "--quiet", "--no-tags", "origin", sha]) {
            BoundedFetch::Succeeded => match resolve() {
                Some(head) => return Ok(head),
                None => "`git fetch origin <sha>` succeeded but the commit still does not resolve"
                    .to_string(),
            },
            BoundedFetch::Failed => "`git fetch origin <sha>` failed".to_string(),
            BoundedFetch::TimedOut => format!(
                "`git fetch origin <sha>` did not finish within {}s",
                FETCH_TIMEOUT.as_secs()
            ),
            BoundedFetch::NotStarted(error) => format!("git could not be started: {error}"),
        },
    )
}

pub(crate) fn parked_delivery_head(
    repo_path: &std::path::Path,
    task: &Task,
) -> Result<Option<String>, String> {
    if task.status != TaskStatus::AwaitingMerge { return Ok(None); }
    if let Some(branch) = task_delivery_branch(repo_path, task) {
        return Ok(delivery_branch_tip(repo_path, task, &branch));
    }
    Ok(None)
}

/// `task`'s delivery tip: the live tip of the branch close measures, else of
/// the first [`task_delivery_branch_candidates`] lane, that holds its delivery.
/// A lane still at the task's start base holds none. One only named for the
/// assignee may be reused, so its tip must belong to this delivery cycle.
pub fn delivery_tip(repo: &std::path::Path, task: &Task) -> Option<String> {
    let start_base = task.deliverables.factory_branch_start.as_ref().map(|start| start.base_sha.as_str());
    let mut cycle = task.clone();
    cycle.deliverables.historical_factory_branch_anchors.clear();
    let measured = task.assignee.as_deref()
        .map(|assignee| close_measured_factory_branch(repo, task, assignee));
    measured.into_iter().chain(task_delivery_branch_candidates(task)).find_map(|branch| {
        let recorded = crate::factory_isolation::is_recorded_delivery_branch(task, remote_branch_name(&branch));
        if !recorded && ![branch.clone(), format!("origin/{branch}")].iter()
            .any(|reference| git_ref_exists(repo, reference))
        {
            return None;
        }
        delivery_branch_tip(repo, task, &branch).filter(|tip| {
            (recorded && start_base != Some(tip.as_str()))
                || super::super::merge_close::delivery_tip_belongs_to_task(repo, &cycle, &branch, tip)
        })
    })
}

pub fn delivery_branch_tip(repo: &std::path::Path, task: &Task, branch: &str) -> Option<String> {
    peer_lane_tip(repo, branch, task.delivery_mode)
}

/// Return whether this checkout has an `origin` remote whose target refs are
/// the shared integration authority. A repository with no origin remains a
/// supported local-only development repository; a configured origin with no
/// matching target ref must not let a local trunk ref masquerade as landed.
pub(super) fn origin_remote_configured(repo_path: &std::path::Path) -> bool {
    crate::bounded_process::Command::new("git")
        .args(["remote", "get-url", "origin"])
        .current_dir(repo_path)
        .measurement_output()
        .is_ok_and(|output| output.status.success())
}
