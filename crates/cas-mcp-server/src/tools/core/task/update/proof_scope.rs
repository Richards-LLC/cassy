use super::super::{audit, lifecycle, repo_context};
use super::{
    branch_update_work_target, refresh_epic_lane_binding, set_execution_state_patch_field,
    update_result,
};
use crate::tools::core::imports::*;

fn last_recorded_close_blocker(cas_root: &std::path::Path, task_id: &str) -> Option<String> {
    let events = crate::store::open_event_store(cas_root).ok()?
        .list_by_type(cas_types::EventType::WorkerVerificationBlocked, 512).ok()?;
    for event in events {
        let Some(metadata) = event.metadata.as_ref() else { continue };
        if metadata.get("task_id").and_then(|v| v.as_str()) != Some(task_id)
            || metadata.get("close_rejected").and_then(|v| v.as_bool()) != Some(true)
        {
            continue;
        }
        let reason = metadata.get("reason").and_then(|v| v.as_str()).unwrap_or("close gate");
        let message = metadata.get("message").and_then(|v| v.as_str()).unwrap_or("");
        return Some(format!("Last recorded close blocker: {}: {}",
            truncate_str(reason, 128), truncate_str(message, 1024)));
    }
    None
}

impl CasCore {
    pub(super) fn correct_update_proof_scope(
        &self,
        task_store: &dyn cas_store::TaskStore,
        mut task: Task,
        req: &TaskUpdateRequest,
        target_repo: Option<&str>,
        target_branch: Option<&str>,
        proof_scope_fix_reason: Option<&str>,
        effective_proof_targets: Vec<String>,
        effective_risk: Vec<cas_types::TaskRisk>,
        state_patch_present: bool,
        execution_state_patch: &mut Option<serde_json::Value>,
    ) -> Result<CallToolResult, McpError> {
        // An older target clear reopened the task but left its source bound.
        // Only that reviewed no-code state may repeat the clear to repair it.
        let artifact_scope_repair = target_repo.is_some_and(|repo| repo.trim().is_empty())
            && task.execution_note.as_deref() == Some("no-code")
            && task.deliverables.work_target.is_none()
            && task.deliverables.work_target_cleared
            && task.deliverables.has_recorded_delivery();
        let original_updated_at = task.updated_at;
        let reason = proof_scope_fix_reason.map(str::trim).unwrap_or_default();
        if reason.is_empty() {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(
                    "PROOF-SCOPE FIX REJECTED: proof_scope_fix=true requires a non-empty reason for the decision audit trail."
                        .to_string(),
                ),
                data: None,
            });
        }
        if let Some(refusal) = crate::cloud::crown::lead_only_refusal(
            &self.cas_root,
            self.get_agent_id().ok().as_deref(),
            "proof_scope_fix",
        ) {
            return Err(Self::error(ErrorCode::INVALID_PARAMS, refusal));
        }
        let proof_targets_fix = req.proof_targets.is_some();
        let risk_fix = req.risk.is_some();
        let methodology_fix = req.execution_note.is_some();
        let corrected_methodology = req.execution_note.as_deref()
            .map(|raw| crate::tools::types::validate_execution_note(Some(raw)))
            .transpose().map_err(|message| McpError {
                code: ErrorCode::INVALID_PARAMS, message: Cow::from(message), data: None,
            })?;
        if target_repo.is_none() && target_branch.is_none() && !proof_targets_fix && !risk_fix && !methodology_fix {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(
                    "PROOF-SCOPE FIX REJECTED: supply target_repo/target_branch, widened proof_targets, corrected risk, or execution_note to repair the delivery scope."
                        .to_string(),
                ),
                data: None,
            });
        }
        let correction_kinds = proof_targets_fix as u8
            + risk_fix as u8
            + methodology_fix as u8
            + (target_repo.is_some() || target_branch.is_some()) as u8;
        if correction_kinds > 1 {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(
                    "PROOF-SCOPE FIX REJECTED: change only one of proof_targets, risk, execution_note, or the work target in one correction."
                        .to_string(),
                ),
                data: None,
            });
        }
        if proof_targets_fix {
            let widened = &effective_proof_targets;
            let existing = cas_types::normalize_proof_targets(&task.proof_targets);
            let preserves_existing = existing
                .iter()
                .all(|target| widened.iter().any(|candidate| candidate == target));
            if widened.len() <= existing.len() || !preserves_existing {
                return Err(McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(
                        "PROOF-SCOPE FIX REJECTED: proof_targets must strictly widen the existing declaration while preserving every existing target."
                            .to_string(),
                    ),
                    data: None,
                });
            }
        }
        if risk_fix && effective_risk == task.risk {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from("PROOF-SCOPE FIX REJECTED: corrected risk is unchanged."),
                data: None,
            });
        }
        if methodology_fix && corrected_methodology.as_ref() == Some(&task.execution_note) {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from("PROOF-SCOPE FIX REJECTED: execution methodology is unchanged."), data: None,
            });
        }
        let paired_no_code_proof = methodology_fix
            && corrected_methodology.as_ref().and_then(|note| note.as_deref()) == Some("no-code");
        if paired_no_code_proof {
            let reference = req.external_ref.as_deref().or(task.external_ref.as_deref());
            let reference = reference.map(str::trim).filter(|value| !value.is_empty())
                .ok_or_else(|| McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from("PROOF-SCOPE FIX REJECTED: execution_note=no-code requires a portable external_ref."), data: None,
                })?;
            if let Some(reason) = lifecycle::close_ops::delivery_audit_text_rejection(reference) {
                return Err(McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(format!("PROOF-SCOPE FIX REJECTED: external_ref {reason}.")), data: None,
                });
            }
        }
        let unrelated = [
            ("title", req.title.is_some()),
            ("notes", req.notes.is_some()),
            ("priority", req.priority.is_some()),
            ("labels", req.labels.is_some()),
            ("blocked_by", req.blocked_by.is_some()),
            ("description", req.description.is_some()),
            ("design", req.design.is_some()),
            ("acceptance_criteria", req.acceptance_criteria.is_some()),
            ("demo_statement", req.demo_statement.is_some()),
            (
                "proof_targets",
                req.proof_targets.is_some() && !proof_targets_fix,
            ),
            ("door", req.door.is_some()),
            ("external_ref", req.external_ref.is_some() && !paired_no_code_proof),
            ("assignee", req.assignee.is_some()),
            ("review_dispatch_id", req.review_dispatch_id.is_some()),
            ("status", req.status.is_some()),
            ("epic", req.epic.is_some()),
            (
                "epic_verification_owner",
                req.epic_verification_owner.is_some(),
            ),
            ("origin_project", req.origin_project.is_some()),
            ("depth", req.depth.is_some()),
            ("state_patch", state_patch_present),
        ]
        .into_iter()
        .filter_map(|(name, supplied)| supplied.then_some(name))
        .collect::<Vec<_>>();
        if !unrelated.is_empty() {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(format!(
                    "PROOF-SCOPE FIX REJECTED: this administrative path may change only the work target, proof_targets, risk, or execution_note (with portable external_ref for no-code); unrelated field(s) supplied: {}.",
                    unrelated.join(", ")
                )),
                data: None,
            });
        }
        if !matches!(task.status, TaskStatus::AwaitingMerge | TaskStatus::InProgress | TaskStatus::Blocked)
            && !(artifact_scope_repair && task.status == TaskStatus::Open)
        {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(format!(
                    "PROOF-SCOPE FIX REJECTED: task {} is {} rather than awaiting_merge, in_progress, or blocked; this path repairs only an active delivery proof cycle.",
                    task.id, task.status
                )),
                data: None,
            });
        }
        let supervisor = self.resolve_live_supervisor_authority().map_err(|_| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(
                "PROOF-SCOPE FIX REJECTED: only a live registered supervisor may invalidate a parked delivery proof."
                    .to_string(),
            ),
            data: None,
        })?;
        // request_changes clears the active anchor but preserves this
        // task's declined delivery identity. A scope repair may observe
        // that already-merged work; close still checks any new delivery.
        let parked_anchor = task.deliverables.factory_branch_anchor.clone()
            .or_else(|| task.deliverables.historical_factory_branch_anchors.last().cloned());

        // cas-d6eb: a widening that only adds crate-qualified modules the
        // worker's test receipts at the parked delivery already cover
        // changes nothing the close gate accepts, so it keeps the
        // reviewed proof cycle instead of reopening the task.
        if proof_targets_fix
            && let Some(anchor) = parked_anchor.as_deref()
            && let Some(context) = task.deliverables.work_target.as_ref()
                .and_then(|target| repo_context::resolve_repo_context(&self.cas_root, target).ok())
        {
            let existing = cas_types::normalize_proof_targets(&task.proof_targets);
            let added: Vec<String> = effective_proof_targets.iter()
                .filter(|target| !existing.contains(target)).cloned().collect();
            let repo = self.resolve_worker_worktree_path(&task, Some(&context)).ok().flatten()
                .unwrap_or_else(|| context.repo_root.clone());
            if let Some(packages) = lifecycle::close_ops::receipts_cover_targets(
                &self.cas_root, &repo, anchor, &added,
            ) {
                task.proof_targets = effective_proof_targets.clone();
                task.updated_at = chrono::Utc::now();
                let note = format!(
                    "[{}] DECISION: proof targets widened by supervisor {} ({}): {} Added {} are covered by passing worker test receipts at {} for {}, so the reviewed proof cycle is kept (cas-d6eb).",
                    task.updated_at.format("%Y-%m-%d %H:%M"),
                    supervisor.name, supervisor.id, reason, added.join(", "), anchor, packages.join(", "),
                );
                task.notes = if task.notes.is_empty() { note } else { format!("{}\n\n{}", task.notes, note) };
                task.updated_at = task_store.update(&task).map_err(|error| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!("Failed to widen proof targets: {error}")),
                    data: None,
                })?;
                return Ok(update_result(&task, format!(
                    "Widened proof targets for task {} to {}. The added modules are covered by worker test receipts at {anchor}, so its verification and {} status are kept.",
                    task.id, task.proof_targets.join(", "), task.status,
                )));
            }
        }

        let corrected_target = if proof_targets_fix || risk_fix || methodology_fix {
            task.deliverables.work_target.clone()
        } else if target_repo.is_some_and(|repo| repo.trim().is_empty()) {
            if task.execution_note.as_deref() != Some("no-code") {
                return Err(McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(
                        "PROOF-SCOPE FIX REJECTED: clearing a work target is allowed only for a task already reclassified with execution_note=no-code."
                            .to_string(),
                    ),
                    data: None,
                });
            }
            if target_branch.is_some_and(|branch| !branch.trim().is_empty()) {
                return Err(McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(
                        "PROOF-SCOPE FIX REJECTED: target_branch must be omitted or empty when clearing target_repo for a no-code task."
                            .to_string(),
                    ),
                    data: None,
                });
            }
            None
        } else if let Some(repo) = target_repo {
            Some(
                repo_context::declare_work_target(
                    &self.cas_root,
                    Some(repo),
                    target_branch,
                )
                .map_err(|message| McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(message),
                    data: None,
                })?
                .ok_or_else(|| McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(
                        "PROOF-SCOPE FIX REJECTED: target_repo resolved to no work target."
                            .to_string(),
                    ),
                    data: None,
                })?,
            )
        } else {
            Some(branch_update_work_target(
                &self.cas_root,
                task.deliverables.work_target.as_ref(),
                target_branch.expect("checked above"),
            ).map_err(|message| McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(message), data: None,
            })?)
        };
        if task.is_tracking_only_epic()
            && corrected_target.as_ref().is_some_and(|target| {
                lifecycle::epic_lane::adopted_epic_lane(Some(target.target_branch.as_str()))
                    .is_some()
            })
        {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(crate::gates::tag(
                    "G-151",
                    "TRACKING-ONLY EPIC REJECTED: a tracking-only epic creates no epic branch and cannot target an `epic/` branch. Keep a trunk target or remove the `tracking-only` label.",
                )),
                data: None,
            });
        }
        if !proof_targets_fix && !risk_fix && !methodology_fix
            && task.deliverables.work_target.as_ref() == corrected_target.as_ref()
            // A legacy unpinned base can resolve to its epic's lane.
            // Pinning that same raw branch repairs the effective target.
            && repo_context::effective_task_work_target(
                &task,
                task_store.get_parent_epic(&task.id).map_err(|error| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!("Failed to resolve effective task target: {error}")),
                    data: None,
                })?.as_ref(),
            ).as_ref() == corrected_target.as_ref()
            && !artifact_scope_repair
        {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(crate::gates::tag("G-151", format!(
                    "PROOF-SCOPE FIX REJECTED: corrected work target is unchanged; no proof cycle was invalidated. {} Retry task action=close id={} to report the current blocking gate before requesting another scope correction.",
                    last_recorded_close_blocker(&self.cas_root, &task.id)
                        .unwrap_or_else(|| "No close rejection is recorded for this task.".into()),
                    task.id,
                ))),
                data: None,
            });
        }

        if !proof_targets_fix && !risk_fix && !methodology_fix
            && let Some(target) = corrected_target.as_ref()
        {
            self.authorize_approved_retarget(&task, target)?;
        }

        // A missing lane with no recorded delivery needs only the target
        // clear; it has no source boundary to resolve or retire.
        let artifact_scope_audit = if target_repo.is_some_and(|repo| repo.trim().is_empty())
            && task.deliverables.has_recorded_delivery()
        {
            let context = task.deliverables.work_target.as_ref()
                .or_else(|| task.deliverables.factory_branch_start.as_ref().map(|start| &start.work_target))
                .ok_or_else(|| McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from("PROOF-SCOPE FIX REJECTED: no recorded work target to reconcile"), data: None,
                })
                .and_then(|target| repo_context::resolve_repo_context(&self.cas_root, target)
                    .map_err(|message| McpError { code: ErrorCode::INVALID_PARAMS, message: Cow::from(message), data: None }))?;
            Some(lifecycle::close_ops::retire_no_code_delivery_scope(
                &context.repo_root, &mut task, &context.target_branch,
            ).map_err(|error| McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(format!("PROOF-SCOPE FIX REJECTED: retained delivery conflicts with artifact-only scope: {error}")), data: None,
            })?)
        } else { None };
        task.deliverables.work_target = corrected_target.clone();
        refresh_epic_lane_binding(&mut task);
        if !proof_targets_fix && !risk_fix && !methodology_fix {
            // cas-3b42: only this explicit clear makes a missing target
            // a reviewed one (GH #1167); a new target ends it.
            task.deliverables.work_target_cleared = corrected_target.is_none();
            task.deliverables.work_target_pinned = corrected_target.is_some();
        }
        if proof_targets_fix {
            task.proof_targets = effective_proof_targets.clone();
        }
        if risk_fix {
            task.risk = effective_risk.clone();
        }
        if let Some(methodology) = corrected_methodology {
            task.execution_note = methodology;
            if paired_no_code_proof && let Some(reference) = req.external_ref.as_deref() {
                task.external_ref = Some(reference.trim().to_string());
            }
        }
        task.deliverables.review_envelope = None;
        task.deliverables.pre_close_hook = None;
        if task.status == TaskStatus::Blocked {
            set_execution_state_patch_field(
                execution_state_patch,
                "blocked_hold",
                serde_json::Value::Null,
            );
        }
        task.updated_at = chrono::Utc::now();
        let target_description = if methodology_fix {
            format!("Execution methodology corrected to {}.", task.execution_note.as_deref().unwrap_or("<cleared>"))
        } else if risk_fix {
            format!(
                "Risk corrected to {}.",
                task.risk.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ")
            )
        } else if proof_targets_fix {
            format!(
                "Proof targets widened to {}.",
                task.proof_targets.join(", ")
            )
        } else {
            corrected_target
                .as_ref()
                .map(|target| {
                    format!(
                        "Work target is now {} @ {}.",
                        target.repo_selector, target.target_branch
                    )
                })
                .unwrap_or_else(|| format!("The stale code work target was cleared for this no-code task. {}", artifact_scope_audit.as_deref().unwrap_or_default()))
        };
        let note = audit::proof_scope_fix_note(
            task.updated_at, &supervisor, reason, &target_description,
        );
        task.notes = if task.notes.is_empty() {
            note
        } else {
            format!("{}\n\n{}", task.notes, note)
        };
        // cas-46c2: an authenticated supervisor may have merged the
        // parked immutable SHA directly after the worker lane moved.
        // Observe that Git fact on the task's exact WorkTarget before
        // asking the store to invalidate the old proof cycle.
        if let (Some(anchor), Some(target)) =
            (parked_anchor.as_deref(), corrected_target.as_ref())
            && let Ok(context) = repo_context::resolve_repo_context(&self.cas_root, target)
            && let Some(merged_tip) = lifecycle::close_ops::observed_merged_delivery_tip(
                &context.repo_root,
                anchor,
                &context.target_branch,
            )
        {
            cas_store::record_observed_delivery_merge(
                &self.cas_root,
                &task.id,
                &format!("commit:{anchor}"),
                &context.target_branch,
                anchor,
                &merged_tip,
                &supervisor.id,
            )
            .map_err(|error| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to record exact-SHA merge observation: {error}")),
                data: None,
            })?;
        }
        let correction = if methodology_fix {
            cas_store::correct_parked_delivery_execution_note(
                &self.cas_root, &task, original_updated_at, &supervisor.id, reason,
            )
        } else if proof_targets_fix || risk_fix {
            cas_store::correct_parked_delivery_proof_targets(
                &self.cas_root,
                &task,
                original_updated_at,
                &supervisor.id,
                reason,
            )
        } else {
            // cas-cc3a: the parent move commits in the retarget's own
            // transaction, so a failure leaves both unchanged.
            cas_store::correct_parked_delivery_proof_scope_with_parent_move(
                &self.cas_root,
                &task,
                original_updated_at,
                &supervisor.id,
                reason,
                None,
            )
        };
        let correction = correction.map_err(|error| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!("PROOF-SCOPE FIX REJECTED: {error}")),
            data: None,
        })?;
        let _ = crate::store::publish_direct_task_write(&self.cas_root, &task.id);
        let result_target = if methodology_fix {
            format!("Execution methodology corrected to {}. Ordinary delivery and close proofs still apply.", task.execution_note.as_deref().unwrap_or("<cleared>"))
        } else if risk_fix {
            format!(
                "Risk corrected to {}.",
                task.risk.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ")
            )
        } else if proof_targets_fix {
            format!(
                "Proof targets widened to {}.",
                task.proof_targets.join(", ")
            )
        } else {
            corrected_target
                .as_ref()
                .map(|target| {
                    format!(
                        "New work target: {} @ {}.",
                        target.repo_selector, target.target_branch
                    )
                })
                .unwrap_or_else(|| "The stale code work target was cleared.".to_string())
        };
        Ok(update_result(&task, format!(
            "Corrected proof scope for task {}. Status: {}. Assignee: {}. {}",
            task.id,
            correction.status,
            task.assignee.as_deref().unwrap_or("unassigned"),
            format!("{result_target}{}", corrected_target.as_ref().map(|target|
                crate::host::host().auto_focus_target(&self.cas_root, &supervisor.id, &target.target_branch)
            ).unwrap_or_default()),
        )))
    }

    pub(super) fn validate_update_proof_scope(
        &self,
        task_store: &dyn cas_store::TaskStore,
        task: &Task,
        req: &TaskUpdateRequest,
        target_repo: Option<&str>,
        target_branch: Option<&str>,
    ) -> Result<(), McpError> {
        // A recorded receipt must never silently acquire a different epic or
        // target, including a declined delivery whose active proof was cleared.
        // Give the supported supervisor repair before the generic scope guard
        // obscures it, and before any task fields or parent edges are written.
        if let Some(epic_id) = req
            .epic
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            && (task.status == TaskStatus::AwaitingMerge
                || cas_store::get_latest_worker_delivery(&self.cas_root, &task.id)
                    .map_err(|error| McpError {
                        code: ErrorCode::INTERNAL_ERROR,
                        message: Cow::from(format!("Failed to read recorded delivery: {error}")),
                        data: None,
                    })?
                    .is_some())
        {
            let epic = task_store.get(epic_id).map_err(|_| McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(format!("Epic not found: {epic_id}")),
                data: None,
            })?;
            if epic.task_type != TaskType::Epic {
                return Err(McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(format!(
                        "Task {epic_id} is not an epic (type: {})",
                        epic.task_type
                    )),
                    data: None,
                });
            }
            let remediation = match repo_context::inherited_work_target_from_epic(&epic) {
                Some(target) => format!(
                    "To repair the recorded delivery target, ask a live registered supervisor to run `{}task {}`. This invalidates the old proof; only after that recovery, re-link with `{}task action=dep_add id={} to_id={} dep_type=parent`.",
                    crate::tools::core::guidance::supervisor_prefix(),
                    serde_json::json!({
                        "action": "update", "id": task.id,
                        "target_branch": target.target_branch, "proof_scope_fix": true,
                        "reason": format!("retarget recorded delivery to epic {epic_id}")
                    }),
                    crate::tools::core::guidance::supervisor_prefix(),
                    task.id,
                    epic_id,
                ),
                None => format!(
                    "Ask a registered supervisor to run `{}task action=request_changes id={} reason=\"re-link recorded delivery to epic {}\"` and declare the epic work target before re-linking.",
                    crate::tools::core::guidance::supervisor_prefix(),
                    task.id,
                    epic_id,
                ),
            };
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(format!(
                    "DELIVERY PROOF SCOPE LOCKED: task {} has a recorded delivery. Refusing epic update; no task fields, work target, or parent edges changed. {remediation}",
                    task.id,
                )),
                data: None,
            });
        }
        if let Err(message) = lifecycle::proof_scope::guard_task_proof_scope(
            &self.cas_root,
            task,
            lifecycle::proof_scope::ProofScopeOperation::TaskUpdate {
                request: req,
                target_repo_supplied: target_repo.is_some(),
                target_branch_supplied: target_branch.is_some(),
            },
        ) {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(message.to_string()),
                data: None,
            });
        }
        Ok(())
    }
}

