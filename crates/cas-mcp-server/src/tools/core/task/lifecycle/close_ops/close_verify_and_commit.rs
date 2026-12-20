use super::*;

impl CasCore {
    // gate-audit[supervisor_override]: bypass G-74,G-61,G-78,G-83 The terminal checks record each accepted waiver before assembling the close receipt.
    // gate-audit[bypass_close_gates]: selector A measured non-delivery disposition selects applicable checks; it does not waive a delivered-code check.
    // gate-audit[evidence_only]: selector Publishes the receipt for the separately authorized and measured non-integration terminal disposition.
    // gate-audit[shipped_timeout_waiver]: selector Replays the recorded, exact-dispatch approval for shipped work.
    // gate-audit[skip_verification]: selector Applies the verification disposition calculated before the verification jail.
    pub(super) async fn verify_and_commit_close(
        &self,
        close: CloseAfterParkChecks<'_>,
        finalize_receipt: impl FnOnce(
            String,
            Vec<&'static str>,
            &CloseNoteTracker<'_>,
            &[String],
        ) -> CallToolResult,
    ) -> Result<CallToolResult, McpError> {
        let CloseAfterParkChecks {
            req,
            inline_external_ref,
            phase: _phase,
            caller_task,
            task_store,
            mut task,
            close_snapshot,
            mut close_notes,
            mut accepted_override_codes,
            mut registry_upkeep_notices,
            close_disposition,
            supervisor_override,
            operator_recovery,
            operator_recovery_below_tier_two,
            no_delivery_declared,
            no_delivery_task,
            empty_delivery,
            evidence_only_receipt,
            negative_result_receipt,
            external_verification_receipt,
            measured_evidence,
            published_delivery,
            parent_epic,
            close_project_root,
            declared_repo_context,
            close_repo_verified,
            resolved_parent_branch,
            worker_worktree_path,
            supervisor_closing_merged_anchor,
            supervisor_closing_merged_receipt,
            task_commit_identity,
            commit_receipt_window,
            branch_head,
            parked_head,
            gone_epic_branch_receipt,
            epic_ci_deliveries,
            published_epic_proof,
            epic_squash_target,
            ops_only_epic_note,
            recovered_epic,
            deferred_epic_override_note,
            epic_issue_warning,
            spec_acceptance_warning,
            report_gate,
            report_covered,
            shipped_timeout_waiver,
            renew_expired_task_dispatch,
            takeover_head,
            reviewed_delivery,
            depth_light,
            is_factory_worker,
            verification_enabled,
            tier_two,
            assignee_state,
            skip_reason,
            skip_verification,
            supervisor_is_assignee,
            rapid_unsampled,
            verification_tier,
            tier_skips_verifier,
            release_verdict_covers,
        } = close;
        let delivery_receipt = req.commit_receipt.as_deref();

        // gate[G-68 park as-of]: Verification jail (VERIFICATION REQUIRED / FAILED / timed out)
        if takeover_head.is_some() || renew_expired_task_dispatch.is_some()
            || (verification_enabled
                && !skip_verification
                && !depth_light
                && !rapid_unsampled
                && !tier_skips_verifier
                && !release_verdict_covers
                && shipped_timeout_waiver.is_none())

        {
            // cas-5597: every factory worker's close parks; the merge verdict closes.
            let is_worker_without_subagents = crate::harness_policy::is_worker_from_env();

            // Check for approved verification
            if let Ok(verification_store) = self.open_verification_store() {
                // Determine verification type and agent based on task type
                let is_epic = task.task_type == TaskType::Epic;
                let verification_type = required_verification_type(task.task_type);
                let verifier_agent = "task-verifier";

                // Get the appropriate verification (by type for epics, any for tasks).
                // A bound report gate already carries its exact verdict.
                let task_wide_latest = if report_gate.approval().is_some() {
                    Ok(None)
                } else if is_epic {
                    verification_store.get_latest_for_task_by_type(&req.id, verification_type)
                } else {
                    verification_store.get_latest_for_task(&req.id)
                };
                let mut typed_dispatch = match report_gate.approval() {
                    Some(approval) => Some(approval.dispatch.clone()),
                    None => match cas_store::get_latest_verification_dispatch(&self.cas_root, &req.id) {
                        Ok(dispatch) => dispatch,
                        Err(error) => {
                            return Ok(Self::tool_error(crate::gates::tag("G-68", format!(
                                "⚠️ VERIFICATION DISPATCH INVALID\n\n\
                                     Task {} has unreadable durable verification-dispatch state: {}. \
                                     Cassy refuses to infer authority or recovery from corrupt metadata.",
                                req.id, error
                            ))));
                        }
                    },
                };
                let mut superseded_approved_verdict_id = None;
                let mut rejected_review_dispatch = None;

                let resolved_verdict = match report_gate.approval() {
                    Some(approval) => Ok(Some(approval.verdict.clone())),
                    None => close_cycle_verdict(&self.cas_root, typed_dispatch.as_ref(), None),
                };
                if let Some(dispatch) = typed_dispatch.as_ref()
                    && let Ok(Some(verdict)) = resolved_verdict.as_ref()
                    && verdict.status == VerificationStatus::Approved
                {
                    self.verify_premerge_promotion(&task, dispatch, &verdict.id, &close_project_root, &resolved_parent_branch)?;
                }

                // Revalidate repository-bound legacy proof even after a verdict
                // was recorded. This prevents an approval from authorizing file
                // or Git changes made after the verifier finished. Invalidation
                // is exact and task-scoped; this close can create a fresh cycle.
                // A rejected verdict is also terminal, but it is not reusable
                // close authority: preserve its audit narrative and clear the
                // typed slot so the retry below mints a new dispatch. This is
                // especially important for no-code tasks, where the proof
                // boundary and external_ref can remain byte-for-byte unchanged.
                if let Some(dispatch) = typed_dispatch.as_ref()
                    && let Ok(Some(verdict)) = resolved_verdict.as_ref()
                    && verdict.status == VerificationStatus::Rejected
                {
                    let rejection_note = format!(
                        "Verification rejected (dispatch {}; verdict {}): {}",
                        dispatch.id, verdict.id, verdict.summary
                    );
                    close_notes.record(&mut task, &rejection_note);
                    rejected_review_dispatch = Some(dispatch.id.clone());
                    typed_dispatch = None;
                }

                // gate[G-69 close-after-merge integrity]: Repository-proof revalidation after verdict
                if let Some(dispatch) = typed_dispatch.as_ref()
                    && let Some(repository) = dispatch.repository.as_ref()
                    && !reviewed_delivery.as_ref().is_some_and(|reviewed| {
                        reviewed.dispatch == dispatch.id && reviewed.landed_proof_is_covered(
                            &self.cas_root, &close_project_root, &task, &resolved_parent_branch,
                        )
                    })
                    && crate::tools::core::task::lifecycle::repository_proof::verify_repository_proof(
                        repository,
                    )
                    .is_err()
                {
                    if let Ok(Some(verdict)) = resolved_verdict.as_ref()
                        && matches!(
                            verdict.status,
                            VerificationStatus::Approved | VerificationStatus::Skipped
                        )
                    {
                        superseded_approved_verdict_id = Some(verdict.id.clone());
                    }
                    cas_store::invalidate_verification_dispatch_for_repository_drift(
                        &self.cas_root,
                        &dispatch.id,
                    )
                    .map_err(|error| McpError {
                        code: ErrorCode::INTERNAL_ERROR,
                        message: Cow::from(format!(
                            "Failed to invalidate changed repository proof: {error}"
                        )),
                        data: None,
                    })?;
                    typed_dispatch = None;
                }

                // Whether a prior verification row (of any status) already
                // exists. Used below to decide whether to persist a fresh
                // dispatch-request marker so the close attempt is durably
                // observable instead of fire-and-forget.
                let had_prior_verification = report_gate.approval().is_some()
                    || matches!(&task_wide_latest, Ok(Some(_)));

                // A verdict authorizes only the exact durable proof cycle it
                // resolved. Task-wide rows remain readable for legacy timeout
                // diagnostics but can never authorize a current close.
                let latest = match &report_gate {
                    super::super::report_proof::ReportGate::Exempt | super::super::report_proof::ReportGate::Bound(_)
                        if typed_dispatch.is_some() =>
                    {
                        resolved_verdict
                    }
                    super::super::report_proof::ReportGate::Exempt => {
                        close_cycle_verdict(&self.cas_root, None, task_wide_latest.as_ref().ok().and_then(|row| row.as_ref()))
                    }
                    _ => Ok(None),
                };

                // Typed state is authoritative for new dispatches. The legacy
                // Error row remains a readable fallback for pre-m211 databases,
                // but cannot grant authority.
                let now = chrono::Utc::now();

                if let Some(dispatch) = typed_dispatch.as_ref()
                    && matches!(
                        dispatch.state,
                        cas_types::VerificationDispatchState::Pending
                            | cas_types::VerificationDispatchState::Claimed
                    )
                    && dispatch.deadline_at <= now
                {
                    let timed_out = cas_store::timeout_verification_dispatch(
                        &self.cas_root,
                        &req.id,
                        now,
                    )
                    .map_err(|error| McpError {
                        code: ErrorCode::INTERNAL_ERROR,
                        message: Cow::from(format!(
                            "Failed to persist verification timeout: {error}"
                        )),
                        data: None,
                    })?
                    .ok_or_else(|| McpError {
                        code: ErrorCode::INTERNAL_ERROR,
                        message: Cow::from(
                            "Exact verification timeout changed before persistence; retry close.",
                        ),
                        data: None,
                    })?;
                    persist_close_flags(task_store.as_ref(), &task, |task| {
                        task.pending_verification = false;
                    })
                        .map_err(|error| McpError {
                            code: ErrorCode::INTERNAL_ERROR,
                            message: Cow::from(format!(
                                "Failed to recover timed-out task transition: {error}"
                            )),
                            data: None,
                        })?;
                    if let Ok(agent_store) = self.open_agent_store() {
                        let _ = agent_store.release_lease_for_task(
                            &req.id,
                            "Verification dispatch timed out: supervisor recovery required",
                        );
                    }
                    let elapsed_mins = (now - timed_out.requested_at).num_seconds() / 60;
                    let recovery_action = timed_out.recovery_action.to_string();
                    return Ok(Self::tool_error(crate::gates::tag("G-68", gate_text::verification_timeout_message(
                        &req.id,
                        required_verification_type(task.task_type),
                        gate_text::VerificationTimeout {
                            dispatch_id: &timed_out.id,
                            waited_mins: Some(elapsed_mins),
                            recovery_action: Some(&recovery_action),
                        },
                        crate::tools::core::guidance::supervisor_prefix(),
                        crate::tools::core::guidance::caller_prefix(),
                        crate::harness_policy::is_worker_from_env(),
                    ))));
                }

                // GH #2270, GH #2244: a historical factory delivery whose commit is
                // already on its target can never gain a pre-merge verdict. The
                // operator's recorded decision for its epic, cited with that
                // containment commit, authorizes the close; the content gate above
                // has already proven (or reviewed the drop of) its tree effect.
                // Tier 2 keeps its retained adversarial review. The cited commit
                // may be the containing merge, so the recorded delivery anchor
                // itself must also be on the target.
                let contained_recovery = (operator_recovery.as_ref().is_some_and(|decision| decision.waives("G-70"))
                    && operator_recovery_below_tier_two && !is_epic
                    && !in_cassy_merge_close()
                    && task.deliverables.factory_branch_anchor.as_deref().is_some_and(|anchor|
                        commit_is_merged_into_parent(&close_project_root, anchor, &resolved_parent_branch))
                    && self.resolve_live_supervisor_authority().is_ok())
                .then_some(req.commit_receipt.as_deref())
                .flatten()
                .and_then(|receipt| resolve_task_commit_receipt_sha(&close_project_root, receipt).ok())
                .filter(|sha| commit_is_merged_into_parent(&close_project_root, sha, &resolved_parent_branch));

                if operator_recovery.is_some() && contained_recovery.is_none()
                    && latest.is_ok()
                    && !matches!(&latest, Ok(Some(v)) if matches!(v.status,
                        VerificationStatus::Approved | VerificationStatus::Skipped | VerificationStatus::Rejected))
                {
                    return Ok(Self::tool_error(crate::gates::tag("G-164", format!(
                        "OPERATOR RECOVERY DECISION REJECTED: task {} is not a contained historical delivery the decision can close. It needs a non-Tier-2 factory delivery whose recorded anchor and cited commit_receipt are both on {resolved_parent_branch}.",
                        task.id
                    ))));
                }
                match latest {
                    Ok(None) | Ok(Some(_)) if contained_recovery.is_some() => {
                        close_notes.record(&mut task, &format!(
                            "DECISION: operator recovery decision {} ({}) closed integrated historical delivery {}, contained in {resolved_parent_branch}; no pre-merge approval existed and none was created.",
                            operator_recovery.as_ref().map(|decision| decision.id.as_str()).unwrap_or_default(),
                            operator_recovery.as_ref().map(|decision| decision.scope.as_str()).unwrap_or_default(),
                            contained_recovery.as_deref().unwrap_or_default()
                        ));
                    }
                    Ok(Some(v))
                        if (v.status == VerificationStatus::Approved
                            || v.status == VerificationStatus::Skipped)
                            && v.verification_type == verification_type =>
                    {
                        // Verification approved or explicitly skipped
                        // (supervisor bypass row from a prior orphaned close) —
                        // proceed with close. See cas-82d6.
                    }
                    Ok(Some(v)) if v.status == VerificationStatus::Rejected => {
                        // Verification rejected, block close
                        if crate::release_reconcile::active() && task.task_type != TaskType::Epic {
                            return Ok(Self::tool_error(crate::gates::tag("G-128", "RELEASE_MEMBER_REVIEW_REQUIRED: existing task review is missing; retained in the release receipt without issuing a post-release dispatch.")));
                        }
                        // Only auto-claim if the closing agent is the task's assignee.
                        // If a supervisor closes a worker's task, skip the lease to avoid
                        // locking the task to the supervisor.
                        let is_assignee = self.caller_is_task_assignee(&task);
                        if is_assignee {
                            self.auto_claim_for_verification(&req.id, task_store.as_ref())?;
                        }

                        let issue_count = v.issues.len();
                        let blocking = v
                            .issues
                            .iter()
                            .filter(|i| i.severity == crate::types::IssueSeverity::Blocking)
                            .count();

                        // Include new close reason if provided (may have been fixed)
                        let close_reason_note = if let Some(ref reason) = req.reason {
                            format!(
                                "\n\n## New Close Reason Provided\n\
                                ```\n{reason}\n```\n\n\
                                If resubmitting, ensure the close reason describes COMPLETED work only.\n\
                                Do not use language like 'remaining', 'beyond scope', 'will need to', etc."
                            )
                        } else {
                            String::new()
                        };

                        return Ok(Self::tool_error(crate::gates::tag("G-68", format!(
                            "⚠️ VERIFICATION FAILED\n\n\
                            Task {} has a rejected verification with {} issue(s) ({} blocking).\n\n\
                            Summary: {}\n\n\
                            {}{}\n\n\
                            {}",
                            req.id,
                            issue_count,
                            blocking,
                            v.summary,
                            if is_worker_without_subagents {
                                // cas-8aaf: use harness-appropriate tool aliases.
                                format!(
                                    "To fix: FIX_THE_CLASS: Fix the class of defect across the whole affected flow, not only the cited lines, in this worker and commit; your next close parks the fix. {}",
                                    gate_text::WORKER_CLOSE_OWNERSHIP
                                )
                            } else {
                                format!(
                                    "To fix: FIX_THE_CLASS: Fix the class of defect across the whole affected flow, not only the cited lines, then retry {caller_task} action=close id={}; Cassy's daemon-owned verifier reviews the new dispatch.",
                                    req.id
                                )
                            },
                            close_reason_note,
                            if is_worker_without_subagents {
                                // cas-8aaf: use harness-appropriate coordination tool.
                                String::new()
                            } else {
                                format!(
                                    "{} A native Task/Agent verifier shares your MCP caller and cannot record a verdict.",
                                    gate_text::SUPERVISOR_CLOSE_RECOVERY
                                )
                            }
                        ))));
                    }
                    Ok(None) | Ok(Some(_)) => {
                        // No verification or pending/error status.
                        //
                        // GH #1712: an untyped "Dispatch requested" marker is audit
                        // only. The typed dispatch is the one wait this attempt can
                        // hold, so a marker left by an earlier attempt neither
                        // blocks nor times out here; this close mints its own
                        // dispatch below and names it to the caller.
                        //
                        // No worker-supplied review envelope is accepted; use the standard verification jail.
                        // Capture the repository boundary before mutating the task
                        // or its lease. If Git inspection fails, the close remains
                        // failure-atomic instead of leaving a pending task without a
                        // dispatch.
                        // A transactional delivery close runs after the
                        // supervisor has published the target and persisted
                        // CloseReady. Bind that post-merge cycle to the
                        // target checkout, even when the worker worktree is
                        // still present, so the proof describes the merged
                        // head rather than the source branch that was just
                        // consumed.
                        let post_merge_target = if task.status == TaskStatus::AwaitingMerge
                            && task.deliverables.factory_branch_anchor.is_some()
                        {
                            Some(close_project_root.clone())
                        } else {
                            req.commit_receipt
                                .as_deref()
                                .and_then(|receipt| {
                                    cas_store::get_latest_worker_delivery(
                                        &self.cas_root,
                                        &req.id,
                                    )
                                    .ok()
                                    .flatten()
                                    .and_then(|(delivery, transaction)| {
                                        if !matches!(
                                            transaction.state,
                                            cas_types::WorkerDeliveryState::Merged
                                                | cas_types::WorkerDeliveryState::CloseReady
                                                | cas_types::WorkerDeliveryState::Delivered
                                        ) {
                                            return None;
                                        }
                                        let resolved = resolve_task_commit_receipt_sha(
                                            &close_project_root,
                                            receipt,
                                        )
                                        .ok()?;
                                        (resolved == delivery.commit_sha).then_some(())
                                    })
                                })
                                .map(|_| close_project_root.clone())
                        };
                        // cas-5200: a never-parked task merged through a PR
                        // names its delivery with commit_receipt. Once that
                        // receipt is on the target, bind the dispatch exactly
                        // like the post-merge case. Measuring the worker
                        // worktree instead bound its HEAD — already the next
                        // task's local commit — as a delivered anchor, and a
                        // rebase of that next task voided the verdict
                        // (cas-3e66, cas-ba4a).
                        let supervisor_tier_two_recovery = tier_two
                            && !in_cassy_merge_close()
                            && self.resolve_live_supervisor_authority().is_ok()
                            && matches!(self.compute_verification_skip_reason(&task, &req),
                                VerificationSkipReason::NoAssignee
                                    | VerificationSkipReason::AssigneeInactive { .. }
                                    | VerificationSkipReason::AssigneeUnregistered { .. });
                        // A retired worker's recorded delivery is the recovery
                        // boundary even when close supplies no new receipt.
                        // It must still be proven on the declared target below.
                        let recovery_anchor = verification_tier.as_ref()
                            .filter(|_| supervisor_tier_two_recovery)
                            .map(|decision| decision.tip.as_str());
                        let mut merged_receipt = if post_merge_target.is_none() || supervisor_tier_two_recovery {
                            req.commit_receipt.as_deref().or(recovery_anchor).and_then(|receipt| {
                                let resolved =
                                    resolve_task_commit_receipt_sha(&close_project_root, receipt)
                                        .ok()?;
                                commit_is_merged_into_parent(
                                    &close_project_root,
                                    &resolved,
                                    &resolved_parent_branch,
                                )
                                .then_some(resolved)
                            })
                        } else {
                            None
                        };
                        let worker_proof_worktree = if post_merge_target.is_none() && merged_receipt.is_none() {
                            self.resolve_worker_worktree_path(&task, declared_repo_context.as_ref())
                                .map_err(|error| McpError {
                                    code: ErrorCode::INVALID_PARAMS,
                                    message: Cow::from(format!(
                                        "Failed to resolve verification worktree: {error}"
                                    )),
                                    data: None,
                                })?
                        } else {
                            None
                        };
                        // GH2240: with no worker checkout here, the closer's
                        // own checkout HEAD is not this delivery. A recorded
                        // lane whose tip is already on the target binds as a
                        // post-merge delivery instead.
                        // cas-6c33 (GH2254, GH2280): a peer machine's lane
                        // is here only as its pushed ref, or not at all.
                        // Bind that pushed tip, else the target tip.
                        let mut peer_lane_proof: Option<(String, Vec<String>)> = None;
                        if worker_proof_worktree.is_none() && post_merge_target.is_none()
                            && merged_receipt.is_none() && !is_epic
                            && task.deliverables.factory_branch_start.is_some()
                        {
                            // The merged check and a target binding read the
                            // target too; refresh it like the lane.
                            if task.delivery_mode != cas_types::DeliveryMode::LocalMerge {
                                fetch_parent_branch_best_effort(&close_project_root, remote_branch_name(&resolved_parent_branch));
                            }
                            let lane_tip = task.assignee.as_deref()
                                .map(|assignee| close_measured_factory_branch(&close_project_root, &task, assignee))
                                .or_else(|| task_delivery_branch(&close_project_root, &task))
                                .and_then(|branch| peer_lane_tip(&close_project_root, &branch, task.delivery_mode));
                            merged_receipt = lane_tip.clone()
                                .filter(|tip| commit_is_merged_into_parent(&close_project_root, tip, &resolved_parent_branch));
                            if merged_receipt.is_none() {
                                peer_lane_proof = Some(match lane_tip {
                                    Some(tip) => (tip.clone(), vec![tip]),
                                    None => (resolved_parent_branch.clone(), Vec::new()),
                                });
                            }
                        }
                        let post_merge_target = post_merge_target.or_else(|| {
                            merged_receipt.as_ref().map(|_| close_project_root.clone())
                        });
                        let use_target_branch_proof = post_merge_target.is_some();
                        let proof_worktree = post_merge_target
                            .or(worker_proof_worktree)
                            .unwrap_or_else(|| close_project_root.clone());
                        // Epics have no worker delivery transaction. Their declared
                        // target (or legacy epic branch) is the verification tree,
                        // even while the supervisor checkout carries unrelated work.
                        let epic_proof_ref = if published_epic_proof.is_some() {
                            published_epic_proof.clone()
                        } else if is_epic
                            && crate::tools::core::task::lifecycle::repository_proof::is_git_worktree(&close_project_root)
                        {
                            let branch = if gone_epic_branch_receipt.is_some() {
                                resolve_close_gate_default_branch(&close_project_root)
                            } else {
                                declared_repo_context.as_ref()
                                    .map(|context| context.target_branch.clone())
                                    .or_else(|| task.branch.clone())
                                    .map(Ok)
                                    .unwrap_or_else(|| resolve_close_gate_default_branch(&close_project_root))
                            }.map_err(|message| McpError {
                                code: ErrorCode::INVALID_PARAMS,
                                message: Cow::from(message),
                                data: None,
                            })?;
                            if task.delivery_mode != cas_types::DeliveryMode::LocalMerge {
                                fetch_parent_branch_best_effort(&close_project_root, &branch);
                            }
                            Some(req.commit_receipt.as_deref()
                                .and_then(|receipt| released_epic_merge_ref(&close_project_root, &task, &branch, receipt))
                                .unwrap_or_else(|| epic_live_branch_ref(&close_project_root, &branch, task.delivery_mode)))
                        } else {
                            None
                        };
                        if let Err(message) = super::super::qa_evidence_gate::ledger_preflight(&self.cas_root, &task, true) {
                            return Ok(Self::tool_error(message));
                        }

                        // gate[G-70 close-after-merge as-of]: Pre-merge approval missing for a merged factory delivery
                        if !is_epic && !empty_delivery
                            && takeover_head.is_none()
                            && !(supervisor_tier_two_recovery && merged_receipt.is_some())
                            && !(in_contained_reconcile_close()
                                && task.deliverables.factory_branch_anchor.as_deref().is_some_and(|anchor|
                                    commit_is_merged_into_parent(&close_project_root, anchor, &resolved_parent_branch)))
                            && task.deliverables.factory_branch_anchor.is_some()
                            && (task.deliverables.factory_branch_start.is_some()
                                || task.deliverables.parked_branch.as_deref().is_some_and(|branch| branch.starts_with("factory/")))
                        {
                            let refusal = if report_covered {
                                format!(
                                    "PRE-MERGE APPROVAL MISSING: no-code report {} has no approved independent verdict for its current report. Close does not dispatch a post-merge verifier. The report closes on a fresh approval that matches it: request changes so it is delivered and reviewed again.",
                                    task.id,
                                )
                            } else if let Some(dispatch) = rejected_review_dispatch.as_deref() {
                                gate_text::rejected_premerge_review(
                                    &task.id, dispatch, crate::tools::core::guidance::supervisor_prefix(),
                                )
                            } else {
                                format!(
                                    "PRE-MERGE APPROVAL MISSING: factory delivery {} has no reusable pre-merge verdict. Close does not dispatch a post-merge verifier. For a historical delivery already integrated, a live registered supervisor audits its ancestry and content, then uses `{}task action=close id={} commit_receipt={} supervisor_override=true reason=\"Reviewed the integrated historical delivery and missing pre-merge approval\"`. This records a recovery decision; it does not create a pre-merge approval. An already-contained worktree_merge cannot supply the missing verdict. Request changes only when a code correction is needed, then review that correction before publication.",
                                    task.id, crate::tools::core::guidance::supervisor_prefix(), task.id,
                                    task.deliverables.factory_branch_anchor.as_deref().unwrap_or("<integrated-delivery-sha>")
                                )
                            };
                            return Ok(Self::tool_error(crate::gates::tag("G-70", refusal)));
                        }
                        let proof_boundary = if crate::tools::core::task::lifecycle::repository_proof::is_git_worktree(
                                &proof_worktree,
                            ) {
                                // cas-5c33: bind the delivered commit identity
                                // alongside the tree snapshot. A worker that
                                // later merges or fast-forwards to start its
                                // next task moves HEAD without touching what
                                // the verifier reviewed; with nothing
                                // delivered the anchor list is empty and the
                                // strict whole-boundary contract still holds.
                                let anchor_commits = if epic_proof_ref.is_some() {
                                    // The whole epic tree is reviewed. Checkout HEAD
                                    // and worker delivery anchors are not its boundary.
                                    Vec::new()
                                } else if let Some((_, anchors)) = peer_lane_proof.as_ref() {
                                    anchors.clone()
                                } else {
                                    crate::tools::core::task::lifecycle::repository_proof::delivered_anchor_commits(
                                    &proof_worktree,
                                    // cas-5200/cas-a32c: after a merge the receipt
                                    // and parked anchor are the whole delivery;
                                    // the target checkout's HEAD never is.
                                    (!use_target_branch_proof)
                                        .then_some(resolved_parent_branch.as_str()),
                                    merged_receipt
                                        .as_deref()
                                        .or(req.commit_receipt.as_deref()),
                                    task.deliverables.factory_branch_anchor.as_deref(),
                                )
                                };
                                // A target-bound peer proof never reads this checkout's files.
                                let proof_checkout_clean = || peer_lane_proof.is_some() || checkout_is_clean(&proof_worktree);
                                let repository_proof = if let Some(reference) = takeover_head.as_deref().or(epic_proof_ref.as_deref())
                                    .or(peer_lane_proof.as_ref().map(|(reference, _)| reference.as_str()))
                                {
                                    crate::tools::core::task::lifecycle::repository_proof::capture_repository_proof_at_target(
                                        &close_project_root, reference, anchor_commits,
                                    )
                                } else if use_target_branch_proof {
                                    if let Some(context) = declared_repo_context.as_ref() {
                                        // A declared WorkTarget is authoritative
                                        // for the post-merge verification
                                        // boundary. The primary checkout may
                                        // be parked on a different branch while
                                        // this target is checked out in a linked
                                        // worktree; bind the target branch tip
                                        // instead of its incidental HEAD (GH #821).
                                        crate::tools::core::task::lifecycle::repository_proof::capture_repository_proof_at_target(
                                            &context.repo_root,
                                            &context.target_branch,
                                            anchor_commits,
                                        )
                                    } else {
                                        // GH2240: never the closer's incidental HEAD.
                                        crate::tools::core::task::lifecycle::repository_proof::capture_repository_proof_at_target(
                                            &close_project_root,
                                            &resolved_parent_branch,
                                            anchor_commits,
                                        )
                                    }
                                } else {
                                    crate::tools::core::task::lifecycle::repository_proof::capture_repository_proof_with_anchors(
                                        &close_project_root,
                                        &proof_worktree,
                                        anchor_commits,
                                    )
                                }
                                .and_then(|proof| {
                                    // cas-defb: a no-code delivery is its external
                                    // proof; pin the reviewed commit so a sibling
                                    // merge or the lane's next task cannot stale it.
                                    // cas-f43d: so is a factory task whose recorded
                                    // lane is measured as delivering nothing, from a
                                    // clean checkout, declared or not: the reviewed
                                    // tree is exactly that commit. A legacy task with
                                    // no lane start keeps the strict boundary.
                                    if epic_proof_ref.is_none()
                                        && (task.execution_note.as_deref() == Some("no-code")
                                            || (empty_delivery && proof_checkout_clean())
                                            || (task.deliverables.factory_branch_start.is_some() && measure_no_delivery(
                                                worker_worktree_path.as_deref().unwrap_or(close_project_root.as_path()),
                                                no_delivery_task.as_ref().unwrap_or(&task), &resolved_parent_branch,
                                                delivery_receipt, commit_receipt_window.as_ref(), false,
                                            ).is_ok() && proof_checkout_clean()))
                                    {
                                        crate::tools::core::task::lifecycle::repository_proof::pin_repository_proof_to_head(&proof)
                                    } else {
                                        Ok(proof)
                                    }
                                })
                                .map_err(|error| McpError {
                                    code: ErrorCode::INVALID_PARAMS,
                                    message: Cow::from(format!(
                                        "Failed to capture verification repository proof: {error}"
                                    )),
                                    data: None,
                                })?;
                                cas_types::VerificationProofBoundary::task_at(repository_proof)
                            } else {
                                // Lightweight stores may intentionally have no Git
                                // repository, leaving no repository state to bind.
                                cas_types::VerificationProofBoundary::task()
                            };

                        // Only auto-claim if the closing agent is the task's assignee.
                        // If a supervisor closes a worker's task, skip the lease to avoid
                        // locking the task to the supervisor.
                        let is_assignee = self.caller_is_task_assignee(&task);
                        if is_assignee {
                            self.auto_claim_for_verification(&req.id, task_store.as_ref())?;
                        }

                        // Mark only this task's close transition pending.
                        let agent_id = verdict_close_owner().filter(|_| is_epic).or_else(|| self.get_agent_id().ok());
                        let close_assignee = task.assignee.clone().or_else(|| agent_id.clone());
                        if let Err(e) = persist_close_flags(task_store.as_ref(), &task, |task| {
                            task.pending_verification = true;
                            if task.assignee.is_none() {
                                task.assignee = agent_id.clone();
                            }
                        }) {
                            tracing::warn!(task_id = %req.id, error = %e, "failed to set pending_verification on task");
                        }

                        // Include close reason in the message so verifier can check it.
                        // cas-90e8: one inline line, never a fenced echo of free text.
                        let close_reason_section = req
                            .reason
                            .as_deref()
                            .map(|reason| {
                                format!(
                                    "\n\n{}",
                                    gate_text::proposed_close_reason_line(reason, verifier_agent)
                                )
                            })
                            .unwrap_or_default();

                        let verification_desc = if is_epic {
                            "Epic verification runs on the merged epic branch to verify the complete implementation.\n\
                                The agent will check that all subtask implementations integrate correctly.\n\
                                The verifier MUST record verification_type=epic."
                        } else {
                            "The agent will check for TODO comments, stubs, incomplete implementations,\n\
                                AND validate the close reason doesn't admit incomplete work."
                        };

                        // Send verification blocked activity event (for supervisor visibility)
                        // gate[N-18 notice]: Worker verification-blocked activity
                        if let Ok(agent_id) = self.get_agent_id() {
                            let event = crate::socket::DaemonEvent::WorkerActivity {
                                session_id: agent_id,
                                event_type: "worker_verification_blocked".to_string(),
                                description: format!("Awaiting verification: {}", req.id),
                                entity_id: Some(req.id.clone()),
                            };
                            let _ = crate::socket::send_event(&self.cas_root, &event);
                        }

                        // A fresh cycle that replaced an approved verdict on
                        // changed files is also the revalidation gate's refusal.
                        let revalidated = |message: String| if superseded_approved_verdict_id.is_some() {
                            crate::gates::tag("G-69", message)
                        } else {
                            message
                        };
                        let requester_id = match verdict_close_owner().filter(|_| is_epic) {
                            Some(owner) => owner,
                            None => self.get_agent_id()?,
                        };
                        let owner_id = self.verification_dispatch_owner(&requester_id)?;
                        let supervisor_direct_recovery = self
                            .open_agent_store()?
                            .get(&requester_id)
                            .is_ok_and(|agent| {
                                agent.role == cas_types::AgentRole::Supervisor && agent.is_alive()
                            });
                        // GH #1930: retain the ordinary no-code close and its
                        // portable proof in the same transaction as its dispatch.
                        // The verdict resumes this request through ordinary gates.
                        let owns_claim = is_assignee && self.open_agent_store()?
                            .get_lease(&req.id)
                            .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?
                            .is_some_and(|lease| lease.agent_id == requester_id);
                        let no_code_close = (!is_epic && !no_delivery_declared && owns_claim
                            && task.execution_note.as_deref() == Some("no-code"))
                            .then_some((&close_snapshot, &task));
                        let dispatch = match request_close_verification_dispatch(
                            &self.cas_root,
                            &req.id,
                            &requester_id,
                            &owner_id,
                            &proof_boundary,
                            supervisor_direct_recovery,
                            (no_delivery_declared || no_code_close.is_some()).then_some((req.reason.as_deref().unwrap_or_default(), close_assignee.as_deref())),
                            renew_expired_task_dispatch.as_deref().map(|id| (id, &close_snapshot, &task)),
                            no_code_close,
                            report_gate.proof_to_record().as_deref(),
                        )? {
                            CloseVerificationDispatch::Requested(dispatch) => dispatch,
                            CloseVerificationDispatch::AlreadyActive(dispatch) => {
                                // Do not adopt this cycle as the requested one,
                                // especially when a genuinely different proof
                                // boundary won the race. Its owner/verifier can
                                // still finish the original verdict unchanged.
                                let conflict = if dispatch.receipt().map_err(|e| Self::error(ErrorCode::INVALID_PARAMS, e))? != proof_boundary.receipt().map_err(|e| Self::error(ErrorCode::INVALID_PARAMS, e))?
                                    || dispatch.repository != proof_boundary.repository
                                {
                                    "This close requested a different proof boundary. The active dispatch was neither reused nor replaced."
                                } else if dispatch.owner_agent_id != owner_id {
                                    "This close requested a different verification owner. The active dispatch was neither reused nor replaced."
                                } else {
                                    "The proof boundary and owner are unchanged; the requester differs."
                                };
                                // A retried close replaces a stopped automatic
                                // verifier once; a claimed dispatch is untouched.
                                let conflict = if !is_epic
                                    && self.daemon.is_some()
                                    && self.emit_premerge_review_handoff(&task, &dispatch)?.is_some()
                                {
                                    format!("{conflict} Cassy's daemon-owned verifier started on this exact dispatch.")
                                } else {
                                    conflict.to_string()
                                };
                                return Ok(Self::tool_error(revalidated(crate::gates::tag("G-68", gate_text::worker_verification_required(
                                    &req.id,
                                    &gate_text::worker_pending_dispatch(
                                        &req.id, &dispatch.id, &dispatch.owner_agent_id,
                                        &dispatch.deadline_at.to_string(), &conflict,
                                    ),
                                )))));
                            }
                        };

                        // cas-8725: a factory worker cannot spawn a verifier,
                        // so this close is parked until the supervisor records
                        // a verdict. Emit the handoff from CAS itself rather
                        // than only printing a message for the worker to
                        // retype: a hand-typed dispatch-id message is free
                        // text, and free text does not wake an idle supervisor
                        // (measured 2026-09-04, notification 24370 — the
                        // handoff sat unread for as long as it blocked the
                        // close). Best-effort: the printed instructions below
                        // remain the fallback, so a queue failure degrades to
                        // today's behaviour instead of losing the close.
                        // GH #1867: the daemon-owned verifier that reviews
                        // merge candidates owns this exact close dispatch too.
                        // A native Task/Agent child shares its parent's MCP
                        // caller and cannot record it, so the supervisor gets
                        // no handoff to staff unless startup fails.
                        let automatic_review = !is_epic
                            && self.daemon.is_some()
                            && self.emit_premerge_review_handoff(&task, &dispatch)?.is_some();
                        let mut dispatch_handoff_queued = false;
                        if is_factory_worker && !automatic_review {
                            match crate::store::open_prompt_queue_store(&self.cas_root) {
                                Ok(prompt_queue) => {
                                    match crate::tools::core::task::lifecycle::supervisor_push::emit_verification_dispatch_handoff(
                                        &self.cas_root,
                                        prompt_queue.as_ref(),
                                        &dispatch.id,
                                        &req.id,
                                        &dispatch.owner_agent_id,
                                        dispatch.deadline_at,
                                        // The post-update record: the close
                                        // above fills in an absent assignee,
                                        // and a handoff that says "worker"
                                        // when CAS knows the name is a worse
                                        // row than one that names it.
                                        close_assignee.as_deref().unwrap_or("worker"),
                                        req.reason.as_deref(),
                                        dispatch
                                            .repository
                                            .as_ref()
                                            .map(|proof| proof.head_commit.as_str()),
                                        superseded_approved_verdict_id.as_deref(),
                                    ) {
                                        Ok(()) => dispatch_handoff_queued = true,
                                        Err(error) => {
                                            tracing::warn!(task_id = %req.id, dispatch_id = %dispatch.id, error = %error, "cas-8725: verification-dispatch handoff not queued");
                                        }
                                    }
                                }
                                Err(error) => {
                                    tracing::warn!(task_id = %req.id, error = %error, "cas-8725: prompt queue unavailable for verification-dispatch handoff");
                                }
                            }
                        }

                        // Keep a pending marker for audit views, without
                        // claiming a check failed. Typed dispatch
                        // state and server-derived authority control new adds.
                        if !had_prior_verification {
                            if let Ok(ver_id) = verification_store.generate_id() {
                                let mut dispatch_row = Verification::new(ver_id, req.id.clone());
                                dispatch_row.verification_type = verification_type;
                                dispatch_row.status = VerificationStatus::Pending;
                                dispatch_row.agent_id = Some(owner_id.clone());
                                dispatch_row.provenance = cas_types::VerificationProvenance::System;
                                dispatch_row.issuer_agent_id = Some(requester_id);
                                dispatch_row.summary = format!(
                                    "Dispatch requested ({}) for task {}. This row will be superseded by the independent verifier's verdict.",
                                    dispatch.id, req.id
                                );
                                if let Err(e) = cas_store::add_system_verification(
                                    &self.cas_root,
                                    &dispatch_row,
                                ) {
                                    tracing::warn!(task_id = %req.id, error = %e, "failed to persist verification dispatch row");
                                }
                            }
                        }

                        let verification_gate = if is_factory_worker {
                            // cas-8aaf: use harness-appropriate coordination tool alias.
                            // Claude workers use mcp__cas__coordination, Codex workers
                            // use mcp__cs__coordination (CAS_FACTORY_WORKER_CLI drives
                            // the selection via worker_coordination_tool()).
                            let coord = format!(
                                "{}coordination",
                                crate::tools::core::guidance::caller_prefix()
                            );
                            // cas-7998: escape the free-text reason so a
                            // quote/newline can't break the quoted
                            // `message="..."` argument below.
                            let close_reason_hint = req
                                .reason
                                .as_deref()
                                .map(|r| {
                                    format!(
                                        " Close reason: {}.",
                                        escape_close_reason_for_quoted_command(r)
                                    )
                                })
                                .unwrap_or_default();
                            // cas-8725: when CAS queued the handoff itself,
                            // say so — a worker told to "forward this" sends a
                            // second, free-text copy that cannot wake anyone
                            // and buries the row that can. The command stays
                            // as the stated fallback for the case where the
                            // enqueue failed or the supervisor stays silent.
                            let bound_head = dispatch
                                .repository
                                .as_ref()
                                .map(|proof| format!(" Bound head: {}.", proof.head_commit))
                                .unwrap_or_default();
                            let superseded_verdict = superseded_approved_verdict_id
                                .as_deref()
                                .map(|id| format!(" Previous approved verdict: {id}."))
                                .unwrap_or_default();
                            gate_text::worker_dispatch_gate(&gate_text::WorkerDispatchGate {
                                task_id: &req.id,
                                dispatch_id: &dispatch.id,
                                owner: &dispatch.owner_agent_id,
                                deadline: &dispatch.deadline_at.to_string(),
                                context: &format!("{bound_head}{superseded_verdict}"),
                                handoff_queued: dispatch_handoff_queued,
                                automatic_review,
                                coord: &coord,
                                close_reason_hint: &close_reason_hint,
                            })
                        } else if automatic_review {
                            format!(
                                "Task {} close is pending verification dispatch {} owned by {} until {}. \
                                     Cassy's daemon-owned verifier is reviewing this exact dispatch; do not spawn another verifier. \
                                     A verdict needing attention notifies the owner.",
                                req.id, dispatch.id, dispatch.owner_agent_id, dispatch.deadline_at,
                            )
                        } else if supervisor_is_assignee {
                            // cas-7998: the supervisor self-verifies in their
                            // own harness, so the direct verification alias
                            // must match the supervisor CLI (mcp__cs__ for a
                            // Codex supervisor, mcp__cas__ for Claude).
                            let sup_ver = format!(
                                "{}verification",
                                crate::tools::core::guidance::supervisor_prefix()
                            );
                            format!(
                                "You implemented this task yourself. Review it and record the verdict directly; \
                                     a native Task/Agent verifier shares your MCP caller and cannot record it:\n\
                                     {sup_ver} action=add task_id={} dispatch_id={} \
                                     status=approved summary=\"Self-verified: <reason>\"",
                                req.id, dispatch.id
                            )
                        } else {
                            let bound_head = dispatch
                                .repository
                                .as_ref()
                                .map(|proof| format!(" Bound head: {}.", proof.head_commit))
                                .unwrap_or_default();
                            format!(
                                "Task {} close is pending verification dispatch {} owned by {} \
                                     until {}.{bound_head}\n\n\
                                     Cassy's daemon-owned verifier did not start for this dispatch \
                                     (epics and daemon-less sessions have none). A native Task/Agent \
                                     verifier shares your MCP caller and cannot record it; use the \
                                     supervisor recovery below.",
                                req.id,
                                dispatch.id,
                                dispatch.owner_agent_id,
                                dispatch.deadline_at,
                            )
                        };
                        let sup_ver = format!(
                            "{}verification",
                            crate::tools::core::guidance::supervisor_prefix()
                        );
                        let supervisor_recovery_hint = format!(
                            "If the bound worker or verifier is unavailable, a registered supervisor can recover without them: {sup_ver} action=add task_id={} dispatch_id={} status=approved summary=\"...\", then the supervisor must retry ordinary task close; never ask the worker to re-close. {}",
                            req.id, dispatch.id, crate::cloud::peer_mailbox::verification_answers::RECOVERY
                        );

                        // cas-90e8: a factory worker gets only the gate line with
                        // its handoff; the verifier brief, recovery hint and close
                        // reason are for the supervisor and verifier, who get them
                        // from the dispatch itself.
                        if is_factory_worker {
                            return Ok(Self::tool_error(revalidated(crate::gates::tag("G-68", gate_text::worker_verification_required(
                                &req.id,
                                &verification_gate,
                            )))));
                        }
                        return Ok(Self::tool_error(revalidated(crate::gates::tag("G-68", format!(
                            "⚠️ VERIFICATION REQUIRED\n\n\
                                Task {} requires verification before closing.\n\n\
                                {}{}\n\n\
                                {}\n\n\
                                {}{}\n\n\
                                {}",
                            req.id,
                            verification_gate,
                            verification_desc,
                            supervisor_recovery_hint,
                            close_reason_section.as_str(),
                            if is_worker_without_subagents {
                                // cas-8aaf: harness-appropriate supervisor verification tool.
                                gate_text::WORKER_CLOSE_OWNERSHIP.to_string()
                            } else {
                                String::new()
                            },
                            if is_worker_without_subagents {
                                // cas-8aaf: harness-appropriate coordination tool.
                                String::new()
                            } else {
                                format!(
                                    "After verification passes, retry {caller_task} action=close id={}.",
                                    req.id
                                )
                            }
                        )))));
                    }
                    Err(_) => {
                        // Verification store error, proceed anyway
                    }
                }
            } else if report_covered {
                return Ok(Self::tool_error(crate::gates::tag("G-68", format!(
                    "⚠️ VERIFICATION REQUIRED\n\nTask {} is a no-code report and the verification store could not be opened. \
                     Cassy does not close it without an approved independent verdict for the current report.",
                    req.id
                ))));
            }
        }

        // Check for worktree that needs merging (only for epics or tasks with worktrees)
        // This check happens AFTER verification passes
        if close_disposition.requires_delivery_gates()
            && let Some(worktree_id) = &task.worktree_id
        {
            let config = self.load_config();

            // Only trigger jail if worktrees are enabled and require_merge_on_epic_close is true
            let should_check_worktree = config
                .worktrees
                .as_ref()
                .map(|wc| wc.enabled && wc.require_merge_on_epic_close)
                .unwrap_or(false);

            if should_check_worktree {
                if let Ok(wt_store) = self.open_worktree_store() {
                    if let Ok(worktree) = wt_store.get(worktree_id) {
                        // Check if worktree still exists, is active, and hasn't been merged
                        // Skip jail if: removed, merged status, or has merged_at timestamp
                        let needs_merge = worktree.removed_at.is_none()
                            && worktree.status == WorktreeStatus::Active
                            && worktree.merged_at.is_none();

                        // gate[G-72 epic-close integrity]: Worktree merge required jail (System-A worktree)
                        if needs_merge {
                            // Set pending_worktree_merge flag to enable worktree jail
                            let agent_id = self.get_agent_id().ok();
                            if let Err(e) = persist_close_flags(task_store.as_ref(), &task, |task| {
                                task.pending_worktree_merge = true;
                                if task.assignee.is_none() {
                                    task.assignee = agent_id.clone();
                                }
                            }) {
                                tracing::warn!(task_id = %req.id, error = %e, "failed to set pending_worktree_merge on task");
                            }

                            return Ok(Self::tool_error(crate::gates::tag("G-72", format!(
                                "⚠️ WORKTREE MERGE REQUIRED\n\n\
                                Task {} has an associated worktree that needs to be merged before closing.\n\n\
                                📍 Worktree: {}\n\
                                🌿 Branch: {}\n\n\
                                🔒 WORKTREE JAIL ACTIVE: other tools are blocked until this worktree is merged.\n\n\
                                To merge and clean up: `{factory} action=worktree_merge id={} task_id={} cleanup=true`. \
                                That call is allowed through the jail. It refuses a dirty worktree; add force=true only \
                                if the uncommitted changes are disposable.\n\n\
                                After the merge completes, retry `{caller_task} action=close id={}`.",
                                req.id,
                                worktree.path.display(),
                                worktree.branch,
                                worktree.branch,
                                req.id,
                                req.id,
                                factory = format!(
                                    "{}factory",
                                    crate::tools::core::guidance::caller_prefix()
                                ),
                            ))));
                        }
                    }
                }
            }
        }

        // cas-895d + cas-bc1b (follow-up): close-gate checks that inspect
        // the worker's worktree are scoped *only* to tasks with an
        // isolated worker worktree (`task.worktree_id` set).
        //
        // Non-isolated tasks (`isolate=false` in spawn_workers) run
        // directly in the main cas-src worktree, which is routinely
        // dirty during an active session: supervisor edits in flight,
        // shared ops editing shared files, or simply unrelated drift.
        // Running either close gate against the main worktree would
        // reject every close in that mode and reintroduce the exact
        // wrong-worktree-scope bug cas-bc1b was filed to fix.
        //
        // `resolve_worker_worktree_path` returns `None` for non-isolated
        // tasks, and both gates below key off that Option to decide
        // whether to fire at all. For non-isolated tasks the close
        // path relies on structural lint and verification (task-verifier) as
        // the quality bar — those gates operate on commits and repository
        // state, not on an envelope supplied by the worker.
        // Supervisor overrides affect only the explicitly documented
        // verification and tmpfs-proof exceptions. Delivery-state gates
        // remain mandatory for every delivered close.
        let bypass_close_gates = !close_disposition.requires_delivery_gates();
        // Explicit work targets opt into a fail-closed executable gate on
        // every close path, independent of review owner/depth/bypass. This
        // keeps normal close aligned with direct update-to-closed: neither
        // may select a process-cwd or merely most-recent worker checkout.
        let declared_hook_evidence = if !close_disposition.requires_delivery_gates()
            || empty_delivery
            || task.execution_note.as_deref() == Some("no-code")
        {
            None
        } else if let Some(note) = ops_only_epic_note.as_deref() {
            close_notes.record(&mut task, note);
            None
        } else if let Some(context) = declared_repo_context.as_ref() {
            match run_declared_pre_close_hook(
                &task,
                context,
                worker_worktree_path.as_deref(),
                published_epic_proof.as_deref().or(req.commit_receipt.as_deref()),
                supervisor_override,
            ) {
                Ok(evidence) => Some(evidence),
                Err(message) => {
                    // Retargeting an unchanged scope cannot repair this gate.
                    // Preserve its real diagnostic for the next administrative
                    // retry using the existing close-rejection activity stream.
                    self.record_close_rejection_activity(&task.id, "PRE-CLOSE HOOK FAILED", &message);
                    return Ok(Self::tool_error(crate::gates::tag("G-41", format!(
                        "⚠️ PRE-CLOSE HOOK FAILED\n\n{message}"
                    ))));
                }
            }
        } else {
            None
        };

        // cas-895d: uncommitted work gate.
        //
        // The pre-cas-895d close path had no backstop checking that the
        // worker's claimed deliverables were actually committed. A
        // worker could complete a task, run tests, hit `task.close`, pass
        // verification, and successfully close — all while leaving the
        // actual edits **uncommitted** in the working tree. When the
        // worker's isolated worktree was later GC'd, the work was lost.
        //
        // The gate runs `git status --porcelain` scoped to the worker's
        // own worktree. Any non-`??` status line counts as uncommitted
        // tracked work — untracked files (`??`) are ignored because
        // they never belonged to the task in the first place.
        //
        // Scope: tasks with a resolved worker worktree only. Non-
        // isolated tasks skip this gate entirely per the comment above.
        //
        // Supervisors can explicitly override this gate with
        // `supervisor_override=true`, while non-supervisors get a hard reject
        // pointing them at the dirty files.
        //
        // Graceful degradation: if the worktree path is not a git repo
        // or git fails, the check silently no-ops. The gate is advisory
        // when git state is unknowable.
        //
        // cas-40c9 (GH #143): the gate now takes a full clean-tree receipt
        // rather than a bare "is the dirty list empty" answer. An empty list
        // used to mean *either* "the tree is clean" or "git could not be
        // consulted", and the close path treated both as a pass. The
        // cas-f102 incident is what that hides: a worker's `Edit` reported
        // REJECTED, the write landed on disk anyway, and the divergence
        // between the reviewed tip and the worker's tree surfaced only
        // because that worker volunteered a `git status`. Dirty still hard-
        // rejects exactly as before; the difference is that an unavailable
        // check, stray untracked paths, and a HEAD that is not the claimed
        // commit are now NAMED on the task instead of silently passed.
        if !bypass_close_gates {
            if let Some(worker_wt) = worker_worktree_path.as_ref() {
                let receipt = clean_tree_receipt(worker_wt);
                let uncommitted = &receipt.tracked_dirty;
                // gate[G-73 park integrity]: Uncommitted work in isolated worktree
                if !uncommitted.is_empty() {
                    let file_list = uncommitted
                        .iter()
                        .map(|u| format!("  {}  {}", u.status, u.path))
                        .collect::<Vec<_>>()
                        .join("\n");
                    return Ok(Self::tool_error(crate::gates::tag("G-73", format!(
                        "⚠️ UNCOMMITTED WORK\n\n\
                        task close rejected: the worker's tree has uncommitted tracked \
                        changes. Closing now would lose the work when the worktree is \
                        cleaned up.\n\n\
                        📂 Checked worktree: {}\n\n\
                        Dirty files:\n{file_list}\n\n\
                        To resolve:\n\
                        1. Review the diff: `git status`\n\
                        2. Stage and commit your changes with a meaningful message.\n\
                        3. Re-run `{tool_prefix}task action=close id={}`.\n\n\
                        Supervisors may override this gate with supervisor_override=true \
                        (logged as a decision note) when the worker is stuck and the \
                        work on disk is genuinely disposable.",
                        worker_wt.display(),
                        req.id,
                        tool_prefix = crate::tools::core::guidance::caller_prefix()
                    ))));
                }
                // Tree is not dirty — but "not dirty" is not automatically
                // "clean and matching". Name whatever the receipt could not
                // vouch for. Non-blocking by design: these are audit facts,
                // not fabrication claims, and turning them into rejections
                // would break every close in a non-git checkout.
                //
                // cas-8aba: classify the receipt before judging it. After a
                // MERGE REQUIRED rejection the correct receipt IS the
                // supervisor's merge commit, which can never equal the
                // worker's HEAD — reporting that as a divergence trained
                // everyone to ignore the guard.
                let provenance = match req.commit_receipt.as_deref() {
                    Some(claimed) => classify_commit_receipt(
                        worker_wt,
                        receipt.head.as_deref(),
                        claimed,
                        &resolved_parent_branch,
                    ),
                    None => ReceiptProvenance::Unknown,
                };
                if let Some(note) = req
                    .commit_receipt
                    .as_deref()
                    .and_then(|claimed| provenance.merge_evidence_note(claimed))
                {
                    close_notes.record(&mut task, &note);
                }
                if let Some(note) = receipt
                    .discrepancy_note_with_provenance(req.commit_receipt.as_deref(), &provenance)
                {
                    close_notes.record(&mut task, &note);
                }
                // cas-49c0: name main-checkout edits that match this delivery.
                if let Some(note) =
                    stray_main_checkout_edit_note(worker_wt, &resolved_parent_branch)
                {
                    close_notes.record(&mut task, &note);
                }
            }
        }

        // cas-e235 + cas-bc1b: additive-only execution_note backstop.
        //
        // If the worker declared `execution_note=additive-only`, reject
        // the close if git sees any modified, deleted, or renamed files
        // in the task's committed history.
        //
        // cas-bc1b: pre-fix, this check ran
        // `git diff --name-status HEAD` inside `self.cas_root.parent()`
        // (the *main* worktree) regardless of whether the task had an
        // attached worker worktree. Two cascading problems:
        //
        // 1. Factory workers commit their work on an isolated branch.
        //    The main worktree's `git status` has **no semantic
        //    relationship** to what the worker did — a stray dirty
        //    `Cargo.lock` in the main repo would fail an
        //    `additive-only` close on a pristine worker branch (the
        //    cas-4333 incident).
        // 2. Workers who do the right thing and commit everything on
        //    their branch produce an empty `git diff HEAD` inside
        //    their own worktree too, because the commits aren't
        //    "uncommitted diff". So the gate wouldn't see violations
        //    even in the correct worktree.
        //
        // Fix (option (a) from the task description): diff the worker
        // branch's committed history against its parent-branch merge
        // base (`git diff <parent>...HEAD` inside the worker's
        // worktree). Commits only — immune to CWD confusion.
        //
        // Non-isolated tasks skip this gate entirely: there's no
        // distinct worker branch to diff against `main`, so the check
        // has nothing to reason about. Earlier iterations fell through
        // to a legacy `git diff HEAD` path on the main worktree — that
        // path has been deleted in this commit because it reintroduced
        // the exact wrong-worktree-scope bug cas-bc1b was filed to fix.
        // gate[G-74 park integrity]: Execution-note diff contracts (additive-only / value-only)
        if close_disposition.requires_delivery_gates()
            && task.execution_note.as_deref() == Some("additive-only")
        {
            if let Some(worker_wt) = worker_worktree_path.as_ref() {
                // cas-7efe: use the single close-time resolver instead of
                // an independent worktree-only lookup that fell back to a
                // bare "main".
                let violations = commit_receipt_window
                    .as_ref()
                    .and_then(|window| {
                        task_attribution::violations(
                            worker_wt,
                            &resolved_parent_branch,
                            window,
                            &|status| matches!(status, 'M' | 'D' | 'R'),
                        )
                    })
                    .unwrap_or_else(|| {
                        check_additive_only_branch_violations(
                            worker_wt,
                            &resolved_parent_branch,
                            task.deliverables.factory_branch_anchor.as_deref(),
                            &task_commit_identity,
                        )
                    });
                if !violations.is_empty() {
                    let file_list = violations
                        .iter()
                        .map(|v| format!("  {} ({})", v.path, v.status))
                        .collect::<Vec<_>>()
                        .join("\n");
                    if supervisor_override {accepted_override_codes.push("G-74");} else {
                    return Ok(Self::tool_error(crate::gates::tag("G-74", format!(
                        "⚠️ ADDITIVE-ONLY VIOLATION\n\n\
                        task close rejected: execution_note=additive-only but diff contains \
                        modifications.\n\n\
                        Modified/deleted/renamed files:\n{file_list}\n\n\
                        Use execution_note=null or test-first to modify existing files."
                    ))));
                    }
                }
            }
        }

        // cas-8ad8: copy and i18n changes legitimately modify existing
        // values, but must not be mislabeled as additive-only. value-only is
        // the complementary constrained posture: committed task changes may
        // modify existing files, but cannot add, delete, copy, or rename a
        // file. It intentionally does *not* bypass review or merge-delivery
        // gates below; unlike an additive-only task, it has a real modified
        // diff for those gates to inspect.
        if close_disposition.requires_delivery_gates()
            && task.execution_note.as_deref() == Some("value-only")
        {
            if let Some(worker_wt) = worker_worktree_path.as_ref() {
                let violations = commit_receipt_window
                    .as_ref()
                    .and_then(|window| {
                        task_attribution::violations(
                            worker_wt,
                            &resolved_parent_branch,
                            window,
                            &|status| status != 'M',
                        )
                    })
                    .unwrap_or_else(|| {
                        check_value_only_branch_violations(
                            worker_wt,
                            &resolved_parent_branch,
                            task.deliverables.factory_branch_anchor.as_deref(),
                            &task_commit_identity,
                        )
                    });
                if !violations.is_empty() {
                    let file_list = violations
                        .iter()
                        .map(|v| format!("  {} ({})", v.path, v.status))
                        .collect::<Vec<_>>()
                        .join("\n");
                    if supervisor_override {accepted_override_codes.push("G-74");} else {
                    return Ok(Self::tool_error(crate::gates::tag("G-74", format!(
                        "⚠️ VALUE-ONLY VIOLATION\n\n\
                        task close rejected: execution_note=value-only permits only \
                        modifications to existing files.\n\n\
                        Added/deleted/copied/renamed files:\n{file_list}\n\n\
                        Use execution_note=additive-only for new-file-only work, or \
                        execution_note=null or test-first for broader changes."
                    ))));
                    }
                }
            }
        }

        // Resolve the effective committed-change signal used by the remaining
        // structural and delivery checks. The multi-persona review envelope is
        // no longer part of the close request or close gate.
        //
        // Delivery-state checks remain mandatory regardless of review
        // ownership or supervisor override. Supervisor overrides are
        // validated near the start of this method and apply only to the
        // documented verification/tmpfs paths.
        // cas-ee2b: resolve the effective "has reviewable changes" signal and
        // the parent branch for worker git operations.
        //
        // For isolated worker worktrees, checking the main repo's working-tree
        // state (`has_reviewable_changes(close_project_root)`) gives the wrong
        // answer: the main repo may have dirty files unrelated to the worker's
        // task (supervisor edits, other in-flight work). This caused false
        // CODE_REVIEW_REQUIRED on research/spike tasks with zero code commits
        // (the cas-cabc incident).
        //
        // Fix (cas-ee2b): for tasks with a resolved isolated worker worktree,
        // use `has_worker_committed_reviewable_changes` which inspects only
        // what the worker committed on their branch (merge-base..HEAD). For
        // non-isolated tasks, fall through to the existing main-repo check —
        // those workers share the main worktree so its state IS the task diff.
        //
        // cas-7efe: reuse the single close-time resolved parent branch
        // (computed once above) for lint / merge-reality / case-3
        // ambiguity, instead of an independent lookup that fell through to
        // a hard-coded `"main"` whenever `task.worktree_id` was unset — the
        // common System-B factory-isolation case (`spawn_workers
        // isolate=true` almost never sets `task.worktree_id`; see
        // `resolve_close_parent_branch`).
        //
        // cas-1932 (GH #62 symptom 2): the shared-checkout branch above read
        // "the checkout is dirty" as "the task wrote code". In the incident a
        // characterization-only spike closed in a main checkout carrying ~64
        // files of prior-factory WIP and was answered with
        // CODE_REVIEW_REQUIRED for changes it never made. Shared closes now
        // route on commits attributable to this task's work cycle; see
        // `shared_checkout_has_reviewable_changes` for the exact fallbacks
        // (code tasks with no no-code declaration, and unknowable git state,
        // keep the previous signal).
        // A supervisor-adopted historical receipt may predate the task floor.
        // The ordinary work-window probe intentionally omits it; the
        // receipt-scoped paths must still trigger review and QA on close.
        let receipt_has_reviewable = delivery_receipt.is_some_and(|receipt| {
            commit_receipt_window.as_ref().is_some_and(|window| {
                task_attribution::paths(
                    worker_worktree_path
                        .as_deref()
                        .unwrap_or(close_project_root.as_path()),
                    &resolved_parent_branch,
                    window,
                    Some(receipt),
                )
                .is_some_and(|paths| paths.iter().any(|path| is_reviewable_path(path)))
            })
        });
        // cas-ba4a: a parked delivery is judged on its anchor alone; the
        // branch-wide probes below would count the worker's next task.
        // GH #1133, #1147, #1151: a no-code task with no commit of its own
        // has no branch history to judge. The worker lane's unclaimed
        // commits belong to other tasks, not to this no-code declaration.
        let no_code_without_own_commits = no_code_task_without_own_commits(
            worker_worktree_path
                .as_deref()
                .unwrap_or(close_project_root.as_path()),
            &task,
            &resolved_parent_branch,
            delivery_receipt,
        );
        let effective_has_reviewable = receipt_has_reviewable
            || task.execution_note.as_deref() == Some("value-only")
            || if parked_head.is_some() || no_code_without_own_commits || empty_delivery {
                false
            } else if let Some(worker_wt) = worker_worktree_path.as_ref() {
                commit_receipt_window
                    .as_ref()
                    .and_then(|window| {
                        has_task_attributable_reviewable_changes(
                            worker_wt,
                            &resolved_parent_branch,
                            window,
                        )
                    })
                    .unwrap_or_else(|| {
                        has_worker_committed_reviewable_changes(worker_wt, &resolved_parent_branch)
                    })
            } else {
                shared_checkout_has_reviewable_changes(SharedCheckoutReviewScope {
                    task_type: task.task_type,
                    execution_note: task.execution_note.as_deref(),
                    attributable_reviewable_changes: commit_receipt_window.as_ref().and_then(
                        |window| {
                            has_task_attributable_reviewable_changes(
                                &close_project_root,
                                &resolved_parent_branch,
                                window,
                            )
                        },
                    ),
                    checkout_has_reviewable_changes: has_reviewable_changes(&close_project_root),
                })
            };

        let mut waived_risk_gate = None;
        let mut accepted_merge_queue_proof = None;
        if close_disposition.requires_delivery_gates() {
            let proof_repo = worker_worktree_path
                .as_deref()
                .unwrap_or(close_project_root.as_path());
            // cas-e9d6: a supervisor's (or Cassy's) close of a merged delivery
            // measures the merged anchor instead of the worker checkout, but
            // the worker's receipts for that exact anchor are keyed by its
            // worktree. Read them there, so both closes judge one evidence set.
            let merged_receipt_repo = (worker_worktree_path.is_none()
                && (supervisor_closing_merged_anchor || supervisor_closing_merged_receipt))
                .then(|| {
                    crate::factory_worker_check::assigned_worker_checkout(&self.cas_root, &task)
                        .ok()
                        .filter(|path| declared_repo_context.as_ref().is_some_and(|context| {
                            validate_pre_close_worktree(path, context, None).is_ok()
                        }))
                        .or_else(|| self.resolve_worker_worktree_path(&task, declared_repo_context.as_ref()).ok().flatten())
                })
                .flatten();
            let receipt_repo = merged_receipt_repo.as_deref().unwrap_or(proof_repo);
            let mut epic_has_recorded_delivery = !task_commit_identity.known_commits.is_empty();
            if task.task_type == TaskType::Epic
                && task.branch.is_none()
                && req.commit_receipt.is_none()
            {
                // The subtree is recursive. Read failures must not classify
                // an unmeasurable code epic as a branchless planning epic.
                let children = task_store.get_subtasks(&task.id).map_err(|error| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!("epic delivery scope: cannot read children of {}: {error}", task.id)),
                    data: None,
                })?;
                for child in &children {
                    epic_has_recorded_delivery |= has_recorded_code_delivery(child);
                    let receipt = cas_store::get_latest_worker_delivery(&self.cas_root, &child.id)
                        .map_err(|error| McpError {
                            code: ErrorCode::INTERNAL_ERROR,
                            message: Cow::from(format!("epic delivery scope: cannot read delivery of {}: {error}", child.id)),
                            data: None,
                        })?;
                    epic_has_recorded_delivery |= receipt.is_some();
                }
            }
            // gate[G-71 epic-close integrity]: Epic delivery tip and epic build basis required
            let delivered_tip = match close_task_delivery_tip(
                recovered_epic.as_ref().unwrap_or(&task),
                proof_repo,
                published_epic_proof.as_deref().or(req.commit_receipt.as_deref()).or(gone_epic_branch_receipt.as_deref()),
                if supervisor_closing_merged_anchor {
                    task.deliverables.factory_branch_anchor.as_deref()
                } else {
                    parked_head.as_deref()
                },
                epic_has_recorded_delivery,
                ops_only_epic_note.is_some(),
            ) {
                Ok(tip) => tip,
                Err(message) => return Ok(Self::tool_error(crate::gates::tag("G-71", message))),
            };
            let epic_assembly_basis = if let Some(proof) = crate::qa_batch::release_close::parent_integration(&self.cas_root, &task.id) {
                Some(proof)
            } else if task.task_type == TaskType::Epic {
                match epic_build_proof_basis(&task, delivered_tip.as_deref(), &epic_ci_deliveries, proof_repo, epic_squash_target.as_deref()) {
                    Ok(basis) => basis,
                    Err(message) => return Ok(Self::tool_error(crate::gates::tag("G-71", message))),
                }
            } else { None };
            let has_delivery_window = task.task_type != TaskType::Epic || delivered_tip.is_some();
            let tip_is_task_delivery = (task.task_type == TaskType::Epic && delivered_tip.is_some())
                || req.commit_receipt.is_some()
                || (supervisor_closing_merged_anchor
                    && task.deliverables.factory_branch_anchor.is_some())
                || parked_head.is_some()
                || worker_worktree_path.is_some();
            // cas-b36b: an epic answers for its own resolved tip even when
            // the supervisor checkout holds an unrelated branch. cas-f0a6:
            // a merged child's anchor similarly replaces the checkout HEAD.
            let attribution_receipt = if task.task_type == TaskType::Epic {
                delivered_tip.as_deref()
            } else {
                req.commit_receipt
                    .as_deref()
                    .or_else(|| {
                        supervisor_closing_merged_anchor
                            .then_some(task.deliverables.factory_branch_anchor.as_deref())
                            .flatten()
                    })
                    .or(parked_head.as_deref())
            };
            let delivered_paths = commit_receipt_window
                .as_ref()
                .filter(|_| has_delivery_window)
                .and_then(|window| {
                    // cas-2d27: no-code ops have external proof, not the
                    // supervisor checkout's unclaimed Rust delivery. Keep
                    // positively identified task commits and every recorded
                    // or explicitly supplied delivery on the ordinary path.
                    if task.execution_note.as_deref() == Some("no-code")
                        && !tip_is_task_delivery
                        && !has_recorded_code_delivery(&task)
                    {
                        return task_attribution::identified_paths(
                            proof_repo,
                            &resolved_parent_branch,
                            window,
                        );
                    }
                    task_attribution::paths(
                        proof_repo,
                        &resolved_parent_branch,
                        window,
                        attribution_receipt,
                    )
                });
            let changed_paths = delivered_paths
                .clone()
                .filter(|paths| !paths.is_empty())
                .unwrap_or_else(|| task.deliverables.files_changed.clone());
            // cas-9c1e: take the baseline from the same delivery ranges that
            // produced `changed_paths` above. The required proof targets are
            // derived from those paths, so deriving the base from anything
            // else lets the two disagree — and `merge-base(HEAD, target)` does
            // exactly that once the supervisor merges the branch before close:
            // it collapses onto the delivery commit, the proof surface becomes
            // empty, and no run can satisfy both checks. Fall back to the
            // merge-base only when the delivery cannot be attributed at all.
            let attributed_delivery_base = commit_receipt_window.as_ref().filter(|_| has_delivery_window).and_then(|window| {
                task_attribution::delivery_base(
                    proof_repo,
                    &resolved_parent_branch,
                    window,
                    attribution_receipt,
                )
            });
            let scoped_proof_base = declared_repo_context.as_ref().filter(|_| has_delivery_window).and_then(|context| {
                attributed_delivery_base
                    .clone()
                    .or_else(|| {
                        if task.task_type == TaskType::Epic {
                            return snapshot_gate_range(
                                proof_repo,
                                &context.target_branch,
                                None,
                                delivered_tip.as_deref(),
                                false,
                                true,
                            )
                            .and_then(|range| range.base);
                        }
                        scoped_proof_base_for_work_target(
                            proof_repo,
                            &context.repo_root,
                            &context.target_branch,
                        )
                    })
            });
            let target_repo = declared_repo_context
                .as_ref()
                .map(|context| context.repo_root.as_path())
                .unwrap_or(close_project_root.as_path());
            let mut scoped_proof_cache = ScopedProofTargetCache::default();
            if let Some(range) = snapshot_gate_range(
                proof_repo,
                &resolved_parent_branch,
                attributed_delivery_base.as_deref(),
                delivered_tip.as_deref(),
                !has_delivery_window || task.execution_note.as_deref() == Some("no-code"),
                tip_is_task_delivery,
            ) && let Some(error) = snapshot_approval::rejection(
                proof_repo,
                range.base.as_deref(),
                range.tip.as_deref(),
                &changed_paths,
                &task.notes,
                &task.id,
                crate::tools::core::guidance::caller_prefix(),
            ) {
                return Ok(Self::tool_error(crate::gates::tag("G-75", error)));
            }
            // cas-3efd: compile-only checks do not replace the
            // supervisor's epic-assembly run. An ASSEMBLY_PROOF on the parent
            // epic whose tested head contains this delivery also stands for a
            // supervisor's close of the child.
            let assembly_proof = parent_epic.as_ref().and_then(|epic| {
                matching_assembly_proof(&epic.notes, proof_repo, delivered_tip.as_deref())
                    .map(|line| (epic.id.clone(), line))
            });
            if let Some(receipt) = delivered_tip.as_deref().and_then(|head| {
                crate::factory_worker_check::passing_receipt(&self.cas_root, receipt_repo, head)
            }) && !task.notes.contains(&receipt)
            {
                let ts = chrono::Utc::now().format("%Y-%m-%d %H:%M");
                task.notes = format!("{}\n\n[{ts}] WORKER CHECK {receipt}", task.notes);
            }
            // cas-289b: receipts from the worker's machine travel on the task row.
            if task.risk.contains(&TaskRisk::BlastRadius) {
                let (uncovered, notice) = uncovered_blast_radius_scope(
                    proof_repo, &changed_paths, &task.proof_targets,
                );
                if !uncovered.is_empty() {
                    close_notes.record(&mut task, &crate::gates::tag("G-61", format!(
                        "Advisory: declared blast-radius scope omits source modules: {}{}",
                        uncovered.join(", "), notice,
                    )));
                }
            }
            let synced_receipts = task.deliverables.test_receipts.clone();
            let passing_tests = delivered_tip.as_deref().map(|head| {
                (head, crate::factory_worker_check::PassingTests::new(&self.cas_root, receipt_repo, head)
                    .with_target(&resolved_parent_branch)
                    .with_synced(&synced_receipts))
            });
            if let Some((_, tests)) = passing_tests.as_ref() {
                for receipt in tests.receipts() {
                    if !task.notes.contains(&receipt) {
                        let ts = chrono::Utc::now().format("%Y-%m-%d %H:%M");
                        task.notes = format!("{}\n\n[{ts}] WORKER TEST {receipt}", task.notes);
                    }
                }
            }
            // cas-2664: CONTRIBUTING says child closes reference the epic's
            // assembly proof instead of carrying scoped or loaded proofs. A
            // supervisor closing an epic child whose delivery is already on
            // the integration branch therefore defers too, even before the
            // ASSEMBLY_PROOF exists; the deferral note names the pending
            // proof. Standalone tasks and undelivered children still owe
            // their own proofs.
            let merged_epic_child = parent_epic.is_some()
                && delivered_tip.as_deref().is_some_and(|tip| {
                    commit_is_merged_into_parent(proof_repo, tip, &resolved_parent_branch)
                });
            // cas-74cb: an epic's own close answers with its assembly when it
            // has one; otherwise its scoped proof stays required.
            let closing_epic = task.task_type == TaskType::Epic;
            // gate[G-80 epic-close as-of]: Build proof / ASSEMBLY_PROOF for the epic tip
            let build_proofs = close_build_proofs(
                is_factory_worker,
                assembly_proof.is_some(),
                merged_epic_child,
                epic_assembly_basis.is_some(),
            );
            let refusal_epic_id = closing_epic.then(|| task.id.clone());
            let epic_refusal = move |message: String| {
                if let Some(epic_id) = refusal_epic_id.as_deref() {
                    let instruction = epic_assembly_proof_instruction(epic_id);
                    crate::gates::tag("G-80", format!("{message}\n\n{instruction}"))
                } else {
                    message
                }
            };
            if build_proofs == BuildProofs::DeferredToAssembly {
                let reference = match (&assembly_proof, parent_epic.as_ref()) {
                    _ if epic_assembly_basis.is_some() => {
                        epic_assembly_basis.clone().unwrap_or_default()
                    }
                    (Some((epic_id, line)), _) => format!("covered by {epic_id}'s {line}"),
                    (None, Some(epic)) => format!(
                        "pending {}'s integration proof (its merge-queue landing on the default branch, or an ASSEMBLY_PROOF of the epic tip)",
                        epic.id
                    ),
                    (None, None) => {
                        "pending the supervisor's assembly build of the integration branch"
                            .to_string()
                    }
                };
                let ts = chrono::Utc::now().format("%Y-%m-%d %H:%M");
                let note = format!(
                    "[{ts}] BUILD PROOF deferred to epic assembly (cas-4cbb): targeted worker receipts complement full-suite proof; {reference}."
                );
                if !task.notes.contains("BUILD PROOF deferred to epic assembly") {
                    task.notes = if task.notes.is_empty() {
                        note
                    } else {
                        format!("{}\n\n{}", task.notes, note)
                    };
                }
                // cas-b4cc: a deferred platform proof would otherwise surface
                // only at the supervisor's close. Record the mismatch now, on
                // the task the supervisor reviews, without touching the risk.
                if let Some(warning) = platform_risk_implausibility(&task, &changed_paths)
                    && !task.notes.contains("PLATFORM RISK LOOKS IMPLAUSIBLE")
                {
                    task.notes = format!("{}\n\n[{ts}] {warning}", task.notes);
                }
            }
            // cas-b38a: the blast-radius scope is derived from the delivered
            // diff. A delivered module whose crate the worker tested at the
            // delivered head is covered without a supervisor scope fix; a
            // crate with no test run still refuses.
            let receipt_scoped_task = match passing_tests.as_ref().and_then(|(head, tests)| {
                receipt_scope::for_tested_packages(
                    proof_repo, &task, &changed_paths, head, &tests.packages(),
                )
            }) {
                Some((judged, note)) => {
                    if !task.notes.contains(&note) {
                        let ts = chrono::Utc::now().format("%Y-%m-%d %H:%M");
                        task.notes = format!("{}\n\n[{ts}] {note}", task.notes);
                    }
                    Some(judged)
                }
                None => None,
            };
            if validate_loaded_proof(&task).is_err() {
                let warning = close_notes.proof_warning(&self.cas_root, &mut task, "G-76", "loaded");
                registry_upkeep_notices.push(warning);
            }
            let gate_task = receipt_scoped_task.as_ref().unwrap_or(&task);
            // cas-fe831: direct-to-default deliveries have no epic assembly.
            // Cassy's post-merge close can read the queue receipt for its
            // recorded landing instead of demanding a second scoped suite.
            let build_proofs = if build_proofs == BuildProofs::Required {
                match merge_queue_proof::verify_for_target(
                    req.reason.as_deref().unwrap_or_default(),
                    proof_repo,
                    delivered_tip.as_deref(),
                    task.deliverables.green_merge_commit.as_deref()
                        .or(task.deliverables.delivery_pr_merge_commit.as_deref())
                        .or(task.deliverables.merge_commit.as_deref()),
                    &resolved_parent_branch,
                ) {
                    Ok(Some(proof)) => {
                        accepted_merge_queue_proof = Some(proof);
                        BuildProofs::ScopedByMergeQueue
                    }
                    Ok(None) | Err(_) => build_proofs,
                }
            } else {
                build_proofs
            };
            let required_platform = if no_code_without_own_commits
                && !effective_has_reviewable
                && changed_paths.is_empty()
                && !has_recorded_code_delivery(&task)
                && task.labels.iter().any(|label| label == "proof-platform:linux")
            {
                "Linux"
            } else {
                "macOS"
            };
            if let Err(message) = validate_risk_close_proofs_with_base_and_target_and_cache(
                gate_task,
                &changed_paths,
                proof_repo,
                target_repo,
                scoped_proof_base.as_deref(),
                delivered_tip.as_deref(),
                build_proofs,
                required_platform,
                &mut scoped_proof_cache,
            ) {
                if crate::gates::codes_in(&message).contains(&"G-79") {
                    let warning = close_notes.proof_warning(&self.cas_root, &mut task, "G-79", "scoped");
                    registry_upkeep_notices.push(warning);
                } else {
                    let measured_gaps = declared_risk_close_gaps(gate_task, &changed_paths, proof_repo, required_platform);
                    if !supervisor_override {
                        return Ok(Self::tool_error(epic_refusal(message)));
                    }
                    for code in crate::gates::codes_in(&message) {
                        match code {
                            "G-61" => accepted_override_codes.push("G-61"),
                            "G-78" => accepted_override_codes.push("G-78"),
                            _ => {},
                        }
                    }
                    let mut without_declared_risk = task.clone();
                    without_declared_risk.risk = vec![TaskRisk::None];
                    if validate_risk_close_proofs_with_base_and_target_and_cache(
                        &without_declared_risk,
                        &changed_paths,
                        proof_repo,
                        target_repo,
                        scoped_proof_base.as_deref(),
                        delivered_tip.as_deref(),
                        build_proofs,
                        required_platform,
                        &mut scoped_proof_cache,
                    ).is_err() {
                        let warning = close_notes.proof_warning(&self.cas_root, &mut task, "G-79", "scoped");
                        registry_upkeep_notices.push(warning);
                    }
                    if !measured_gaps.is_empty() {
                        waived_risk_gate = Some(measured_gaps.join("; "));
                    }
                }
            }
        }

        // `no-code` is an explicit operations/artifact contract, not a broad
        // review bypass. It must retain a portable proof pointer, and any code
        // committed during the task invalidates the declaration loudly.
        if close_disposition.requires_delivery_gates()
            && task.execution_note.as_deref() == Some("no-code")
            && !bypass_close_gates
        {
            if let Err(message) = apply_no_code_close_proof(
                &mut task,
                inline_external_ref.as_deref(),
                effective_has_reviewable,
            ) {
                return Ok(Self::tool_error(message));
            }
        }

        // cas-762e (B2): factory branch merge-reality gate.
        //
        // The cas-95ce gate (earlier in this function) already blocks when
        // factory/<assignee> has >0 stranded commits. But 0 unmerged commits
        // is ambiguous: either (a) the work was merged via PR — correct — or
        // (b) the worker never committed to their factory branch and the
        // commits landed elsewhere (the cas-073f bug). B2 distinguishes the
        // two cases: if the factory branch exists locally, has 0 commits
        // beyond the parent branch, AND was never pushed to origin (no remote
        // tracking ref), the close is refused.
        //
        // Skip conditions mirror the ordinary close gate:
        //   * Epic tasks — not a per-worker task.
        //   * `execution_note = "additive-only"` — no commit expected by spec.
        //   * `bypass_close_gates` — this close disposition has no delivery.
        //   * `!effective_has_reviewable` — zero diff; no commits needed.
        //   * `task.assignee.is_none()` — orphaned task; nothing to check.
        //   * Non-factory caller (`!is_factory_worker`) — supervisors are
        //     exempt because they may close on behalf of a worker.
        if is_factory_worker
            && task.task_type != TaskType::Epic
            && task.execution_note.as_deref() != Some("additive-only")
            && !bypass_close_gates
            && effective_has_reviewable
            && (close_repo_verified || worker_worktree_path.is_some())
        {
            if let Some(assignee) = task.assignee.as_deref() {
                // A local parked ref need not have been published under its
                // preservation name. Actual attributable, nonempty content
                // integrated on the target is stronger proof than origin's
                // tracking ref. Bare ancestry alone still proves nothing.
                let recorded_anchor = anchored_parked_delivery_branch(&close_project_root, &task)
                    .and(task.deliverables.factory_branch_anchor.as_deref());
                let integrated_delivery = req.commit_receipt.as_deref().or(recorded_anchor)
                    .zip(commit_receipt_window.as_ref())
                    .is_some_and(|(receipt, window)| validate_task_commit_receipt(
                        &close_project_root, receipt, &resolved_parent_branch, window,
                    ).is_ok());
                // cas-7efe: single close-time resolver, not a bare "main".
                if !integrated_delivery {
                    // gate[G-81 park integrity]: Merge reality check (zero commits, never pushed)
                    match check_close_merge_reality(
                        &close_project_root,
                        &task,
                        assignee,
                        &resolved_parent_branch,
                    ) {
                        MergeRealityOutcome::Proceed => {}
                        MergeRealityOutcome::Refuse(msg) => {
                            return Ok(Self::tool_error(crate::gates::tag("G-81", msg)));
                        }
                    }
                }
            }
        }

        // cas-ee2b: zero-reviewable-changes closes still need the
        // ambiguity guard, but no review envelope or finding claim is
        // accepted or validated at this boundary.
        if close_disposition.requires_delivery_gates()
            && !effective_has_reviewable
            && !empty_delivery
            && !bypass_close_gates
            && external_verification_receipt.is_none()
            && let Some(worker_wt) = worker_worktree_path.as_ref()
        {
            match check_zero_commit_close(
                worker_wt,
                &resolved_parent_branch,
                &req.id,
                &task.task_type,
                task.execution_note.as_deref(),
                false,
                task.deliverables.factory_branch_anchor.as_deref(),
                req.commit_receipt.as_deref(),
                commit_receipt_window.as_ref(),
            ) {
                ZeroCommitCloseOutcome::AmbiguousCodeTask(msg) => {
                    return Ok(Self::tool_error(msg));
                }
                ZeroCommitCloseOutcome::Proceed => {}
                ZeroCommitCloseOutcome::ProceedWithReceipt(note) => {
                    close_notes.record(&mut task, &note);
                }
            }
        }

        // cas-49f1: zero-hit search-manifest guardrail for investigation
        // (Spike) tasks. Never blocks close — worst case is a loud warning
        // note on the task's audit trail. Computed here (read-only) but
        // applied to `task.notes` after the mutable shadow below, alongside
        // the `depth_light` decision note — the eager clone-persist pattern
        // used by the code-review gate above gets silently overwritten by
        // the final `task_store.update(&task)` write, so a note that must
        // survive close has to land on the same in-memory `task` that write
        // uses.
        let search_manifest_warning = match run_search_manifest_gate(&task, &req) {
            SearchManifestGateOutcome::Proceed => None,
            SearchManifestGateOutcome::AppendWarningNote(note) => Some(note),
        };

        if let Err(message) = crate::qa_batch::ensure_deferred_close(
            &self.cas_root, &task, req.commit_receipt.as_deref(), commit_receipt_window.as_ref(),
        ) {
            if task.task_type != TaskType::Epic {
                close_notes.record(&mut task, &crate::gates::tag("G-83", format!("Advisory: {message}")));
            } else if !supervisor_override {
                return Ok(Self::tool_error(crate::gates::tag("G-83", message)));
            } else {
                accepted_override_codes.push("G-83");
                close_notes.record(&mut task, &format!(
                "[{}] ✅ DECISION supervisor_override waived deferred batch evidence ({message}): {}",
                chrono::Utc::now().format("%Y-%m-%d %H:%M"),
                req.reason.as_deref().unwrap_or_default().trim(),
                ));
            }
        }

        let owner_train = crate::cloud::peer_mailbox::train_parks::owner_train(&self.cas_root, &task)
            .map_err(|error| Self::error(ErrorCode::INVALID_REQUEST, error))?;
        if owner_train.is_some()
            || crate::cloud::peer_mailbox::train_parks::parked(&task).map_err(|e| Self::error(ErrorCode::INVALID_REQUEST,e))?.is_some() {
            let actor_id = match verdict_close_owner() { Some(owner) => owner, None => self.get_agent_id()? };
            let actor = self.open_agent_store()?.get(&actor_id).map_err(|e| Self::error(ErrorCode::INVALID_REQUEST,e.to_string()))?;
            // gate-audit[train_owner_park]: G-113 Worker publication waits for
            // the pinned owner; it cannot turn an artifact-only close into a verdict.
            if actor.role == cas_types::AgentRole::Worker
                && task.task_type != TaskType::Epic
                && owner_train.is_some()
            {
                let mut parking = task.clone();
                // GH #2284: the positively measured no_delivery disposition
                // has no source, even without an execution_note methodology.
                let without_delivery = empty_delivery || no_code_without_own_commits
                    || measured_evidence.as_ref().is_some_and(|measured| measured.paths.is_empty());
                if without_delivery {
                    parking.deliverables.factory_branch_anchor = None;
                    parking.deliverables.historical_factory_branch_anchors.clear();
                    parking.deliverables.parked_branch = None;
                }
                let message = format!("PARKED {}; awaiting the train owner's review.", task.id);
                self.park_task_awaiting_merge(
                    task_store.as_ref(), &parking, &task, &close_snapshot,
                    "TRAIN OWNER REVIEW REQUIRED", &message, None, false, None,
                    req.reason.as_deref(),
                    if without_delivery { ParkSource::NoDelivery } else { ParkSource::Delivery },
                ).map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
                return Ok(Self::success(message));
            }
            crate::cloud::peer_mailbox::train_parks::authorize(&self.cas_root,&task,&actor).map_err(|e| Self::error(ErrorCode::INVALID_REQUEST,e))?;
            crate::cloud::peer_mailbox::train_parks::require_admitted(&self.cas_root,&task).map_err(|e| Self::error(ErrorCode::INVALID_REQUEST,e))?;
        }
        // Proceed with close
        let now = chrono::Utc::now();
        // cas-062d: capture pre-close status for durable lifecycle push identity.
        let old_status_for_lifecycle = task.status;
        task.status = TaskStatus::Closed;
        if published_delivery.is_some() || crate::qa_batch::release_close::parent_review(&self.cas_root, &task.id).is_some() {
            task.pending_verification = false;
        }
        task.deliverables.no_delivery_close_intent = None;
        task.terminal_outcome = Some(close_disposition.terminal_outcome());
        task.closed_at = Some(now);
        task.updated_at = now;
        task.deliverables.pre_close_hook = declared_hook_evidence;
        if let Some(audit) = measured_evidence.as_ref().and_then(|measured| measured.audit.as_deref()) {
            let note = format!("[{}] DECISION: {audit}", now.format("%Y-%m-%d %H:%M"));
            task.notes = if task.notes.is_empty() { note } else { format!("{}\n\n{note}", task.notes) };
        }
        // GH #1151: an earlier park could anchor a no-code task to the
        // worker lane's other-task delivery. Every recorded anchor was shown
        // to be another task's, so none survives as this task's delivery
        // receipt for the epic close guard.
        // cas-b38a: an evidence-only review that measured no commit of the
        // task's own (an operations task whose work was elsewhere) retires
        // the same lane records.
        let evidence_without_own_commits = measured_evidence
            .as_ref()
            .is_some_and(|measured| measured.paths.is_empty());
        if (no_code_without_own_commits || evidence_without_own_commits)
            && close_disposition != TaskCloseDisposition::NegativeResult
        {
            let retired: Vec<String> = task
                .deliverables
                .factory_branch_anchor
                .take()
                .into_iter()
                .chain(std::mem::take(
                    &mut task.deliverables.historical_factory_branch_anchors,
                ))
                .chain(task.deliverables.parked_branch.take())
                .collect();
            // Nothing of the task's own is parked, so no conflict is either.
            task.deliverables.merge_conflicted = false;
            if !retired.is_empty() {
                let note = format!(
                    "[{}] DECISION: {} close retired lane records that are not this task's delivery: {}.",
                    now.format("%Y-%m-%d %H:%M"),
                    if no_code_without_own_commits {
                        "no-code"
                    } else {
                        "evidence-only"
                    },
                    retired.join(", ")
                );
                task.notes = if task.notes.is_empty() {
                    note
                } else {
                    format!("{}\n\n{note}", task.notes)
                };
            }
        }
        task.deliverables.negative_result =
            negative_result_receipt
                .as_ref()
                .map(|receipt| cas_types::NegativeResultEvidence {
                    artifact_path: receipt.artifact_path.clone(),
                    reference: receipt.reference.clone(),
                    rationale: receipt.rationale.clone(),
                    supervisor_id: receipt.supervisor_id.clone(),
                    supervisor_name: receipt.supervisor_name.clone(),
                });
        task.deliverables.evidence_only = evidence_only_receipt.as_ref().zip(measured_evidence.as_ref()).map(|(receipt, measured)| cas_types::EvidenceOnlyEvidence {
            artifact_path: receipt.artifact_path.clone(), reference: receipt.reference.clone(),
            rationale: receipt.rationale.clone(), supervisor_id: receipt.supervisor_id.clone(),
            supervisor_name: receipt.supervisor_name.clone(), commit_sha: measured.tip.clone(),
            base_sha: measured.base.clone(), paths: measured.paths.clone(),
        });
        // cas-eaf8: preserve the task-specific factory anchor after close.
        // The epic close guard needs this durable receipt to distinguish
        // this task's merged work from later, unrelated commits added when
        // the same worker branch is reused for another epic. The task-store
        // update boundary clears the anchor on every Closed -> non-Closed
        // transition before rework starts, preserving cas-cf64's stale-anchor
        // protection even when callers bypass the dedicated reopen action.

        // Capture deliverables on close
        let mut deliverables = task.deliverables.clone();
        if let Some(worktree_id) = &task.worktree_id {
            if let Ok(wt_store) = self.open_worktree_store() {
                if let Ok(worktree) = wt_store.get(worktree_id) {
                    if let Some(commit) = worktree.merge_commit.clone() {
                        deliverables.merge_commit = Some(commit);
                    }
                }
            }
        }
        task.deliverables = deliverables;

        // Explicit exemptions skip the verification gate but MUST still
        // write a durable `Skipped` verification row. Without this row, the
        // exact-task close gate treats the task as unverified on retry.
        //
        // cas-3bd4: the Skipped row now records the *actual* skip reason
        // (from `VerificationSkipReason::audit_reason`) instead of the
        // catch-all "assignee inactive or orphaned task" string.
        if skip_verification && verification_enabled {
            if let Ok(verification_store) = self.open_verification_store() {
                let needs_row = verification_store
                    .get_latest_for_task(&req.id)
                    .map(|v| {
                        !matches!(
                            v,
                            Some(ref r) if r.status == VerificationStatus::Approved
                                || r.status == VerificationStatus::Skipped
                        )
                    })
                    .unwrap_or(true);
                if needs_row {
                    if let Ok(ver_id) = verification_store.generate_id() {
                        let mut row = Verification::skipped(
                            ver_id,
                            req.id.clone(),
                            skip_reason.audit_reason(),
                        );
                        row.verification_type = if task.task_type == TaskType::Epic {
                            VerificationType::Epic
                        } else {
                            VerificationType::Task
                        };
                        row.provenance = cas_types::VerificationProvenance::System;
                        if let Ok(agent_id) = self.get_agent_id() {
                            row.agent_id = Some(agent_id);
                        }
                        if let Err(e) = cas_store::add_system_verification(&self.cas_root, &row) {
                            tracing::warn!(task_id = %req.id, error = %e, "failed to persist verification skip row");
                        }
                    }
                }
            }
        }

        // cas-6538: record an auditable decision note for the light-depth skip
        // BEFORE the close-reason note, so the bypass is permanently visible in
        // the task timeline. Persisted via the single `task_store.update(&task)`
        // below (the final write), which guarantees it survives — unlike the
        // earlier gate clone-persist paths that the final write overwrites.
        if depth_light {
            let timestamp = now.format("%Y-%m-%d %H:%M");
            let decision_note = format!("[{timestamp}] {}", light_skip_decision_note());
            if task.notes.is_empty() {
                task.notes = decision_note;
            } else {
                task.notes = format!("{}\n\n{}", task.notes, decision_note);
            }
        }

        if task.execution_note.as_deref() == Some("no-code") {
            let timestamp = now.format("%Y-%m-%d %H:%M");
            let reference = task.external_ref.as_deref().unwrap_or("<missing>");
            let decision_note = format!(
                "[{timestamp}] DECISION: no-code operations delivery accepted with recorded artifact/proof reference: {reference}"
            );
            if task.notes.is_empty() {
                task.notes = decision_note;
            } else {
                task.notes = format!("{}\n\n{}", task.notes, decision_note);
            }
        }

        if let Some(receipt) = external_verification_receipt.as_ref() {
            let timestamp = now.format("%Y-%m-%d %H:%M");
            let decision_note = format!(
                "[{timestamp}] DECISION: supervisor {} ({}) accepted external production verification receipt {} as zero-commit delivery evidence for factory session {}. Evidence: {}",
                receipt.supervisor_name,
                receipt.supervisor_id,
                receipt.receipt_id,
                receipt.factory_session_id,
                receipt.evidence_reference,
            );
            if task.notes.is_empty() {
                task.notes = decision_note;
            } else {
                task.notes = format!("{}\n\n{}", task.notes, decision_note);
            }
        }

        if supervisor_override {
            let timestamp = now.format("%Y-%m-%d %H:%M");
            let reason = req.reason.as_deref().unwrap_or_default().trim();
            let decision_note = format!(
                "[{timestamp}] DECISION: supervisor_override=true accepted. Reason: {reason}"
            );
            if task.notes.is_empty() {
                task.notes = decision_note;
            } else {
                task.notes = format!("{}\n\n{}", task.notes, decision_note);
            }
            if let Some(measurement) = waived_risk_gate.as_deref() {
                task.notes.push_str(&format!(
                    "\n\n[{timestamp}] DECISION: supervisor waived declared-risk close gate after measuring: {measurement}"
                ));
            }

        }
        if let Some(proof) = accepted_merge_queue_proof.as_deref() {
            let timestamp = now.format("%Y-%m-%d %H:%M");
            task.notes.push_str(&format!(
                "\n\n[{timestamp}] Verified merge-queue scoped proof: {proof}"
            ));
        }

        // cas-6c50: persist the supervisor decision on the same in-memory
        // task as the final close write. The structured deliverables receipt
        // above supports machine checks; this note keeps the exceptional
        // no-merge decision human-readable in the ordinary task timeline.
        if let Some(receipt) = negative_result_receipt.as_ref() {
            let timestamp = now.format("%Y-%m-%d %H:%M");
            let decision_note = format!(
                "[{timestamp}] DECISION: supervisor {} ({}) accepted a measured negative result; the experimental delivery is intentionally not merged. Durable evidence: {}. Closed-unmerged PR/branch: {}. Rationale: {}",
                receipt.supervisor_name,
                receipt.supervisor_id,
                receipt.artifact_path,
                receipt.reference,
                receipt.rationale,
            );
            if task.notes.is_empty() {
                task.notes = decision_note;
            } else {
                task.notes = format!("{}\n\n{}", task.notes, decision_note);
            }
        }

        if let Some(receipt) = task.deliverables.evidence_only.as_ref() {
            task.notes.push_str(&format!(
                "\n\n[{}] DECISION: supervisor {} ({}) accepted successful evidence-only delivery intentionally not merged. Durable evidence: {}. PR/branch: {}. Measured base: {}. Delivery: {}. Paths: {}. Rationale: {}",
                now.format("%Y-%m-%d %H:%M"), receipt.supervisor_name, receipt.supervisor_id,
                receipt.artifact_path, receipt.reference, receipt.base_sha, receipt.commit_sha,
                receipt.paths.join(", "), receipt.rationale));
        }

        // cas-49f1: apply the zero-hit search-manifest warning (computed
        // above, before the mutable shadow) directly to the in-memory task
        // so it survives the final `task_store.update(&task)` write below.
        if let Some(note) = search_manifest_warning {
            if task.notes.is_empty() {
                task.notes = note;
            } else {
                task.notes = format!("{}\n\n{}", task.notes, note);
            }
        }

        if let Some(reason) = &req.reason {
            task.close_reason = Some(reason.clone());
            let close_note = audit::closed_note(now, reason);
            if task.notes.is_empty() {
                task.notes = close_note;
            } else {
                task.notes = format!("{}\n\n{}", task.notes, close_note);
            }
        }

        // cas-eda0: Cassy's post-merge close and the worker's own close may
        // race. Serialize the terminal write per task across processes and
        // re-read under the lock: the loser reports the existing close and
        // writes, relays and notifies nothing.
        #[cfg(any(test, feature = "test-support"))]
        lifecycle_race_hook::fire(&req.id);
        if let Err(message) = crate::qa_batch::release_close::revalidate_parent_children(&self.cas_root, &task.id) {
            return Ok(Self::tool_error(message));
        }
        let _terminal_close_lock = terminal_close_lock(&self.cas_root, &req.id);
        // gate[G-84 close-after-merge integrity]: Final-write compare-and-swap (changed while running)
        let close_refused = |change: &str| {
            let caller = crate::tools::core::guidance::caller_prefix();
            Self::tool_error(crate::gates::tag("G-84", format!(
                "CLOSE REFUSED: task {} changed while this close was running ({change}), for example a supervisor proof_scope_fix or request_changes. Nothing was closed and the newer state was kept. Reload it with `{caller}task action=show id={}`, then retry `{caller}task action=close id={}`.",
                req.id, req.id, req.id
            )))
        };
        let pending_notes = close_notes.pending(&task).to_owned();
        let mut current = task_store.get(&req.id).ok();
        let mut retried_notes = false;
        task.updated_at = loop {
            if let Some(current) = current.as_ref() {
                if current.status == TaskStatus::Closed {
                    return Ok(Self::success(already_closed_message(current)));
                }
                if let Some(change) = concurrent_close_change(&close_snapshot, &task, current) {
                    return Ok(close_refused(change));
                }
                // Keep the stored timeline verbatim, including repeated entries
                // and rewrites. The frozen suffix contains only this request's
                // unpersisted notes, so retrying cannot append them twice.
                task.notes = if pending_notes.is_empty() {
                    current.notes.clone()
                } else if current.notes.is_empty() {
                    pending_notes.clone()
                } else {
                    format!("{}\n\n{pending_notes}", current.notes)
                };
            }
            // cas-ec74: adopt the store-owned stamp for the Closed occurrence.
            // cas-c202: guard against corrections after the final re-read.
            #[cfg(any(test, feature = "test-support"))]
            lifecycle_race_hook::fire_before_cas(&req.id);
            let written = match current.as_ref() {
                // The report proof is rechecked on the write transaction's own
                // connection, so a revocation cannot land after the check.
                Some(current) if report_gate.covered() => task_store.update_if_current_guarded(
                    &task, current,
                    &|conn: &rusqlite::Connection| report_gate
                        .recheck(conn, &close_snapshot, &task, current)
                        .map_err(|change| change.to_string()),
                ),
                Some(current) => task_store.update_if_current(&task, current),
                None if report_gate.approval().is_some() => {
                    return Ok(close_refused("its stored row could not be read"));
                }
                None => task_store.update(&task),
            };
            match written {
                Ok(stamp) => break stamp,
                Err(cas_store::StoreError::WriteGuardRefused(change)) => {
                    return Ok(close_refused(change.as_str()));
                }
                Err(cas_store::StoreError::Other(_)) if current.is_some() => {
                    let latest = task_store.get(&req.id).ok();
                    if let Some(latest) = latest.as_ref() {
                        if latest.status == TaskStatus::Closed {
                            return Ok(Self::success(already_closed_message(latest)));
                        }
                        if let Some(change) = concurrent_close_change(&close_snapshot, &task, latest) {
                            return Ok(close_refused(change));
                        }
                        if !retried_notes && only_notes_changed(current.as_ref().unwrap(), latest) {
                            retried_notes = true;
                            current = Some(latest.clone());
                            continue;
                        }
                    }
                    return Ok(close_refused("it was updated during the final write"));
                }
                Err(e) => {
                    return Err(McpError {
                        code: ErrorCode::INTERNAL_ERROR,
                        message: Cow::from(format!("Failed to update: {e}")),
                        data: None,
                    });
                }
            }
        };
        drop(_terminal_close_lock);
        // cas-b1dd: the Closed write is this request's terminal mutation.
        // Everything below is post-commit work (indexing, reminders, the
        // lifecycle outbox, dependents, leases); the dispatch may answer
        // the caller while it finishes.
        drop(_phase);
        crate::tools::service::mutation_receipt::task_disposition_committed(
            &req.id, &format!("task `{}` closed", req.id),
        );
        crate::fixy::after_task_change(&self.cas_root, &req.id);

        let epic_override_note_pending = deferred_epic_override_note.is_some();
        if let Some(note) = deferred_epic_override_note {
            append_close_decision_note_detached(task_store.clone(), task.id.clone(), note);
        }

        // Artifacts are validated under this task's configured durable root
        // before they can become receipt evidence. Index every supported text
        // artifact at the same close boundary; a search failure must never
        // roll back a completed task close, and `system reindex` can recover it.
        let artifact_config = crate::config::Config::load(&self.cas_root).ok();
        let configured_artifacts_root = artifact_config
            .as_ref()
            .and_then(|config| config.factory().artifacts_root);
        let artifacts_root = crate::config::project_factory_artifacts_root(
            &self.cas_root, &crate::config::resolved_factory_artifacts_root(configured_artifacts_root.as_deref()));
        let artifacts =
            crate::hybrid_search::artifacts::discover_task_artifacts(&artifacts_root, &task.id);
        if let Ok(search) = self.open_search_index()
            && let Err(error) = search.index_artifacts(&artifacts)
        {
            tracing::warn!(task_id = %task.id, error = %error, "close-time artifact indexing failed");
        }

        // GH #276: reminders armed while working a task carry frozen context.
        // Once the task closes, default reminders must not wake a successor
        // with obsolete draft IDs or decisions. `cross_session` is the explicit
        // opt-in to retain a reminder across this boundary; retained deliveries
        // are stamped at fire time with this task's current status and age.
        match crate::store::open_reminder_store(&self.cas_root) {
            Ok(store) => match store.cancel_pending_for_task(&req.id) {
                Ok(cancelled) if cancelled > 0 => tracing::info!(
                    task_id = %req.id,
                    cancelled,
                    "quarantined task-scoped reminders on task close"
                ),
                Ok(_) => {}
                Err(error) => tracing::error!(
                    task_id = %req.id,
                    error = %error,
                    "task closed but reminder quarantine failed"
                ),
            },
            Err(error) => tracing::error!(
                task_id = %req.id,
                error = %error,
                "task closed but reminder store could not open for quarantine"
            ),
        }

        // cas-062d / cas-17e4: durable Closed outbox push after successful close.
        {
            let actor = self
                .get_agent_id()
                .ok()
                .and_then(|id| {
                    self.open_agent_store()
                        .ok()
                        .and_then(|s| s.get(&id).ok())
                        .map(|a| a.name)
                })
                .unwrap_or_else(|| "unknown".into());
            let occurrence = super::super::supervisor_push::occurrence_from_updated_at(task.updated_at);
            if let Err(e) = self.push_task_lifecycle(
                &req.id,
                &task.title,
                old_status_for_lifecycle,
                TaskStatus::Closed,
                &actor,
                req.reason.as_deref(),
                super::super::supervisor_push::LifecycleTransition::Closed,
                &occurrence,
            ) {
                let key = super::super::supervisor_push::transition_key(
                    &req.id,
                    old_status_for_lifecycle,
                    TaskStatus::Closed,
                    std::env::var("CAS_FACTORY_SESSION").ok().as_deref(),
                    super::super::supervisor_push::LifecycleTransition::Closed,
                    &occurrence,
                );
                // gate[G-85 close-after-merge integrity]: Closed lifecycle outbox push failure
                return Err(Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    crate::gates::tag("G-85", super::super::supervisor_push::lifecycle_push_failure_message(
                        &req.id,
                        TaskStatus::Closed,
                        super::super::supervisor_push::LifecycleTransition::Closed,
                        &key,
                        &e,
                    )),
                ));
            }

            crate::quality_ledger::task_closed(
                &self.cas_root,
                &req.id,
                Some(&actor),
                req.supervisor_override.unwrap_or(false),
                req.reason.as_deref(),
            );

            let _ = crate::config::operator_policy::append_factory_session_event(
                &self.cas_root,
                "task_closed",
                &[
                    ("task_id", &req.id),
                    ("title", &task.title),
                    ("actor", &actor),
                    ("reason", req.reason.as_deref().unwrap_or("")),
                ],
            );
        }

        // Auto-unblock tasks that were blocked solely by this task.
        // This keeps dependency state and task status synchronized.
        let mut auto_unblocked_tasks: Vec<String> = Vec::new();
        let mut held_blocked_tasks: Vec<String> = Vec::new();
        if let Ok(dependents) = task_store.get_dependents(&req.id) {
            for dep in dependents
                .iter()
                .filter(|dep| dep.dep_type == DependencyType::Blocks)
            {
                if let Ok(mut dependent_task) = task_store.get(&dep.from_id) {
                    if dependent_task.status != TaskStatus::Blocked {
                        continue;
                    }
                    let local_blockers_cleared = task_store
                        .get_blockers(&dependent_task.id)
                        .map(|blockers| blockers.is_empty())
                        .unwrap_or(false);
                    // A task may be locally clear but still wait on an
                    // unresolved cloud-owned dependency. Never auto-unblock
                    // until both blocker domains agree; a storage failure is
                    // fail-closed here.
                    let external_blockers_cleared =
                        cas_store::ExternalTaskDependencyStore::open(&self.cas_root)
                            .and_then(|store| store.list_blocking_for_task(&dependent_task.id))
                            .map(|blockers| blockers.is_empty())
                            .unwrap_or(false);
                    if !(local_blockers_cleared && external_blockers_cleared) {
                        continue;
                    }
                    let hold = match super::super::super::block_hold::read(
                        task_store.as_ref(),
                        &dependent_task.id,
                    ) {
                        Ok(hold) => hold,
                        Err(error) => {
                            tracing::warn!(
                                task_id = %dependent_task.id,
                                error = %error,
                                "dependency blockers closed but structured hold state could not be read"
                            );
                            held_blocked_tasks.push(format!(
                                "{} — structured hold state could not be read",
                                dependent_task.id
                            ));
                            continue;
                        }
                    };
                    if let Some(hold) = hold {
                        let task_id = dependent_task.id.clone();
                        super::super::super::block_hold::record_auto_unblock_skipped(
                            &mut dependent_task,
                            &hold.reason,
                        );
                        if let Err(error) = task_store.update(&dependent_task) {
                            tracing::warn!(
                                task_id = %task_id,
                                error = %error,
                                "dependency blockers closed but the auto-unblock audit note could not be persisted"
                            );
                        }
                        held_blocked_tasks.push(format!("{task_id} — {}", hold.reason));
                        continue;
                    }
                    dependent_task.status = TaskStatus::Open;
                    dependent_task.updated_at = chrono::Utc::now();
                    let timestamp = dependent_task.updated_at.format("%Y-%m-%d %H:%M");
                    let unblock_note = format!(
                        "[{}] Auto-unblocked: all blockers closed (latest: {}).",
                        timestamp, req.id
                    );
                    if dependent_task.notes.is_empty() {
                        dependent_task.notes = unblock_note;
                    } else {
                        dependent_task.notes =
                            format!("{}\n\n{}", dependent_task.notes, unblock_note);
                    }
                    if let Ok(persisted_at) = task_store.update(&dependent_task) {
                        let dep_id = dependent_task.id.clone();
                        let occurrence =
                            super::super::supervisor_push::occurrence_from_updated_at(persisted_at);
                        // GH #673: an auto-unblock wakes the idle PTY worker, whose
                        // message delivery is the turn trigger.
                        match super::super::supervisor_push::queue_auto_unblock_worker_wake(
                            &self.cas_root,
                            &dependent_task,
                            &req.id,
                            &occurrence,
                        ) {
                            Ok(super::super::supervisor_push::AutoUnblockWakeResult::Queued {
                                worker_name,
                                prompt_id,
                                ..
                            }) => tracing::info!(
                                task_id = %dep_id,
                                worker = %worker_name,
                                prompt_id,
                                blocker = %req.id,
                                "cas-673: queued synthetic auto-unblock wake for worker"
                            ),
                            Ok(super::super::supervisor_push::AutoUnblockWakeResult::Skipped {
                                reason,
                            }) => tracing::debug!(
                                task_id = %dep_id,
                                blocker = %req.id,
                                %reason,
                                "cas-673: skipped synthetic auto-unblock wake"
                            ),
                            Err(error) => tracing::warn!(
                                task_id = %dep_id,
                                blocker = %req.id,
                                %error,
                                "cas-673: synthetic auto-unblock wake failed after auto-unblock"
                            ),
                        }
                        auto_unblocked_tasks.push(dep_id);
                    }
                }
            }
        }

        // Track epic completion with subtask count and duration
        if task.task_type == TaskType::Epic {
            let subtasks = task_store.get_subtasks(&req.id).unwrap_or_default();
            let duration_mins = task
                .closed_at
                .zip(Some(task.created_at))
                .map(|(closed, created)| (closed - created).num_minutes().max(0) as u64)
                .unwrap_or(0);
            crate::telemetry::track_epic_completed(subtasks.len(), duration_mins);
        }

        // Release any lease on this task (regardless of who owns it)
        let lease_msg = if let Ok(agent_store) = self.open_agent_store() {
            match agent_store.release_lease_for_task(&req.id, "Task closed") {
                Ok(true) => " (lease released)",
                Ok(false) => "",
                Err(_) => "",
            }
        } else {
            ""
        };
        // cas-5f28: a closed task's Cassy Cloud claim is released too
        // (cas-978d: off the caller).
        crate::cloud::peer_claims::release_task_claim_in_background(&self.cas_root, &req.id);
        // cas-8dbe: so are the file leases taken for it while editing.
        crate::cloud::file_leases::release_for_task(&self.cas_root, &req.id);

        self.retire_delivered_worker_cache(&task);

        crate::factory_review_scratch::reclaim_task_targets(&self.cas_root, &req.id).await;

        // Report the exemption actually applied, separately from implementer state.
        let verification_note = if skip_verification {
            skip_reason.response_suffix(verification_enabled)
        } else if !verification_enabled {
            String::new()
        } else if depth_light {
            " (verification not required — light-depth policy)".into()
        } else if tier_skips_verifier {
            " (verification not required — measured Tier 0 docs/tests delivery)".into()
        } else if rapid_unsampled {
            " (verification deferred — recorded rapid-response sampling policy)".into()
        } else if shipped_timeout_waiver.is_some() {
            " (verification waived — recorded shipped-timeout recovery)".into()
        } else {
            VerificationSkipReason::None.response_suffix(verification_enabled)
        };
        let verification_note = format!("{verification_note}{}", assignee_state.assignee_suffix());

        // Note about worktree status (merge already handled by worktree-merger agent)
        let worktree_msg = if let Some(worktree_id) = &task.worktree_id {
            if let Ok(wt_store) = self.open_worktree_store() {
                if let Ok(worktree) = wt_store.get(worktree_id) {
                    if worktree.removed_at.is_some() {
                        // A removal timestamp is historical state, not proof of a merge.
                        format!("\n🌳 Worktree removal recorded (branch: {}; recorded status: {})", worktree.branch, worktree.status)
                    } else {
                        // No removal timestamp does not prove the path still exists.
                        format!("\n⚠️ Worktree removal not recorded (path: {})", worktree.path.display())
                    }
                } else {
                    String::new()
                }
            } else {
                String::new()
            }
        } else {
            String::new()
        };

        // Check if this task is a subtask of an epic, and if all siblings are now closed
        let epic_close_msg = {
            // Get dependencies of this task to find its parent
            let deps = task_store.get_dependencies(&req.id).unwrap_or_default();
            let parent_dep = deps
                .iter()
                .find(|d| d.dep_type == cas_types::DependencyType::ParentChild);

            if let Some(dep) = parent_dep {
                // Get the parent task
                if let Ok(parent) = task_store.get(&dep.to_id) {
                    // Check if parent is an Epic
                    if parent.task_type == cas_types::TaskType::Epic
                        && parent.status != TaskStatus::Closed
                    {
                        // Get all subtasks of this epic
                        let subtasks = task_store.get_subtasks(&parent.id).unwrap_or_default();

                        // Check if all subtasks are now closed
                        let all_closed = subtasks.iter().all(Task::is_terminal);

                        if all_closed && !subtasks.is_empty() {
                            // In factory mode, workers shouldn't close epics - supervisor handles that
                            let is_factory_worker = std::env::var("CAS_AGENT_ROLE")
                                .map(|r| r.to_lowercase() == "worker")
                                .unwrap_or(false);

                            if is_factory_worker && !crate::release_reconcile::active() {
                                // Send real notification to supervisor via daemon event
                                if let Ok(agent_id) = self.get_agent_id() {
                                    let event = crate::socket::DaemonEvent::WorkerActivity {
                                        session_id: agent_id,
                                        event_type: "epic_subtasks_complete".to_string(),
                                        description: format!(
                                            "All subtasks of epic '{}' ({}) are complete — ready to close",
                                            parent.title, parent.id
                                        ),
                                        entity_id: Some(parent.id.clone()),
                                    };
                                    let _ = crate::socket::send_event(&self.cas_root, &event);
                                }

                                format!(
                                    "\n\n🎉 All subtasks of epic '{}' ({}) are now complete!\n\
                                     → The supervisor has been notified to close the epic.",
                                    parent.title, parent.id
                                )
                            } else {
                                format!(
                                    "\n\n🎉 All subtasks of epic '{}' ({}) are now complete!\n\
                                     → Consider closing the epic with: {tool_prefix}task action=close id={}",
                                    parent.title,
                                    parent.id,
                                    parent.id,
                                    tool_prefix =
                                        crate::tools::core::guidance::caller_prefix()
                                )
                            }
                        } else {
                            String::new()
                        }
                    } else {
                        String::new()
                    }
                } else {
                    String::new()
                }
            } else {
                String::new()
            }
        };

        // Check if commit nudge is enabled
        let commit_nudge = self.load_config().tasks().commit_nudge_on_close;
        let commit_nudge_msg =
            if commit_nudge && worktree_msg.is_empty() && epic_close_msg.is_empty() {
                "\n\n💡 Consider committing your changes for this completed task."
            } else {
                ""
            };

        let mut auto_unblock_msg = if auto_unblocked_tasks.is_empty() {
            String::new()
        } else {
            format!(
                "\n\n🔓 Auto-unblocked task(s): {}",
                auto_unblocked_tasks.join(", ")
            )
        };
        if !held_blocked_tasks.is_empty() {
            auto_unblock_msg.push_str(&format!(
                "\n\n⏸ Kept blocked after dependency closure: {}",
                held_blocked_tasks.join("; ")
            ));
        }

        let diff_stat_msg = if let Some(worker_wt) = worker_worktree_path.as_ref() {
            render_close_diff_stat(
                worker_wt,
                &resolved_parent_branch,
                commit_receipt_window.as_ref(),
                delivery_receipt.or(branch_head.as_deref()),
            )
        } else {
            String::new()
        };

        let mut receipt = format_close_success_message(
            &req.id,
            &task.title,
            &verification_note,
            lease_msg,
            &worktree_msg,
            &diff_stat_msg,
            &epic_close_msg,
            commit_nudge_msg,
            &auto_unblock_msg,
        );
        if epic_override_note_pending {
            receipt.push_str(
                "\n\nReceipt: epic close committed. The full stranded-branch override narrative is queued as a durable decision note.",
            );
        }
        if task.task_type == TaskType::Epic {
            let summary = registry_upkeep::epic_escape_summary(task_store.as_ref(), &task);
            append_close_decision_note(task_store.as_ref(), &mut task, &summary);
            receipt.push_str(&format!("\n\n{summary}"));
        }
        receipt.push_str(&epic_issue_warning);
        if !spec_acceptance_warning.is_empty() {
            receipt.push_str(&format!("\n\n{spec_acceptance_warning}"));
        }
        let routine_close = task.task_type != TaskType::Epic
            && auto_unblocked_tasks.is_empty()
            && held_blocked_tasks.is_empty()
            && epic_close_msg.is_empty()
            && epic_issue_warning.is_empty();
        if routine_close {
            let delivery = task
                .deliverables
                .merge_commit
                .as_deref()
                .or(delivery_receipt)
                .unwrap_or("none");
            let mut summary = format!(
                "Closed task: {}; delivery {delivery}; target {resolved_parent_branch}; next: none.",
                task.id,
            );
            for note in [verification_note.trim(), worktree_msg.trim()] {
                if !note.is_empty() {
                    summary.push('\n');
                    summary.push_str(note);
                }
            }
            if let Ok(compact) = gate_text::compact_receipt(
                &self.cas_root,
                configured_artifacts_root.as_deref(),
                &task.id,
                "close",
                &summary,
                &format!("{receipt}\n\n{}", registry_upkeep_notices.join("\n")),
            ) {
                receipt = compact;
            }
        } else {
            receipt = gate_text::upkeep_receipt(&self.cas_root,
                configured_artifacts_root.as_deref(), &task.id, "close", receipt, &registry_upkeep_notices);
        }
        if epic_override_note_pending { accepted_override_codes.push("G-125"); }
        Ok(finalize_receipt(
            receipt, accepted_override_codes, &close_notes, &registry_upkeep_notices,
        ))
    }
}