/// cas-6fb6: `dep_add parent` must not silently move a delivery that is
/// already parked for merge: its branch, anchor and proof were measured
/// against the current target. Refuse, naming the explicit correction, as the
/// `update epic=` guard does.
// gate[G-151 update]: Frozen parked-delivery target binding
pub(crate) fn refuse_retarget_of_parked_delivery(
    task: &Task,
    epic_id: &str,
    target: &cas_types::WorkTarget,
) -> Result<(), McpError> {
    if task.status != TaskStatus::AwaitingMerge {
        return Ok(());
    }
    let current = task
        .deliverables
        .work_target
        .as_ref()
        .map(|current| format!("{} @ {}", current.repo_selector, current.target_branch))
        .unwrap_or_else(|| "no work target".to_string());
    Err(McpError {
        code: ErrorCode::INVALID_PARAMS,
        message: Cow::from(crate::gates::tag("G-151",format!(
            "RE-PARENT REFUSED: task {id} is parked for merge against {current}, and moving it under epic {epic_id} would retarget it to {repo} @ {branch}. A parked delivery is not retargeted implicitly. To move the delivery, a registered supervisor runs `{prefix}task action=update id={id} proof_scope_fix=true target_repo={repo} target_branch={branch} reason=\"<why>\"`, then repeats the re-parent.",
            id = task.id,
            repo = target.repo_selector,
            branch = target.target_branch,
            prefix = crate::tools::core::guidance::supervisor_prefix(),
        ))),
        data: None,
    })
}
