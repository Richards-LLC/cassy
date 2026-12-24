use super::*;

impl CasCore {
    pub async fn cas_task_close(
        &self,
        params: Parameters<TaskCloseRequest>,
    ) -> Result<CallToolResult, McpError> {
        self.cas_task_close_with_completion(params, None, None, None, None, None)
            .await
    }

    pub async fn cas_task_close_with_completion(
        &self,
        params: Parameters<TaskCloseRequest>,
        completion_receipt: Option<String>,
        external_verification_receipt: Option<String>,
        negative_result: Option<NegativeResultCloseRequest>,
        inline_external_ref: Option<String>,
        inline_execution_note: Option<String>,
    ) -> Result<CallToolResult, McpError> {
        self.cas_task_close_with_dispositions(params, completion_receipt,
            external_verification_receipt, negative_result, None,
            inline_external_ref, inline_execution_note, None).await
    }

    pub async fn cas_task_close_with_dispositions(
        &self,
        Parameters(req): Parameters<TaskCloseRequest>,
        completion_receipt: Option<String>,
        external_verification_receipt: Option<String>,
        negative_result: Option<NegativeResultCloseRequest>,
        evidence_only: Option<EvidenceOnlyCloseRequest>,
        inline_external_ref: Option<String>,
        inline_execution_note: Option<String>,
        operator_decision: Option<String>,
    ) -> Result<CallToolResult, McpError> {
        let id = req.id.clone();
        let mut close = crate::async_runtime::heap_future(|| {
            self.close_task_with_dispositions_inner(Parameters(req), completion_receipt,
                external_verification_receipt, negative_result, evidence_only,
                inline_external_ref, inline_execution_note, operator_decision)
        });
        // This operation is thread-local: scope each poll, never an await
        // that could resume on another executor thread. The ancestry memo
        // (cas-9184) is carried between polls and installed within each.
        let ancestry = crate::git_evidence::ReadMemo::default();
        let mut result = std::future::poll_fn(|cx| {
            let _operation = cas_store::shared_db::connection_operation("close");
            let _ancestry = ancestry.enter();
            std::future::Future::poll(close.as_mut(), cx)
        }).await;
        if let Err(error) = crate::tools::core::task::close_refusal::record(&self.cas_root, &id, &result) {
            tracing::warn!(task_id = %id, %error, "could not record latest close outcome for progress watchdog");
        }
        #[cfg(any(test, feature = "test-support"))]
        lifecycle_race_hook::fire_before_handoff(&id);
        if result.as_ref().is_ok_and(|result| {
            result.is_error.unwrap_or(false)
                && !result.content.iter().any(|content| matches!(content,
                    rmcp::model::ContentBlock::Text(text) if text.text.lines().any(is_merge_handoff)))
        }) {
            return result;
        }
        let note = self.advance_queue_after_delivery(&id).await;
        match note {
            Ok(Some(note)) => if let Ok(result) = result.as_mut() {
                result.content.push(rmcp::model::ContentBlock::text(note));
            },
            Err(error) => tracing::warn!(task_id=%id, %error, "worker task queue advancement deferred"),
            Ok(None) => {},
        }
        self.autoclose_parent_epic(&id).await;
        result
    }

    // gate-audit[supervisor_override]: bypass G-33,G-51,G-53,G-68,G-125,G-171 Each accepted close waiver is carried to the final response after compaction.
    // gate-audit[stranded_branch_override]: bypass G-125 A live supervisor accepts measured stranded children; malformed waiver authority still refuses.
    // gate-audit[skip_verification]: selector Derived waiver outcome; the external supervisor_override acceptor supplies G-68 exactly once.
    // gate-audit[evidence_only]: selector Chooses a separately authorized, measured non-integration terminal disposition.
    // gate-audit[negative_result]: selector Chooses a separately authorized, measured negative result; no code delivery is approved.
    // gate-audit[validate_supervisor_override]: selector Validation of authority; only explicit accepted_override_codes at actual waived checks count.
    // gate-audit[shipped_timeout_waiver]: selector Replays a previously issued exact-dispatch approval; lookup does not mint an override.
    // gate-audit[tags_from]: registry_upkeep.rs#finish
    // gate-audit[no_delivery]: selector Chooses the separately measured non-delivery disposition; does not approve a delivered-code bypass.
    // gate-audit[skip_reason]: selector Derived verification disposition; only actual waived gates contribute override codes.
    async fn close_task_with_dispositions_inner(
        &self,
        Parameters(mut req): Parameters<TaskCloseRequest>,
        completion_receipt: Option<String>,
        external_verification_receipt: Option<String>,
        negative_result: Option<NegativeResultCloseRequest>,
        evidence_only: Option<EvidenceOnlyCloseRequest>,
        inline_external_ref: Option<String>,
        inline_execution_note: Option<String>,
        operator_decision: Option<String>,
    ) -> Result<CallToolResult, McpError> {
        #[cfg(any(test, feature = "test-support"))]
        crate::async_runtime::stack_probe::mark("close_body");
        let _phase = crate::tools::service::mutation_receipt::phase("close_gates");
        let caller_task = format!("{}task", self.guidance_prefix());
        if let Some(message) = [req.reason.as_deref(), req.stranded_branch_override.as_deref()]
            .into_iter()
            .flatten()
            .find_map(crate::tools::core::task::caller_note_marker_rejection)
        {
            return Err(Self::error(ErrorCode::INVALID_PARAMS, message));
        }
        let task_store = self.open_task_store()?;
        let mut task = task_store.get(&req.id).map_err(|e| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!("Task not found: {e}")),
            data: None,
        })?;
        if let Some(rebound) = self.rebind_inherited_start_before_park(task_store.as_ref(), &task) {
            task = rebound;
        }

        // gate[G-181 park integrity]: A close during a worker's context checkpoint would park partial work
        if matches!(task.status, TaskStatus::InProgress | TaskStatus::Blocked)
            && self.caller_is_task_assignee(&task)
            && self.get_agent_id().ok()
                .and_then(|id| self.open_agent_store().ok()?.get(&id).ok())
                .is_some_and(|agent| crate::worker_lifecycle::checkpoint_in_flight(&agent))
        {
            return Ok(Self::tool_error(crate::gates::tag("G-181", format!(
                "CHECKPOINT IN FLIGHT: Cassy asked you to checkpoint {id}, and a close would park partial work as awaiting_merge. \
                 Commit, push, write HANDOFF.md, then send `{prefix}coordination action=message target=supervisor kind=respawn task_id={id} summary=Checkpoint message=<return contract>`. \
                 The replacement worker continues this task and closes it when done.",
                id = task.id, prefix = crate::tools::core::guidance::caller_prefix(),
            ))));
        }

        if super::super::super::repeat_review::settle(&self.cas_root, &task.id)
            .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?.is_some()
        {
            task = task_store.get(&req.id).map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
        }

        if let Some(id) = verdict_close_owner().or_else(|| self.get_registered_agent_id_read_only().ok())
            && let Ok(actor) = self.open_agent_store()?.get(&id) && actor.role != cas_types::AgentRole::Worker {
            crate::cloud::peer_mailbox::train_parks::authorize(&self.cas_root,&task,&actor)
                .map_err(|error| Self::error(ErrorCode::INVALID_REQUEST,error))?;
        }
        if let Err(message) = crate::qa_batch::release_close::validate_task(&self.cas_root, &task) {
            return Ok(Self::tool_error(message));
        }

        if !task.is_terminal()
            && let Err(message) = crate::phase_outcome::check(&self.cas_root, task_store.as_ref(), &task.id, true)
        {
            return Ok(close_refusal::gate("phase_outcome_gate", "provide_outcome_receipt", message));
        }
        let mut accepted_override_codes = Vec::new();
        if task.task_type == TaskType::Epic && !task.is_terminal() {
            if let Ok(actor) = self.get_agent_id() {
                if let Err(error) = crate::qa_post_release::arm_on_merge(&self.cas_root,&task,&actor) {
                    tracing::warn!(%error,epic=%task.id,"could not arm post-release fallback");
                }
            }
            if let Some(reason) = crate::qa_post_release::gate_with_overrides(&self.cas_root,&task,false,&mut accepted_override_codes) {
                return Ok(close_refusal::gate("post_release_gate", "complete_post_release_check", reason));
            }
            // An override use appends an audit note; do not overwrite it later.
            task = task_store.get(&req.id).map_err(|e|Self::error(ErrorCode::INTERNAL_ERROR,e.to_string()))?;
        }
        // cas-c202: the row every gate below is evaluated against. The terminal
        // write refuses if another actor reopened the task or corrected its
        // proof scope meanwhile, instead of writing this copy back over it.
        let close_snapshot = task.clone();
        // Track only this request's unpersisted suffix. Stored history may be
        // rewritten (for example to correct provenance) while gates run.
        let mut close_notes = CloseNoteTracker::new(task_store.as_ref(), &task);
        if let Some(note) = crate::qa_batch::release_close::binding_note(&self.cas_root, &task.id) {
            close_notes.record(&mut task, &note);
        }

        // GH #886: local `blocks` edges no longer serialize task start, but
        // they remain a close/merge gate. Check before any close disposition,
        // verification dispatch, or completion-receipt projection so every
        // close path (including awaiting-merge re-close) observes the same
        // invariant. Terminal tasks retain their existing idempotent close
        // behavior even if a dependency was added after they closed.
        // cas-4b22: a blocker whose own delivery is already on its target has
        // shipped; only its bookkeeping close is missing, so it no longer holds.
        if !task.is_terminal() {
            let mut held = Vec::new();
            for blocker in super::super::super::open_blocker_ids(task_store.as_ref(), &req.id)? {
                match task_store.get(&blocker).ok().and_then(|row| crate::qa_batch::shipped_anchor(&self.cas_root, &row)) {
                    Some(anchor) => close_notes.record(&mut task, &format!(
                        "Blocker {blocker} already shipped: its delivery {anchor} is on its target, so it does not hold this close."
                    )),
                    None => held.push(blocker),
                }
            }
            // gate[G-21 park as-of]: Open blocks dependency at close (shipped-blocker exemption)
            if !held.is_empty() {
                return Ok(Self::tool_error(crate::gates::tag("G-21", format!(
                    "Cannot close task {}: blocking dependencies are still open: {}. Close those blocker tasks first, \
                     or remove an incorrect `blocks` dependency with `{}task action=dep_remove id={} to_id=<blocker-id> dep_type=blocks`. \
                     A blocker whose delivery is already on its target no longer holds a close; these have none there.",
                    req.id, held.join(", "), crate::tools::core::guidance::caller_prefix(), req.id
                ))));
            }
        }

        let supervisor_override = req.supervisor_override.unwrap_or(false);
        if let Err(message) = validate_supervisor_override(
            supervisor_override,
            req.reason.as_deref(),
            !supervisor_override || self.resolve_live_supervisor_authority().is_ok(),
        ) {
            return Ok(Self::tool_error(message));
        }
        // gate[G-164 close-after-merge integrity]: Operator recovery decision for a contained historical delivery
        // GH #2270: the operator's recorded batch decision, not a per-task
        // override, authorizes this recovery. The containment proof runs later.
        let operator_recovery = match operator_decision.as_deref() {
            None => None,
            Some(id) => {
                let refusal = |why: String| Self::tool_error(crate::gates::tag("G-164", format!(
                    "OPERATOR RECOVERY DECISION REJECTED: {why}. The operator records one decision per epic with `cas task recovery-decision --scope <epic-id> --note \"...\"`; a live registered supervisor then closes each contained delivery with operator_decision=<id> commit_receipt=<containment commit> and no supervisor_override."
                )));
                if supervisor_override {
                    return Ok(refusal("operator_decision replaces supervisor_override and cannot be combined with it".into()));
                }
                if self.resolve_live_supervisor_authority().is_err() {
                    return Ok(refusal("only a live registered supervisor may cite an operator recovery decision".into()));
                }
                if req.commit_receipt.is_none() {
                    return Ok(refusal("cite the containment commit with commit_receipt".into()));
                }
                match crate::recovery_decision::authorize(&self.cas_root, task_store.as_ref(), &task.id, id) {
                    Ok(decision) => Some(decision),
                    Err(why) => return Ok(refusal(why)),
                }
            }
        };

        // This is a declaration for one attempt, never a sticky methodology
        // or a new close disposition. Delivered keeps its verification and
        // dirty-work checks even after absence of delivery has been proven.
        let no_delivery_declared = req.no_delivery.unwrap_or(false);
        if no_delivery_declared {
            if req.reason.as_deref().is_none_or(|reason| reason.trim().is_empty()) {
                return Ok(Self::tool_error(crate::gates::tag("G-47", "NO DELIVERY CLOSE REJECTED: no_delivery=true requires a non-empty reason for this attempt.")));
            }
            // gate[G-23 park integrity]: Close-disposition exclusivity
            if req.commit_receipt.is_some() || completion_receipt.is_some()
                || external_verification_receipt.is_some() || negative_result.is_some()
                || evidence_only.is_some() || inline_execution_note.is_some()
                || inline_external_ref.is_some() || supervisor_override
                || req.stranded_branch_override.is_some()
                || matches!(task.task_type, TaskType::Gate | TaskType::Epic)
            {
                return Ok(Self::tool_error(crate::gates::tag("G-23", "NO DELIVERY CLOSE REJECTED: no_delivery is a separate declaration for individual helpers; cannot combine it with delivery receipts, methodologies, overrides or other close dispositions.")));
            }
        }

        // cas-6c50 / GH #243: a measured negative result is a completed
        // outcome, not a delivery waiting to merge and not a changes request.
        // Validate its supervisor authority and all three receipts before any
        // close projection. Ordinary requests take the `None` path and retain
        // the existing gate sequence and response text unchanged.
        if evidence_only.is_some() && (negative_result.is_some()
            || completion_receipt.is_some() || external_verification_receipt.is_some()
            || task.task_type == TaskType::Gate || task.task_type == TaskType::Epic)
        {
            return Ok(Self::tool_error(crate::gates::tag("G-23", "EVIDENCE ONLY CLOSE REJECTED: evidence_only is a distinct non-integration disposition for individual report tasks; cannot combine with negative_result, completion_receipt, external_verification_receipt, Gate or Epic.")));
        }
        let evidence_only_receipt = match self.validate_nonintegration_close(
            &req.id, &req, evidence_only.as_ref(), "evidence_only") {
            Ok(receipt) => receipt,
            Err(message) => return Ok(Self::tool_error(crate::gates::tag("G-24", message))),
        };
        if task.task_type == TaskType::Gate && completion_receipt.is_some() {
            return Ok(Self::tool_error(crate::gates::tag("G-23", format!(
                "GATE CLOSE REJECTED: task {} closes directly on a recorded DECISION note; a worker completion receipt is not applicable.",
                task.id
            ))));
        }
        if completion_receipt.is_some() && external_verification_receipt.is_some() {
            return Ok(Self::tool_error(crate::gates::tag(
                "G-23",
                "TASK CLOSE REJECTED: completion_receipt and external_verification_receipt are distinct delivery contracts and cannot be supplied together.",
            )));
        }
        if negative_result.is_some() && external_verification_receipt.is_some() {
            return Ok(Self::tool_error(crate::gates::tag(
                "G-23",
                "TASK CLOSE REJECTED: negative_result and external_verification_receipt are distinct close dispositions and cannot be supplied together.",
            )));
        }
        if task.task_type == TaskType::Gate && external_verification_receipt.is_some() {
            return Ok(Self::tool_error(crate::gates::tag("G-23", format!(
                "GATE CLOSE REJECTED: task {} has the Decision disposition; external_verification_receipt is not applicable.",
                task.id
            ))));
        }
        if task.task_type == TaskType::Gate && negative_result.is_some() {
            return Ok(Self::tool_error(crate::gates::tag("G-23", format!(
                "GATE CLOSE REJECTED: task {} has the Decision disposition; negative_result is not applicable.",
                task.id
            ))));
        }

        let negative_result_receipt =
            match self.validate_nonintegration_close(&req.id, &req, negative_result.as_ref(), "negative_result") {
                Ok(receipt) => receipt,
                Err(message) => return Ok(Self::tool_error(crate::gates::tag("G-24", message))),
            };
        let verification_configured = self.load_config().verification_enabled();
        let policy = verification_policy(supervisor_harness_from_env(), worker_harness_from_env());
        let report_gate = if negative_result_receipt.is_none() && evidence_only_receipt.is_none()
            && task.task_type != TaskType::Gate
            && !matches!(task.status, TaskStatus::Closed | TaskStatus::Cancelled)
        {
            let mut effective = task.clone();
            let _ = prepare_no_code_close_metadata(
                &mut effective,
                inline_execution_note.as_deref(),
                inline_external_ref.as_deref(),
            );
            match super::super::report_proof::require_report_verdict(
                &self.cas_root, verification_configured, &close_snapshot, &effective,
            ).and_then(|gate| gate.retire_stale(&self.cas_root)) {
                Ok(gate) => gate,
                Err(message) => return Ok(Self::tool_error(crate::gates::tag("G-68", message))),
            }
        } else {
            super::super::report_proof::ReportGate::Exempt
        };
        let report_covered = report_gate.covered();
        // gate-audit[published_delivery]: selector Immutable active-anchor ancestry proves an already-published delivery; it cannot authorize an unshipped or newer cycle.
        let published_delivery = (!report_covered && negative_result_receipt.is_none() && evidence_only_receipt.is_none()
            && completion_receipt.is_none() && external_verification_receipt.is_none()
            && !no_delivery_declared && inline_execution_note.is_none() && inline_external_ref.is_none())
            .then(|| published_delivery_proof(&self.cas_root, &task, req.commit_receipt.as_deref()))
            .flatten();
        let close_disposition = if task.task_type == TaskType::Gate {
            if let Err(message) = self.validate_gate_decision_close(&task) {
                return Ok(Self::tool_error(crate::gates::tag("G-26", message.to_string())));
            }
            TaskCloseDisposition::Decision
        } else if evidence_only_receipt.is_some() {
            TaskCloseDisposition::EvidenceOnly
        } else if negative_result_receipt.is_some() {
            TaskCloseDisposition::NegativeResult
        } else if published_delivery.is_some() {
            TaskCloseDisposition::PublishedDelivery
        } else {
            TaskCloseDisposition::Delivered
        };
        if let Some(proof) = published_delivery.as_ref() {
            close_notes.record(&mut task, &format!("MAIN_ANCESTRY_CLOSE: {}", serde_json::json!({
                "anchor": proof.anchor, "target": proof.target, "target_sha": proof.target_sha,
                "release_tag": proof.release_tag,
                "disposition": "already_published", "park_gates": "not_replayed_after_publication",
            })));
        }

        let external_verification_receipt = match self.validate_external_verification_close(
            &task,
            task_store.as_ref(),
            external_verification_receipt.as_deref(),
        ) {
            Ok(receipt) => receipt,
            Err(message) => return Ok(Self::tool_error(crate::gates::tag("G-27", message))),
        };

        // cas-6d0b / cas-b269: short-circuit already-Closed before
        // merge/review/verification gates. Do not re-success, overwrite
        // closed_at, or demand CODE_REVIEW_REQUIRED.
        if super::super::stale_close_guard::is_terminal_closed(task.status)
            || task.status == TaskStatus::Closed
        {
            return Ok(Self::success(already_closed_message(&task)));
        }
        // gate[G-30 park integrity]: Cancelled task cannot be closed
        if task.status == TaskStatus::Cancelled {
            return Ok(Self::tool_error(crate::gates::tag("G-30", format!(
                "TASK CLOSE REJECTED: {} is cancelled without delivery, not closed/delivered. Reopen it first if work should resume; otherwise leave its cancellation history intact.",
                task.id
            ))));
        }

        // A delivery's refusals collect here, so one reply names every failure.
        // They are returned before anything can park, verify or close.
        let park_gated =
            close_disposition.requires_delivery_gates() && task.task_type != TaskType::Epic;
        let mut gate_refusals = Vec::new();

        // GH #1235: a reported/future proof is not completed evidence merely
        // because verification is disabled or another gate approves the task.
        if let Some(reason) = req.reason.as_deref() {
            let receipt_root = self
                .resolve_worker_worktree_path(&task, None)
                .ok()
                .flatten()
                .or_else(|| resolve_close_gate_repo_root(&self.cas_root).ok())
                .unwrap_or_else(|| {
                    self.cas_root.parent().unwrap_or(&self.cas_root).to_path_buf()
                });
            // gate[G-31 park integrity]: Proof claim receipt required
            if let Err(message) = proof_claims::validate_claims(reason, &self.cas_root, &receipt_root, &task.id) {
                let message = crate::gates::tag("G-31", message);
                if !park_gated {
                    return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, message)));
                }
                gate_refusals.push(message);
            }
        }

        // cas-099d, recurring after GH #272/#294/#304/#333: close-time
        // no-code intent is delivery metadata, not a separate task-scope edit.
        // Validate the bounded correction and its paired proof before any
        // verification dispatch or task projection can lock partial metadata.
        // An already-approved task with no stored methodology can still apply
        // the pair atomically in its final close write.
        if close_disposition.requires_delivery_gates()
            && let Err(message) = prepare_no_code_close_metadata(
                &mut task,
                inline_execution_note.as_deref(),
                inline_external_ref.as_deref(),
            )
        {
            return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, message)));
        }

        if supervisor_override && is_supervisor_from_env() && req.reason.as_deref().is_some_and(|reason|
            tmpfs_receipt_path_in_close_reason(reason, close_reason_artifacts_root(&self.cas_root).as_deref()).is_some())
        { accepted_override_codes.push("G-33"); }
        // gate[G-33 park as-of]: Tmpfs proof receipt rejected
        if !(supervisor_override && is_supervisor_from_env())
            && let Some(reason) = req.reason.as_deref()
            && let Some(path) = tmpfs_receipt_path_in_close_reason(
                reason,
                close_reason_artifacts_root(&self.cas_root).as_deref(),
            )
        {
            let message = crate::gates::tag("G-33", format!(
                "TMPFS PROOF RECEIPT REJECTED: close reason cites `{path}` as evidence. Durable proof must not live on tmpfs. Store it under the configured [factory] artifacts_root/<project-key>/<task-id>/ (or another sanctioned durable artifacts root) and retry; harness scratchpads under /tmp are ephemeral and cannot be close evidence. If that path is discussion rather than a cited receipt, cite your durable artifact under artifacts_root/<project-key>/<task-id>/ in the same reason and the mention will pass. A supervisor may use supervisor_override=true only for a legitimate historical reference."
            ));
            if !park_gated {
                return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, message)));
            }
            gate_refusals.push(message);
        }

        // gate[G-35 park as-of]: Shipped-timeout waiver
        // cas-4b22: supervisor policy. Shipped work may pass a timed-out
        // verifier dispatch only on a supervisor_override close whose reason
        // names that dispatch. Ordinary closes keep every timeout.
        let shipped_timeout_waiver = (supervisor_override
            && !report_covered
            && close_disposition.requires_delivery_gates())
        .then(|| shipped_timeout_waiver(&self.cas_root, &task, req.commit_receipt.as_deref(), req.reason.as_deref()))
        .flatten();
        if let Some(dispatch_id) = shipped_timeout_waiver.as_deref() {
            if let Err(error) = cas_store::timeout_verification_dispatch(&self.cas_root, &req.id, chrono::Utc::now()) {
                return Ok(Self::tool_error(crate::gates::tag("G-35", format!(
                    "⚠️ VERIFICATION DISPATCH INVALID\n\nTask {} could not record timed-out dispatch {dispatch_id}: {error}", req.id
                ))));
            }
            close_notes.record(&mut task, &format!(
                "[{}] ✅ DECISION supervisor_override passed timed-out verification dispatch {dispatch_id}: the delivery is already shipped (merged PR or queue run; commit_receipt on origin target). Reason: {}",
                chrono::Utc::now().format("%Y-%m-%d %H:%M"),
                req.reason.as_deref().unwrap_or_default().trim(),
            ));
        }

        // An expired task-only review can be requested again, never waived.
        // Shipped, receipt-bound and epic recovery retain their exact boundary.
        let mut renew_expired_task_dispatch = None;

        // An explicitly persisted proof cycle is stronger than configuration,
        // depth, orphan, and review convenience paths. Once one exists, no
        // close projection may proceed until that exact dispatch resolves.
        // This guard also protects internal post-merge re-close calls.
        // A bound report gate already read the exact resolved dispatch.
        if close_disposition != TaskCloseDisposition::Decision
            && published_delivery.is_none()
            && report_gate.approval().is_none()
            && !crate::qa_batch::release_close::parent_dispatch_covered(&self.cas_root, &task.id)
            && shipped_timeout_waiver.is_none()
        {
            // gate[G-34 park as-of]: Exact verification dispatch must resolve (pending, claimed, unreadable, timed out)
            match cas_store::get_latest_verification_dispatch(&self.cas_root, &req.id) {
                Err(error) => {
                    return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-34", format!(
                        "⚠️ VERIFICATION DISPATCH INVALID\n\nTask {} has unreadable exact dispatch state: {}. Cassy refuses to infer close authority.",
                        req.id, error
                    )))));
                }
                Ok(Some(dispatch))
                    if task.task_type != TaskType::Epic
                        && task.status != TaskStatus::AwaitingMerge
                        && task.deliverables.delivery_pr_merged_at.is_none()
                        && task.deliverables.delivery_pr_merge_commit.is_none()
                        && task.deliverables.green_merge_commit.is_none()
                        && dispatch.receipt_id.is_none()
                        && dispatch.delivery_transaction_id.is_none()
                        && (dispatch.state == cas_types::VerificationDispatchState::TimedOut
                            || (matches!(dispatch.state, cas_types::VerificationDispatchState::Pending | cas_types::VerificationDispatchState::Claimed)
                                && dispatch.deadline_at <= chrono::Utc::now())) =>
                {
                    cas_store::timeout_verification_dispatch(&self.cas_root, &req.id, chrono::Utc::now())
                        .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, format!("Failed to persist verification timeout: {error}")))?;
                    task.pending_verification = false;
                    renew_expired_task_dispatch = Some(dispatch.id);
                }
                Ok(Some(dispatch))
                    if matches!(
                        dispatch.state,
                        cas_types::VerificationDispatchState::Pending
                            | cas_types::VerificationDispatchState::Claimed
                    ) =>
                {
                    if dispatch.deadline_at <= chrono::Utc::now() {
                        let timed_out = cas_store::timeout_verification_dispatch(
                            &self.cas_root,
                            &req.id,
                            chrono::Utc::now(),
                        )
                        .map_err(|error| McpError {
                            code: ErrorCode::INTERNAL_ERROR,
                            message: Cow::from(format!(
                                "Failed to persist exact verification timeout: {error}"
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
                        return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-34", gate_text::verification_timeout_message(
                            &req.id,
                            required_verification_type(task.task_type),
                            gate_text::VerificationTimeout {
                                dispatch_id: &timed_out.id,
                                waited_mins: None,
                                recovery_action: None,
                            },
                            crate::tools::core::guidance::supervisor_prefix(),
                            crate::tools::core::guidance::caller_prefix(),
                            crate::harness_policy::is_worker_from_env(),
                        )))));
                    }
                    // cas-5c33: a dispatch whose bound proof no longer holds
                    // can never be resolved — `verification action=add`
                    // refuses it — so replaying its id wedges the task
                    // forever. Retire it here and fall through to mint a
                    // fresh cycle bound to the current state.
                    if let Some(repository) = dispatch.repository.as_ref()
                        && let Err(drift) = crate::tools::core::task::lifecycle::repository_proof::verify_repository_proof(
                            repository,
                        )
                    {
                        cas_store::invalidate_verification_dispatch_for_repository_drift(
                            &self.cas_root,
                            &dispatch.id,
                        )
                        .map_err(|error| McpError {
                            code: ErrorCode::INTERNAL_ERROR,
                            message: Cow::from(format!(
                                "Failed to retire the changed repository proof on dispatch {}: {error}",
                                dispatch.id
                            )),
                            data: None,
                        })?;
                        tracing::info!(
                            task_id = %req.id,
                            dispatch_id = %dispatch.id,
                            drift = %drift,
                            "retired a drifted verification dispatch; minting a fresh cycle"
                        );
                    } else {
                        // A dispatch prepared before a merged-content refusal
                        // must not hide that refusal on the next close. Reuse
                        // the read-only integration gate; passing it still
                        // requires this exact dispatch's independent verdict.
                        if close_disposition.requires_delivery_gates()
                            && task.status == TaskStatus::AwaitingMerge
                            && let Err(message) = self.guard_close_merge_state_with_review(
                                task_store.as_ref(),
                                &task,
                                None,
                                if supervisor_override { req.reason.as_deref() } else { None },
                            )
                        {
                            return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, message.to_string())));
                        }
                        let sup_ver = format!("{}verification", crate::tools::core::guidance::supervisor_prefix());
                        let bound_head = dispatch
                            .repository
                            .as_ref()
                            .map(|proof| format!(" Bound head: {}.", proof.head_commit))
                            .unwrap_or_default();
                        return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-34", format!(
                            "⚠️ VERIFICATION REQUIRED\n\nTask {} cannot close until exact pending dispatch {} records its capability-bound verifier or registered supervisor-direct verdict.{} If the bound worker or verifier is unavailable, a registered supervisor can recover without them: {} action=add task_id={} dispatch_id={} status=approved summary=\"...\", then the supervisor must retry ordinary task close; never ask the worker to re-close. {}",
                            req.id, dispatch.id, bound_head, sup_ver, req.id, dispatch.id,
                            crate::cloud::peer_mailbox::verification_answers::RECOVERY
                        )))));
                    }
                }
                Ok(Some(dispatch))
                    if dispatch.state == cas_types::VerificationDispatchState::TimedOut =>
                {
                    return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-34", gate_text::verification_timeout_message(
                        &req.id,
                        required_verification_type(task.task_type),
                        gate_text::VerificationTimeout {
                            dispatch_id: &dispatch.id,
                            waited_mins: None,
                            recovery_action: None,
                        },
                        crate::tools::core::guidance::supervisor_prefix(),
                        crate::tools::core::guidance::caller_prefix(),
                        crate::harness_policy::is_worker_from_env(),
                    )))));
                }
                Ok(_) => {}
            }
        }

        // cas-b269/cas-85fd: urgent stop sets halt_task_work; block close
        // until the worker answers that exchange (or starts a new task).
        //
        // cas-60393 (AwaitingMerge) + cas-3894 (widened to InProgress): a
        // pre-existing halt armed by an EARLIER, unrelated urgent stop must
        // not obstruct re-close of the caller's OWN task. cas-a844 now lets
        // AwaitingMerge restart and clear the halt, but forcing that redundant
        // state transition complicates the merge hand-off. InProgress can hit
        // a genuine *mutual* deadlock, because the documented escape
        // ("start a new task") is itself refused by the verification jail
        // until this very task is closed. The exemption only skips *this*
        // check; the merge/verification/review gates below remain fully
        // authoritative, so a task whose work is not actually done yet still
        // bounces on those, exactly as before. Halt continues to block close
        // for every task/status/assignee the caller does not own as
        // AwaitingMerge or InProgress.
        if let Ok(agent_id) = self.get_agent_id() {
            if let Ok(agent_store) = self.open_agent_store() {
                if let Ok(mut agent) = agent_store.get(&agent_id) {
                    // cas-1145: a halt bound to a task id that was never
                    // created must not strand a healthy worker at close. Keep
                    // the metadata update durable before using the cleared
                    // view for this gate; update failure remains fail-closed.
                    let mut cleared_metadata = agent.metadata.clone();
                    match super::super::stale_close_guard::clear_missing_task_halt(
                        &mut cleared_metadata,
                        task_store.as_ref(),
                    ) {
                        Ok(true) => {
                            let read = agent.clone();
                            let previous_metadata = agent.metadata.clone();
                            agent.metadata = cleared_metadata;
                            if let Err(error) = agent_store.update_if_current(&read, &agent) {
                                agent.metadata = previous_metadata;
                                tracing::warn!(
                                    agent_id = %agent_id,
                                    error = %error,
                                    "cas-1145: failed to persist phantom urgent-halt cleanup; keeping halt"
                                );
                            }
                        }
                        Ok(false) => {}
                        Err(error) => tracing::warn!(
                            agent_id = %agent_id,
                            error = %error,
                            "cas-1145: could not verify urgent-halt task; keeping halt"
                        ),
                    }
                    let halt_exempt = super::super::stale_close_guard::halt_exempt_for_owned_task(
                        task.status,
                        self.caller_is_task_assignee(&task),
                    );
                    // gate[G-36 park integrity]: Work halted (urgent stop)
                    if super::super::stale_close_guard::agent_task_work_halted(&agent.metadata)
                        && !halt_exempt
                    {
                        return Err(McpError {
                            code: ErrorCode::INVALID_PARAMS,
                            message: Cow::from(gate_preflight::refusal_reply(
                                gate_refusals,
                                super::super::stale_close_guard::halt_blocks_task_work_message(
                                    &format!(
                                        "{}task action=close",
                                        crate::tools::core::guidance::caller_prefix()
                                    ),
                                    super::super::stale_close_guard::halt_prompt_id(&agent.metadata),
                                ),
                            )),
                            data: None,
                        });
                    }
                }
            }
        }

        // cas-9fff: refuse silent cross-session epic close when
        // epic_verification_owner is set. Fail closed: unknown caller
        // identity is a rejection (not a fall-through). Callers who need
        // to take over must update epic_verification_owner first (or act
        // as the owner). Prevents a mis-routed director completion prompt
        // from racing the owning supervisor on `task close`.
        // The stranded-branch override can carry a branch verdict for every
        // child in a large epic. Keep that audit payload out of the close
        // critical path: the compact closed row is the durable outcome the
        // caller needs before its MCP deadline, and the full narrative is
        // appended from a detached task after that row commits.
        let mut deferred_epic_override_note = None;
        let mut epic_issue_warning = String::new();
        let mut spec_acceptance_warning = String::new();
        if task.task_type == TaskType::Epic {
            if let Some(authority) = crate::qa_batch::release_close::parent_authority(&self.cas_root, &task.id) {
                if let Some(owner) = task.epic_verification_owner.clone()
                    && let Ok(agents) = self.open_agent_store().and_then(|s| s.list(None).map_err(|e| Self::error(ErrorCode::INTERNAL_ERROR, e.to_string())))
                    && let Some(evidence) = epic_autoclose::dead_owner_adoption(&owner, &agents, chrono::Utc::now(), epic_autoclose::owner_process)
                {
                    task.epic_verification_owner = Some(authority.clone());
                    close_notes.record(&mut task, &format!("Release authority {authority} adopted orphaned epic ownership from {owner}: {evidence}. Review author identity is unchanged."));
                }
            } else if let Some(owner) = task.epic_verification_owner.clone() {
                let acting = self.acting_supervisor();
                let caller_id = acting.as_ref().map(|agent| agent.id.clone()).or_else(|| self.get_agent_id().ok());
                let caller_name = acting.as_ref().map(|agent| agent.name.clone()).or_else(|| std::env::var("CAS_AGENT_NAME").ok());
                let caller_session = acting.as_ref().and_then(|agent| agent.factory_session.clone()).or_else(|| std::env::var("CAS_SESSION_ID").ok());
                // gate[G-37 epic-close integrity]: Epic verification owner gate
                if let Err(msg) = epic_close_owner_gate(
                    &req.id,
                    &owner,
                    caller_id.as_deref(),
                    caller_name.as_deref(),
                    caller_session.as_deref(),
                ) && !self.adopt_dead_owner_epic(&mut close_notes, &mut task, &owner)
                {
                    return Err(McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-37", msg.to_string()))),
                        data: None,
                    });
                }
            }
        }

        // cas-6538 (EPIC cas-1255 — per-task depth speed mode): a `depth=light`
        // task is the feel-driven, fast-iteration path. The close gate skips
        // the verification jail (no `task-verifier` dispatch /
        // `pending_verification` arming). The skip is recorded
        // as a decision note on the task (see `light_skip_decision_note`) so
        // the bypass is auditable.
        //
        // REGRESSION GUARD: this flag is the *only* condition that diverges
        // light from today's behavior. `Deep`/unset rows read back as `Deep`
        // (NULL→Deep, see cas-0344), so every existing close path is byte-for-
        // byte unchanged unless the task was explicitly created `depth=light`.
        //
        // SCOPE: the light skip deliberately does NOT touch the data-state
        // guards (merge-state cas-95ce/cas-762e, uncommitted-work cas-895d,
        // additive-only cas-bc1b). Those verify the work
        // physically exists / is merged — orthogonal to review rigor — and a
        // light task must still satisfy them. It also does not interact with
        // supervisor_override, which is reserved for the documented
        // verification and tmpfs-proof exceptions.
        let depth_light = task.depth == crate::types::TaskDepth::Light;

        // cas-ede8: every factory merge-enforcement gate must bind to the same
        // verified repository. `cas_root.parent()` is only correct for the
        // conventional `<repo>/.cas` layout; nested/custom Cassy roots otherwise
        // make the gates query a non-repository and silently proceed.
        //
        // Cassy also supports non-git stores (including verification-only MCP
        // usage) that never enter factory merge enforcement. Preserve that
        // behavior outside factory mode; once factory enforcement is active,
        // an unresolved repository is a hard rejection.
        let has_recorded_merge_evidence = if task.task_type == TaskType::Epic {
            task.branch.is_some()
                || (task.is_tracking_only_epic() && task.deliverables.work_target.is_some())
        } else {
            task.worktree_id.is_some()
                || task.deliverables.factory_branch_anchor.is_some()
                || task.deliverables.parked_branch.is_some()
                || task
                    .assignee
                    .as_deref()
                    .and_then(|assignee| resolve_system_b_worktree_path(&self.cas_root, assignee))
                    .is_some()
        };
        let factory_merge_enforcement =
            std::env::var_os("CAS_FACTORY_MODE").is_some() && has_recorded_merge_evidence;
        let parent_epic = task_store.get_parent_epic(&req.id).ok().flatten();
        let close_work_target = effective_close_work_target(&task, parent_epic.as_ref());
        // An explicit task work target overrides the factory spawn repo.
        // Resolve once before any merge/reachability query and reuse it. A
        // child whose target still equals its parent's original default is an
        // implicit epic target, so late epic association can retarget the
        // close guard to the live epic lane without overriding a distinct
        // supervisor-selected task target.
        let mut declared_repo_context = match close_work_target.as_ref() {
            Some(target) => {
                match crate::tools::core::task::repo_context::resolve_repo_context(
                    &self.cas_root,
                    target,
                ) {
                    Ok(context) => Some(context),
                    // gate[G-38 park integrity]: Close repo/target resolution fail-closed (repo context, git repository, default branch)
                    Err(message) => return Ok(close_refusal::gate("work_target_gate", "resolve_work_target",
                        gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-38", message)))),
                }
            }
            None => None,
        };
        if let Some(target) = crate::qa_batch::release_close::target(&self.cas_root, &task.id)
            && let Some(context) = declared_repo_context.as_mut()
        {
            context.target_branch = target;
        }
        // GH #2307: a child whose epic target is retired closes against the
        // trunk that already carries its receipt; the persisted target stays.
        if task.task_type != TaskType::Epic
            && task.delivery_mode != cas_types::DeliveryMode::LocalMerge
            && let Some(context) = declared_repo_context.as_mut()
            && let Some(receipt) = req.commit_receipt.as_deref()
                .and_then(|receipt| resolve_task_commit_receipt_sha(&context.repo_root, receipt).ok())
            && let Some(trunk) = task_attribution::published_trunk_for_gone_target(
                &context.repo_root, &context.target_branch, &[receipt.as_str()],
            )
        {
            close_notes.record(&mut task, &format!(
                "decision: target `{}` is retired and receipt {receipt} is on `{trunk}`, so close \
                 measured the delivery there (GH #2307).",
                context.target_branch,
            ));
            context.target_branch = trunk;
        }
        let resolved_close_repo = declared_repo_context
            .as_ref()
            .map(|context| Ok(context.repo_root.clone()))
            .unwrap_or_else(|| resolve_close_gate_repo_root(&self.cas_root));
        let close_repo_verified = resolved_close_repo.is_ok();
        let close_project_root = match resolved_close_repo {
            Ok(repo_root) => repo_root,
            Err(message) if factory_merge_enforcement => {
                return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, message)));
            }
            Err(_) => self
                .cas_root
                .parent()
                .unwrap_or(&self.cas_root)
                .to_path_buf(),
        };

        let close_target = declared_repo_context.as_ref().map(|context| context.target_branch.clone())
            .or_else(|| resolve_close_parent_branch(
                task.worktree_id.as_deref().and_then(|id| self.open_worktree_store().ok()
                    .and_then(|store| store.get(id).ok()).map(|wt| wt.parent_branch)),
                parent_epic.as_ref().and_then(|epic| epic.branch.clone()),
                parent_epic.as_ref().and_then(|epic| epic.deliverables.work_target.as_ref()
                    .map(|target| target.target_branch.clone())),
                &close_project_root,
            ).ok());
        if close_disposition.requires_delivery_gates()
            && task.deliverables.no_delivery_close_intent.is_none()
            && task.task_type != TaskType::Epic
            && task.execution_note.as_deref() != Some("no-code")
            && inline_execution_note.as_deref() != Some("no-code")
            && !no_delivery_declared
            && !report_covered
            && let Some(branch) = task.assignee.as_deref()
                .map(|owner| close_measured_factory_branch(&close_project_root, &task, owner))
                .or_else(|| task_delivery_branch(&close_project_root, &task))
        {
            let local_tip = resolve_branch_sha(&close_project_root, &format!("refs/heads/{}", remote_branch_name(&branch)));
            let is_integrated = || local_tip.as_deref().is_some_and(|local| {
                close_target.as_deref().is_some_and(|target|
                    commit_is_merged_into_parent(&close_project_root, local, target)
                        || commit_tip_tree_reachable_from(&close_project_root, local, target)
                        || commit_patches_cherry_equivalent_on_parent(&close_project_root, local, target))
            });
            let tip = delivery_branch_tip(&close_project_root, &task, &branch);
            if !is_integrated()
                && (tip.is_none() || local_tip.as_deref().is_some_and(|local|
                    unpushed_delivery_tip(&close_project_root, &branch, local, task.delivery_mode).is_some()))
                && let Some(target) = close_target.as_deref()
            {
                fetch_parent_branch_best_effort(&close_project_root, target);
            }
            let source_integrated = is_integrated()
                || req.commit_receipt.as_deref().zip(declared_repo_context.as_ref()).is_some_and(
                    |(receipt, context)| receipt_is_on_target(context, receipt)
                        && self.resolve_live_supervisor_authority().is_ok());
            if let Some(tip) = tip {
                if !source_integrated
                    && let Some(local) = local_tip.as_deref()
                    && let Some(pushed) = unpushed_delivery_tip(&close_project_root, &branch, &local, task.delivery_mode)
                {
                    return Ok(Self::tool_error(crate::gates::tag("G-59", unpushed_delivery_tip_refusal(&branch, &local, Some(&pushed)))));
                }
                if task.status != TaskStatus::AwaitingMerge
                    && task.deliverables.factory_branch_anchor.is_none()
                    && task.deliverables.historical_factory_branch_anchors.is_empty()
                    && task.deliverables.factory_branch_start.as_ref().is_some_and(|start| tip == start.base_sha)
                {
                    return Ok(Self::tool_error(crate::gates::tag("G-59", "Empty delivery: the branch is still at the task's start base.")));
                }
                if !source_integrated && req.commit_receipt.as_deref().is_none_or(|receipt| {
                    !declared_repo_context.as_ref().map(|context| context.target_branch.clone())
                        .or_else(|| resolve_close_gate_default_branch(&close_project_root).ok())
                        .is_some_and(|target| commit_is_merged_into_parent(&close_project_root, receipt, &target))
                }) {
                    req.commit_receipt = Some(tip);
                }
            } else if !source_integrated && let Some(local) = local_tip.as_deref() {
                return Ok(Self::tool_error(crate::gates::tag("G-59", unpushed_delivery_tip_refusal(&branch, local, None))));
            }
        }

        // A start recorded on the preceding parked lane must not prevent
        // an independently proven integrated receipt from reaching close.
        // This only retires stale attribution; it never rebinds a branch or
        // skips the checkout, pre-close, merge, QA or verification gates.
        if let Some(receipt) = req.commit_receipt.as_deref()
            && task.deliverables.factory_branch_start.is_some()
        {
            let lease_history = self.open_agent_store()
                .map_err(|error| error.to_string())
                .and_then(|store| store.get_lease_history(&req.id, None).map_err(|error| error.to_string()))
                .unwrap_or_else(|error| {
                    tracing::warn!(task_id = %req.id, %error,
                        "integrated receipt recovery could not read lease history; using the task-creation window");
                    Vec::new()
                });
            task_attribution::recover_stale_start_for_integrated_receipt(
                &close_project_root, &mut task, receipt, &lease_history,
            );
        }

        // Resolve the worker checkout before the branch target so a degraded
        // close (where Cassy's own root is not inside a repository) can still
        // discover the standalone task's configured or detected trunk from
        // the task-owned System-A/System-B worktree.
        // Gates close as supervisor-authored Decisions, not worker deliveries.
        // Do not resolve or validate an assigned worker checkout for this
        // disposition: a detached, stale, or already-retired worker worktree
        // must not make the supervisor's recorded decision unclosable. Worker
        // delivery dispositions retain the resolution and branch gate below.
        // cas-46c2: once the immutable parked SHA is already on the declared
        // target, a supervisor's override close concerns that merged delivery.
        // The assignee may now be on another task's branch in the same
        // checkout; validating its current branch would reject the old task.
        let supervisor_closing_merged_anchor = declared_repo_context.as_ref().is_some_and(|context| {
            supervisor_merged_anchor_close(
                supervisor_override,
                task.deliverables.factory_branch_anchor.as_deref(),
                &context.repo_root,
                &context.target_branch,
            )
        });
        // cas-258f: an authenticated supervisor's explicit merged receipt
        // identifies this delivery independently of the assignee's mutable
        // checkout. This is repository evidence, not a review-gate waiver:
        // no supervisor_override is needed, and every normal close gate still
        // runs. Workers and unknown/stale callers retain checkout validation.
        let supervisor_closing_merged_receipt = req
            .commit_receipt
            .as_deref()
            .filter(|_| self.resolve_live_supervisor_authority().is_ok())
            .zip(declared_repo_context.as_ref())
            .is_some_and(|(receipt, context)| {
                fetch_parent_branch_best_effort(&context.repo_root, &context.target_branch);
                receipt_is_on_target(context, receipt)
            });
        // cas-9ffa: after request_changes a retired implementer's checkout
        // can belong to another task. A live supervisor may recover the
        // exact pushed correction through its declared WorkTarget instead.
        // This identifies code to lint/park; it never proves integration.
        let retired_receipt = if supervisor_override
            && published_delivery.is_none()
            && !supervisor_closing_merged_receipt
            && !supervisor_closing_merged_anchor
            && origin_remote_configured(&close_project_root)
            && matches!(self.compute_verification_skip_reason(&task, &req),
                VerificationSkipReason::AssigneeInactive { .. } | VerificationSkipReason::AssigneeUnregistered { .. })
        {
            match (declared_repo_context.as_ref(), req.commit_receipt.as_deref()) {
                (Some(context), Some(receipt)) => {
                    // gate[G-39 close-after-merge integrity]: Pushed task receipt rejected (retired implementer recovery)
                    match validate_pushed_task_receipt(&task, context, receipt) {
                        Ok(boundary) => Some(boundary),
                        Err(message) => return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-39", message)))),
                    }
                }
                _ => None,
            }
        } else { None };
        let recovery_branch = retired_receipt.as_ref().map(|(branch, _)| format!("origin/{branch}"));
        let worker_worktree_path = if matches!(close_disposition, TaskCloseDisposition::Decision | TaskCloseDisposition::EvidenceOnly | TaskCloseDisposition::PublishedDelivery)
            || supervisor_closing_merged_anchor
            || supervisor_closing_merged_receipt
            || retired_receipt.is_some()
        {
            None
        } else {
            match self.resolve_worker_worktree_path(&task, declared_repo_context.as_ref()) {
                Ok(path) => path,
                Err(message) => return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, message))),
            }
        };
        if retired_receipt.is_some() {
            let context = declared_repo_context.as_ref().expect("recovery requires WorkTarget");
            match run_declared_pre_close_hook(&task, context, None,
                req.commit_receipt.as_deref(), true)
            {
                Ok(evidence) => task.deliverables.pre_close_hook = Some(evidence),
                Err(message) => return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-41", format!("PRE-CLOSE HOOK FAILED: {message}"))))),
            }
        }
        let standalone_target_repo = if close_repo_verified {
            close_project_root.clone()
        } else {
            worker_worktree_path
                .clone()
                .unwrap_or_else(|| close_project_root.clone())
        };

        // cas-e74c: resolve the work-cycle identity before the later
        // delivery/review gates. cas-a699 needs the same current-cycle
        // boundary used by the delivery and verification gates below.
        // GH #1370: absence must use this task's actual start source, just
        // as branch resolution does for legacy starts recorded before the
        // worker switched away from an earlier parked delivery (GH #1353).
        // A derived ref is not authority: first prove that neither local
        // nor origin recorded source holds this task's or unnamed work.
        // Keep the durable start untouched and use this view only for the
        // explicit no_delivery attempt, in both attribution and measurement.
        let no_delivery_task = no_delivery_declared.then(|| {
            let mut measured = task.clone();
            if let Some(start) = measured.deliverables.factory_branch_start.as_mut()
                && task.assignee.as_deref() == Some(start.assignee.as_str())
                && start.branch == format!("factory/{}", start.assignee)
                && let Some(branch) = worker_task_branch_ref(
                    &close_project_root, &start.assignee, &task.id,
                )
                && no_delivery_source_is_empty_or_sibling_only(&close_project_root, &task)
            {
                start.branch = branch.strip_prefix("origin/").unwrap_or(&branch).to_string();
            }
            measured
        });
        // gate[G-42 park integrity]: Task commit identity resolution
        let mut task_commit_identity = match task_commit_identity_in_repo(
            &close_project_root,
            no_delivery_task.as_ref().unwrap_or(&task),
            cas_store::get_latest_worker_delivery(&self.cas_root, &task.id)
                .ok()
                .flatten()
                .map(|(receipt, _)| receipt.commit_sha),
        ) {
            Ok(identity) => identity,
            Err(message) => return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-42", message)))),
        };
        // An approved proof can be followed by an administrative re-claim
        // before the worker retries close. Keep the exact delivery commits
        // bound to that still-valid dispatch in the identity set so a
        // supervisor-created merge receipt is not mistaken for unrelated
        // history solely because its epoch precedes the newest lease.
        let approved_dispatch = match report_gate.approval() {
            Some(approval) => Some(approval.dispatch.clone()),
            None => cas_store::get_latest_verification_dispatch(&self.cas_root, &task.id)
                .ok()
                .flatten(),
        };
        let approved_verification = match report_gate.approval() {
            Some(approval) => Some(approval.verdict.clone()),
            None => close_cycle_verdict(&self.cas_root, approved_dispatch.as_ref(), None).ok().flatten(),
        };
        include_approved_verification_delivery_commits(
            &mut task_commit_identity,
            &task.id,
            approved_dispatch.as_ref(),
            approved_verification.as_ref(),
        );
        // A supplied commit_receipt is not durable evidence until the close
        // gates accept it. It may still be needed to recognize a delivery
        // from an earlier continuation, though, because the latest lease
        // boundary can postdate that commit. Add it to the identity only when
        // it is the exact tip of the currently assigned factory branch. This
        // preserves the old-cycle attribution rule without treating an
        // arbitrary caller-selected target commit as task-owned.
        if let Some(receipt) = req.commit_receipt.as_deref()
            && let Some(current_tip) =
                current_factory_branch_receipt_for_identity(&close_project_root, &task, receipt)
            && !task_commit_identity
                .known_commits
                .iter()
                .any(|known| known.eq_ignore_ascii_case(&current_tip))
        {
            task_commit_identity.known_commits.push(current_tip);
        }
        let (commit_receipt_window, has_recorded_qa_boundary) = {
            let lease_history = self
                .open_agent_store()
                .ok()
                .and_then(|store| store.get_lease_history(&req.id, None).ok())
                .unwrap_or_default();
            let has_recorded_boundary =
                task_attribution::has_recorded_delivery_boundary(&task, &lease_history);
            let mut window = resolve_task_commit_receipt_window(
                task.created_at,
                &lease_history,
                task_commit_identity.clone(),
            );
            // GH #2270: an operator recovery decision authorizes only a
            // reviewed drop; the drop proof itself still runs.
            if supervisor_override || operator_recovery.as_ref().is_some_and(|decision| decision.waives("G-56"))
                && req.reason.as_deref().is_some_and(|reason| reviewed_delivery_drop_reason(Some(reason)).is_some())
            {
                window.supervisor_override_reason = req.reason.clone();
            }
            (Some(window), has_recorded_boundary)
        };

        // cas-7f60: set when the epic's branch is gone and its children were
        // proven on the default branch; that branch's tip then stands in for
        // the hand-supplied commit_receipt the delivery-tip gate needs.
        let mut gone_epic_branch_receipt: Option<String> = None;
        // cas-c46f: when that tip only stands in, the children's anchors are
        // the deliveries the epic's CI proof must contain.
        let mut epic_ci_deliveries: Vec<String> = Vec::new();
        let mut published_epic_proof = None;
        let mut epic_squash_target = None;
        let mut ops_only_epic_note = None;
        let mut recovered_epic = None;
        // For Epics: Check that all worker branches are merged before verification
        // This ensures epic-level verification runs on the complete merged code
        if task.task_type == TaskType::Epic {
            let target_branch = match declared_repo_context
                .as_ref()
                .map(|context| context.target_branch.clone())
                .or_else(|| task.branch.clone())
            {
                Some(branch) => branch,
                None if close_repo_verified => {
                    match resolve_close_gate_default_branch(&close_project_root) {
                        Ok(branch) => branch,
                        Err(message) if factory_merge_enforcement => {
                            return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, message)));
                        }
                        Err(_) => "master".to_string(),
                    }
                }
                None => "master".to_string(),
            };
            let mut subtasks = task_store.get_subtasks(&req.id).map_err(|error| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(crate::gates::tag("G-125", format!(
                    "epic-close merge gate: failed to read subtasks of {}: {error}", req.id,
                ))),
                data: None,
            })?;
            recovered_epic = declared_repo_context.as_ref().and_then(|_| {
                crate::tools::core::task::repo_context::resolve_removed_epic_worktree_targets(
                    &self.cas_root, &close_project_root, &task, &mut subtasks,
                )
            });
            // GH #2377: unbound spec criteria warn; the close proceeds and its response lists them.
            if let Some(warning) = epic_spec_acceptance::at_close(&self.cas_root, &task, &subtasks) {
                close_notes.record(&mut task, &warning);
                crate::gates::facts::observe_refusal(&self.cas_root, Some(&task.id), &warning);
                spec_acceptance_warning = warning;
            }
            // gate[G-127 epic-close integrity]: Gone epic branch fallback and child retarget
            let published = (task.delivery_mode != cas_types::DeliveryMode::LocalMerge)
                .then(|| epic_autoclose::published_retired_epic_target(
                    &close_project_root, &target_branch, req.commit_receipt.as_deref(), &subtasks,
                ))
                .flatten();
            // Preserve the existing no-receipt recovery for legacy epics.
            let gone = published.as_ref().map(|(branch, _)| branch.clone()).or_else(|| {
                (req.commit_receipt.is_none() && epic_autoclose::children_prove_delivery(&subtasks))
                    .then(|| epic_autoclose::gone_epic_target(&close_project_root, &target_branch))
                    .flatten()
            });
            let (target_branch, gone_epic_branch) = match gone {
                Some(default) => (default, Some(target_branch)),
                None => (target_branch, None),
            };
            let target_branch = crate::qa_batch::release_close::target(&self.cas_root, &task.id)
                .unwrap_or(target_branch);
            let unmerged =
                check_unmerged_epic_branches(&close_project_root, &req.id, &target_branch);
            // gate[G-124 epic-close integrity]: Epic unmerged worker branches (epic-id namespace check)
            if !unmerged.is_empty() {
                let branch_list = unmerged.join("\n  - ");
                let fallback = |message: String| if gone_epic_branch.is_some() { crate::gates::tag("G-127", message) } else { message };
                return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, fallback(crate::gates::tag("G-124", format!(
                    "⚠️ MERGE REQUIRED\n\n\
                    Epic {} has {} unmerged worker branch(es):\n  - {}\n\n\
                    Worker branches must be merged to {} before closing the epic.\n\n\
                    Merge the worker branches:\n\
                    1. Fetch all worker branches from remote\n\
                    2. Merge each branch to {}\n\
                    3. Run tests on the merged code\n\n\
                    After merging, call {tool_prefix}task action=close id={} again.",
                    req.id,
                    unmerged.len(),
                    branch_list,
                    target_branch,
                    target_branch,
                    req.id,
                    tool_prefix = crate::tools::core::guidance::caller_prefix()
                ))))));
            }

            // cas-8f8f: per-child factory-branch merge-state guard for
            // epic close. The check above (`check_unmerged_epic_branches`)
            // operates on the epic's own branch namespace; this gate
            // walks every child task's `factory/<assignee>` branch and
            // rejects when any has stranded commits relative to the
            // epic branch. Bypass-immune (data-state guard, not a
            // review gate). Diagnostic surface for in-flight queries
            // is `mcp__cas__factory action=epic_status id=<epic>`.
            let subtasks = if crate::qa_batch::release_close::parent_authority(&self.cas_root, &task.id).is_some() {
                subtasks.into_iter().map(|mut child| {
                    if let Some(target) = child.deliverables.work_target.as_mut() { target.target_branch = target_branch.clone(); }
                    child
                }).collect()
            } else { subtasks };
            let subtasks = match gone_epic_branch.as_deref() {
                Some(gone) => epic_autoclose::retarget_children(&subtasks, gone, &target_branch),
                None => subtasks,
            };
            let approved_epic_verdict = match cas_store::get_latest_verification_dispatch(&self.cas_root, &task.id) {
                Ok(Some(dispatch)) => close_cycle_verdict(&self.cas_root, Some(&dispatch), None).ok().flatten(),
                Ok(None) => self.open_verification_store().ok()
                    .and_then(|store| store.get_latest_for_task_by_type(&task.id, VerificationType::Epic).ok().flatten())
                    .filter(|row| row.dispatch_id.is_none()),
                Err(_) => None,
            }
            .filter(|row| row.verification_type == VerificationType::Epic && row.status == VerificationStatus::Approved)
            .map(|row| row.id);
            ops_only_epic_note = ops_only_epic_close_note(&task, &subtasks, approved_epic_verdict.as_deref());
            // cas-9452: closed children prove the content reached the epic
            // branch, not the default branch. Release closes carry their own
            // batch receipt, so only a close outside one is measured here.
            let unshipped = if crate::qa_batch::release_close::target(&self.cas_root, &task.id).is_none() {
                let task = recovered_epic.as_ref().unwrap_or(&task);
                let destination = declared_repo_context.as_ref().map(|context| context.target_branch.as_str());
                match epic_shipping(&close_project_root, &task, destination, req.commit_receipt.as_deref()) {
                    EpicShipping::Unshipped { default_branch, commits } => {
                        Some((task.branch.as_deref().unwrap_or(&target_branch), default_branch, commits))
                    }
                    EpicShipping::Shipped { default_branch, squash_receipt: Some(receipt) } => {
                        published_epic_proof = Some(receipt);
                        epic_squash_target = Some(default_branch);
                        None
                    }
                    _ => None,
                }
            } else {
                None
            };
            let epic_gate = match unshipped {
                Some((delivery_branch, default_branch, count)) => EpicCloseGateOutcome::Reject(format!(
                    "⚠️ EPIC NOT SHIPPED\n\n\
                     Epic {} is delivered on `{delivery_branch}`, which carries {count} commit(s) \
                     that `{default_branch}` does not have. Its children are closed because \
                     they merged into that branch, not because the work shipped.\n\n\
                     Merge `{delivery_branch}` into `{default_branch}` (or ship it in a release), \
                     then close the epic again.",
                    req.id
                )),
                None => run_epic_close_merge_gate(
                    &task,
                    &req,
                    &target_branch,
                    &close_project_root,
                    &subtasks,
                ),
            };
            match epic_gate {
                EpicCloseGateOutcome::Proceed => {}
                EpicCloseGateOutcome::ProceedWithNote(note) => {
                    close_notes.record(&mut task, &note);
                }
                // cas-b412: the store fact "every child is terminal" is
                // cheap and checked first. Only then may a live supervisor
                // (authenticated by validate_supervisor_override above) waive
                // the children the budget left unproven. Measured stranded
                // children never reach this arm; they reject below.
                EpicCloseGateOutcome::Incomplete(msg)
                    if supervisor_override
                        && req.stranded_branch_override.is_none()
                        && subtasks.iter().all(Task::is_terminal) =>
                {
                    deferred_epic_override_note = Some(format!(
                        "decision: supervisor override waived the incomplete epic close \
                         check for `{epic_id}`. All {count} child task(s) are terminal in \
                         the task store; no measured child blocked the close. Reason: {reason}\n\
                         Waived gate output follows verbatim:\n{msg}",
                        epic_id = req.id,
                        count = subtasks.len(),
                        reason = req.reason.as_deref().unwrap_or_default().trim(),
                    ));
                }
                EpicCloseGateOutcome::Reject(msg) | EpicCloseGateOutcome::Incomplete(msg) => {
                    // cas-b192: the gate is legitimately unsatisfiable for an
                    // epic whose lanes all landed by squash and were then
                    // refactored. Without a designed door supervisors improvise
                    // one — a real session reached for execution_note=no-code to
                    // escape this block and created a second defect that needed
                    // proof_scope_fix to unwind. The door is explicit,
                    // supervisor-only, and audited, and it only exists once the
                    // gate has actually blocked.
                    let Some(reason) = req.stranded_branch_override.as_deref() else {
                        let msg = crate::gates::tag("G-125", msg);
                        // The refusal was measured against the gone-branch fallback target.
                        let msg = if gone_epic_branch.is_some() { crate::gates::tag("G-127", msg) } else { msg };
                        return Ok(close_refusal::gate("epic_close_merge_gate", "reconcile_child_deliveries",
                            gate_preflight::refusal_reply(gate_refusals, msg)));
                    };
                    // gate[G-126 epic-close integrity]: Epic close override rejected (stranded_branch_override)
                    let narrative = match validate_stranded_branch_override_reason(reason) {
                        Ok(narrative) => narrative,
                        Err(error) => {
                            return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-126", format!(
                                "EPIC CLOSE OVERRIDE REJECTED: {error}"
                            )))));
                        }
                    };
                    accepted_override_codes.push("G-125");
                    let caller = match self.resolve_live_supervisor_authority() {
                        Ok(caller) => caller,
                        Err(error) => {
                            return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-126", match error {
                                SupervisorAuthorityError::Identity(error) => format!(
                                    "EPIC CLOSE OVERRIDE REJECTED: stranded_branch_override requires an authenticated registered supervisor; caller identity could not be resolved ({error})."
                                ),
                                SupervisorAuthorityError::Store(error) | SupervisorAuthorityError::StoreBusy(error) => format!(
                                    "EPIC CLOSE OVERRIDE REJECTED: supervisor authority could not be checked ({error})."
                                ),
                                SupervisorAuthorityError::NotRegistered { caller_id, error } => {
                                    format!(
                                        "EPIC CLOSE OVERRIDE REJECTED: caller `{caller_id}` is not a registered supervisor ({error})."
                                    )
                                }
                                SupervisorAuthorityError::NotLive(caller) => format!(
                                    "EPIC CLOSE OVERRIDE REJECTED: only a live registered supervisor may use stranded_branch_override. Caller `{}` has role {}.",
                                    caller.name, caller.role
                                ),
                            }))));
                        }
                    };
                    // The waived gate output is stored verbatim, but not before
                    // the close commit. A large epic can have dozens of verdicts;
                    // synchronously copying the resulting multi-kilobyte task
                    // notes row made the MCP response miss its 55s deadline
                    // (GH #515). The detached append below is idempotent and runs
                    // only after the Closed row is durable.
                    deferred_epic_override_note = Some(format!(
                        "decision: supervisor `{caller_name}` (role {caller_role}) overrode \
                             the epic stranded-branch gate for `{epic_id}`.\n\
                             Inspection narrative: {narrative}\n\
                             Waived gate output follows verbatim, including every measured \
                             branch verdict:\n{msg}",
                        caller_name = caller.name,
                        caller_role = caller.role,
                        epic_id = req.id,
                    ));
                }
            }
            // Carry the same published boundary through verification and
            // pre-close lint. The task's persisted WorkTarget remains intact.
            if let Some((branch, proof)) = published {
                if let Some(context) = declared_repo_context.as_mut() {
                    context.target_branch = branch;
                }
                published_epic_proof = Some(proof);
            }
            if let Some(gone) = gone_epic_branch.as_deref() {
                gone_epic_branch_receipt = published_epic_proof.clone().or_else(|| {
                    epic_autoclose::default_branch_ref(&close_project_root).and_then(|reference| {
                        resolve_branch_sha(&close_project_root, &format!("{reference}^{{commit}}"))
                    })
                });
                close_notes.record(
                    &mut task,
                    &format!(
                        "decision: epic branch `{gone}` is retired. Close measured the epic and \
                         its children against the default branch `{target_branch}`."
                    ),
                );
            }
            // cas-c46f / cas-0d51: when the epic has no own lane (retired branch
            // or branchless tracking-only epic) and closes without commit_receipt,
            // bind CI to the subtasks' landed deliveries rather than moving main.
            if (gone_epic_branch.is_some() || task.is_tracking_only_epic())
                && req.commit_receipt.is_none()
            {
                let is_full_sha = |sha: &str| {
                    matches!(sha.len(), 40 | 64)
                        && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
                };
                epic_ci_deliveries = subtasks
                    .iter()
                    .filter_map(|child| {
                        if task.is_tracking_only_epic() {
                            [
                                child.deliverables.delivery_pr_merge_commit.as_deref(),
                                child.deliverables.merge_commit.as_deref(),
                                child.deliverables.factory_branch_anchor.as_deref(),
                            ]
                            .into_iter()
                            .flatten()
                            .map(str::trim)
                            .find(|sha| is_full_sha(sha))
                            .map(str::to_string)
                        } else {
                            child.deliverables.factory_branch_anchor.clone()
                        }
                    })
                    .collect();
            }
            // cas-dd56: name the issues the children reference that are
            // still open, so a shipped epic does not leave them behind.
            // Bounded and offline-tolerant; it never blocks the close.
            epic_issue_warning = crate::issue_reconcile::epic_open_issue_warning(
                &subtasks,
                crate::github_issue_attach::default_repo_for(&self.cas_root).as_deref(),
                &crate::issue_reconcile::GhIssueStates::new(crate::issue_reconcile::GH_BUDGET),
            )
            .unwrap_or_default();
        }

        // cas-95ce / cas-4b3f / cas-cf64: per-task close-time merge-state
        // guard. Mirrors the shape of the epic check above, but at the
        // worker scope: when a non-epic task with an assignee is being
        // closed, reject if `factory/<assignee>` carries commits that
        // haven't landed on the real integration target. Runs BEFORE the
        // verification policy and the supervisor override —
        // `supervisor_override=true` cannot skip this guard because it is a
        // data-state check, not a review gate. See
        // `run_factory_branch_merge_gate` for the full skip matrix and EPIC
        // cas-754b for context.
        //
        // cas-cf64 fix (standalone-task backstop gap): cas-4b3f's fix for
        // BUG-close-guard-nonepic-task-targets-main over-corrected in two
        // ways: (a) it exempted Chore/Spike task types from this gate
        // outright, and (b) it skipped the gate entirely whenever no
        // parent-epic branch resolved. Both left a real hole: a standalone
        // Bug/Chore/Spike task that commits real code to
        // `factory/<assignee>` and never merges it closed cleanly — this
        // gate never ran, and the B2 "merge-reality" gate
        // (`check_factory_branch_merge_reality`) only refuses the
        // zero-commit case, so N>0 committed-unmerged commits sailed
        // through untouched.
        //
        // Fix: run this DATA-STATE check unconditionally for every
        // non-epic task with an assignee — dropping the type exemption.
        // Genuine review/docs/zero-commit tasks of ANY type are still
        // unaffected: `count_unmerged_factory_commits` naturally returns 0
        // when `factory/<assignee>` has nothing to strand, so
        // `run_factory_branch_merge_gate` still Proceeds for them exactly
        // as before — "review/docs tasks close on notes alone" holds
        // without needing a type-based carve-out. When no parent epic
        // branch resolves, resolve the REAL integration target
        // (`resolve_standalone_merge_target`: configured
        // `epic_base_branch`, falling back to git's detected default
        // branch) instead of skipping the gate or guessing `"main"`.
        // cas-7efe: single, authoritative parent-branch resolution for
        // every close-time gate below (merge gate, commit-claim gate,
        // additive-only gate, zero-commit gate, diff stat). Resolved once
        // and reused — previously four of these five sites independently
        // resolved via `task.worktree_id -> worktree_store.get(..).parent_branch`
        // with a silent `.unwrap_or_else(|| "main".to_string())` fallback,
        // which on an epic based on a non-`main` branch (e.g. `staging`)
        // evaluated every downstream gate against the wrong branch — the
        // root cause of the ZERO-COMMIT catch-22
        // (BUG-zero-commit-close-gate-catch22.md) and the 110KB diff-stat
        // overflow (BUG-task-close-returns-110kb-diffstat-overflowing-token-limit.md).
        // See `resolve_close_parent_branch` for the resolution order; it
        // never falls back to a bare `"main"` literal.
        let worktree_store_parent_branch = task.worktree_id.as_deref().and_then(|wt_id| {
            self.open_worktree_store()
                .ok()
                .and_then(|store| store.get(wt_id).ok())
                .map(|wt| wt.parent_branch.clone())
        });
        let epic_parent_branch = parent_epic.as_ref().and_then(|p| p.branch.clone());
        let epic_work_target_branch = parent_epic.as_ref().and_then(|p| {
            p.deliverables
                .work_target
                .as_ref()
                .map(|target| target.target_branch.clone())
        });
        let parent_branch_resolution = if let Some(context) = declared_repo_context.as_ref() {
            Ok(context.target_branch.clone())
        } else if close_repo_verified {
            resolve_close_parent_branch(
                worktree_store_parent_branch,
                epic_parent_branch,
                epic_work_target_branch,
                &close_project_root,
            )
        } else {
            resolve_close_parent_branch(
                worktree_store_parent_branch,
                epic_parent_branch,
                epic_work_target_branch,
                &standalone_target_repo,
            )
        };
        let parent_branch_resolution = crate::qa_batch::release_close::target(&self.cas_root, &task.id)
            .map(Ok).unwrap_or(parent_branch_resolution);
        let resolved_parent_branch = match parent_branch_resolution {
            Ok(branch) => branch,
            // A repository-less, non-factory close has no worker checkout and
            // therefore no branch-sensitive delivery gate. Keep that
            // lightweight path available without passing a fake ref to Git.
            Err(_) if !close_repo_verified && worker_worktree_path.is_none() => String::new(),
            Err(message) => return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, message))),
        };
        // gate[G-25 park integrity]: Evidence-only measurement (never-merge proof, workflow paths only)
        let measured_evidence = if let Some(receipt) = evidence_only_receipt.as_ref() {
            match evidence_only::measure(&close_project_root, &task, &resolved_parent_branch, &receipt.reference) {
                Ok(measured) => Some(measured),
                Err(message) => return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-25", format!("EVIDENCE ONLY CLOSE REJECTED: {message}"))))),
            }
        } else { None };

        // A resolved approval owns its exact correction head, even if the
        // previous rejected anchor already landed and its preservation ref
        // still points there. Track only an attributed, receipted pushed fix.
        let mut takeover_head = None;
        let reviewed_delivery = if close_disposition.requires_delivery_gates()
            && task.task_type != TaskType::Epic
            && task.execution_note.as_deref() != Some("no-code")
            // A legacy worktree alone locates a checkout; it does not bind
            // a factory delivery or declare an integration target.
            && (task.deliverables.has_recorded_delivery()
                || task.deliverables.work_target.is_some()
                || req.commit_receipt.is_some())
            && has_delivery_to_measure(&task)
            && (close_repo_verified || worker_worktree_path.is_some())
        {
            let mut reviewed = match verified_delivery::current(&self.cas_root, &task) {
                Ok(reviewed) => reviewed,
                Err(error) => return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, error))),
            };
            let repo = worker_worktree_path.as_deref().unwrap_or(close_project_root.as_path());
            match verified_delivery::landed_takeover(&self.cas_root, repo, &task, &resolved_parent_branch) {
                Ok(Some((dispatch, head))) => {
                    if reviewed.as_ref().is_some_and(|reviewed| reviewed.dispatch == dispatch) {
                        if let Err(error) = cas_store::invalidate_verification_dispatch_for_repository_drift(&self.cas_root, &dispatch) {
                            return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, error.to_string())));
                        }
                        close_notes.record(&mut task, &format!(
                            "Retired superseded candidate dispatch {dispatch}; takeover delivery {head} landed on {resolved_parent_branch} and requires its own verification.",
                        ));
                        reviewed = None;
                    }
                    takeover_head = Some(head);
                }
                Ok(None) => {}
                Err(error) => return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, error))),
            }
            // cas-6c33: retire a review of an unrelated head; this close
            // then answers as a delivery with no reusable verdict.
            if let Some(foreign) = reviewed.as_ref()
                .filter(|reviewed| reviewed.bound_foreign_head(repo, &task, &resolved_parent_branch))
            {
                if let Err(error) = cas_store::invalidate_verification_dispatch_for_repository_drift(&self.cas_root, &foreign.dispatch) {
                    return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, format!(
                        "Cannot retire review dispatch {} bound to unrelated head {}: {error}",
                        foreign.dispatch, foreign.repository.head_commit,
                    ))));
                }
                close_notes.record(&mut task, &format!(
                    "Retired review dispatch {}: its bound head {} carries none of this task's commits and is not on {}.",
                    foreign.dispatch, foreign.repository.head_commit, resolved_parent_branch,
                ));
                reviewed = None;
            }
            if let Some(reviewed) = reviewed.as_ref() {
                match self.track_reviewed_correction(task_store.as_ref(), &task, repo, &resolved_parent_branch, reviewed, commit_receipt_window.as_ref()) {
                    Ok(Some(current)) => task = current,
                    Ok(None) => {}
                    Err(error) => return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, error))),
                }
            }
            reviewed
        } else { None };

        let delivery_branch = task.assignee.as_deref()
            .map(|assignee| close_measured_factory_branch(&close_project_root, &task, assignee))
            .or_else(|| task_delivery_branch(&close_project_root, &task));
        let branch_head = (close_disposition.requires_delivery_gates()
            && !no_delivery_declared
            && task.deliverables.no_delivery_close_intent.is_none()).then(|| {
            (!no_code_task_without_own_commits(&close_project_root, &task, &resolved_parent_branch, req.commit_receipt.as_deref()))
                .then(|| if task.status == TaskStatus::AwaitingMerge {
                    parked_delivery_head(&close_project_root, &task).ok().flatten()
                } else {
                    delivery_branch.as_deref().and_then(|branch| delivery_branch_tip(&close_project_root, &task, branch))
                })
                .flatten()
        }).flatten();
        let integrated_receipt = req.commit_receipt.as_deref().is_some_and(|receipt|
            commit_is_merged_into_parent(&close_project_root, receipt, &resolved_parent_branch));
        let receipt_source = req.commit_receipt.as_deref()
            .and_then(|receipt| resolve_branch_sha(&close_project_root, receipt));
        if branch_head.as_deref().is_some_and(|head|
            !commit_is_merged_into_parent(&close_project_root, head, &resolved_parent_branch)
                && (!integrated_receipt || receipt_source.as_deref().is_some_and(|source|
                    source != head && git_commit_is_ancestor(&close_project_root, source, head)))) {
            if req.commit_receipt.is_some() {
                close_notes.record(&mut task, "Advisory: commit_receipt is informational; the delivery branch tip is used.");
            }
            req.commit_receipt = branch_head.clone();
        }
        let parked_head = (task.status == TaskStatus::AwaitingMerge).then(|| branch_head.clone()).flatten();
        let delivery_receipt = req.commit_receipt.as_deref();
        // cas-a94f: empty attribution alone is ambiguous (cas-6b46). Only
        // an explicit fresh declaration plus positive absence measurements
        // can exempt a helper from delivery gates. Audit notes grant nothing
        // on the next attempt, and no methodology or synthetic receipt is set.
        // gate[G-47 park integrity]: No delivery close rejected (declaration and absence measurement)
        let empty_delivery = if no_delivery_declared {
            if recovery_branch.is_some() || !(close_repo_verified || worker_worktree_path.is_some()) {
                return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-47", "NO DELIVERY CLOSE REJECTED: a verified repository without a recovery delivery is required."))));
            }
            let actor = match self.get_registered_agent_id_read_only()
                .and_then(|id| self.open_agent_store()?.get(&id).map_err(|error|
                    Self::error(ErrorCode::INVALID_REQUEST, error.to_string())))
            {
                Ok(actor) => actor,
                Err(error) => return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-47", format!(
                    "NO DELIVERY CLOSE REJECTED: registered caller required ({error}).")))))
            };
            let passes = match cas_store::list_qa_passes(&self.cas_root, &task.id) {
                Ok(passes) => passes,
                Err(error) => return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-47", format!(
                    "NO DELIVERY CLOSE REJECTED: QA history is unavailable ({error}).")))))
            };
            if passes.iter().any(|pass| !pass.is_withdrawn()) {
                return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-47", "NO DELIVERY CLOSE REJECTED: a recorded QA round still binds this task; a declaration cannot withdraw it."))));
            }
            match cas_store::get_latest_worker_delivery(&self.cas_root, &task.id) {
                Ok(None) => {}
                Ok(Some(_)) => return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-47", "NO DELIVERY CLOSE REJECTED: a worker delivery receipt is recorded.")))),
                Err(error) => return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-47", format!(
                    "NO DELIVERY CLOSE REJECTED: worker delivery history is unavailable ({error}).")))))
            }
            let repo = worker_worktree_path.as_deref().unwrap_or(close_project_root.as_path());
            let measurement = match measure_no_delivery(
                repo, no_delivery_task.as_ref().unwrap_or(&task), &resolved_parent_branch, delivery_receipt,
                commit_receipt_window.as_ref(), actor.role == cas_types::AgentRole::Supervisor,
            ) {
                Ok(measurement) => measurement,
                Err(message) => return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-47", format!(
                    "NO DELIVERY CLOSE REJECTED: {message}")))))
            };
            close_notes.record(&mut task, &format!(
                "No delivery declared by {}: {}. {measurement} QA and factory-branch delivery gates do not apply for this attempt; verification and dirty-work checks remain required.",
                actor.id, req.reason.as_deref().unwrap_or("").trim(),
            ));
            true
        } else {
            false
        };

        // cas-0cd5: the implementer's QA evidence must be valid for the
        // delivered head before the delivery may park for merge (and before
        // its post-merge re-close can finish). Runs ahead of the merge gate
        // so an unevidenced user-facing delivery never parks. A live
        // supervisor's override (already validated above) waives it with a
        // logged reason.
        // cas-38e7: epics no longer need a full-suite journey receipt; the
        // merge queue runs the journeys once.
        let mut registry_upkeep_notices = Vec::new();
        let mut smell_note = None;
        let mut fast_lane_receipt_passed = false;
        let mut visual_park_files = Vec::new();
        if !task.is_terminal()
            && close_disposition.requires_delivery_gates()
            && task.task_type != TaskType::Epic
            && reviewed_delivery.is_none()
            && operator_recovery.is_none()
            && let Err(message) =
                super::super::super::repeat_review::flow_park_refusal(&self.cas_root, &task)
        {
            gate_refusals.push(message);
        }
        if close_disposition.requires_delivery_gates()
            && task.task_type != TaskType::Epic
            && (has_delivery_to_measure(&task) || req.commit_receipt.is_some())
            && !empty_delivery
            && (close_repo_verified || worker_worktree_path.is_some())
        {
            let evidence_repo = if close_repo_verified {
                close_project_root.clone()
            } else {
                worker_worktree_path
                    .clone()
                    .unwrap_or_else(|| close_project_root.clone())
            };
            // cas-bde8 (GH #978): judge only this task's own delivery, the
            // same task-attributed commits the close diff stat reports,
            // measured against the live (origin) target. A reused factory
            // branch otherwise charged an earlier, already-merged task's UI
            // commits to a backend-only task.
            // GH #1144: a batch-squash receipt carries sibling tasks' files;
            // judge this task's recorded delivery anchor instead.
            let squash_anchor = commit_receipt_window.as_ref().and_then(|window| {
                task_attribution::squash_receipt_qa_anchor(
                    &evidence_repo,
                    &resolved_parent_branch,
                    window,
                    &task,
                    req.commit_receipt.as_deref(),
                )
            });
            if let Some(anchor) = squash_anchor.as_deref() {
                close_notes.record(
                    &mut task,
                    &format!(
                        "QA evidence scoped to delivery anchor {anchor}: commit_receipt {} is a batch squash carrying that delivery's paths.",
                        req.commit_receipt.as_deref().unwrap_or("").trim()
                    ),
                );
            }
            let released_head = task.assignee.is_none().then(|| {
                super::super::qa_evidence_gate::delivered_head(
                    &task, &evidence_repo, &resolved_parent_branch, delivery_receipt,
                )
            }).flatten();
            let qa_receipt = squash_anchor.as_deref().or(delivery_receipt)
                .or(released_head.as_deref());
            // An integrated receipt without a recorded
            // boundary owns its own delta, not a creation-time Git window.
            let qa_window = commit_receipt_window.as_ref().filter(|_| has_recorded_qa_boundary);
            let attributed_paths = qa_window.and_then(|window| {
                task_attribution::delivery_own_paths(
                    &evidence_repo,
                    &resolved_parent_branch,
                    window,
                    qa_receipt,
                )
            });
            // cas-5ea7: the hotfix fast lane defers upkeep and QA evidence at
            // park and owes a post-merge receipt instead of the QA evidence gate.
            let fast_lane_stage = fast_lane_gate::classify(
                &mut close_notes, &mut task, &self.cas_root, &evidence_repo,
                &resolved_parent_branch, qa_receipt,
            );
            let rule_head = super::super::qa_evidence_gate::delivered_head(
                &task, &evidence_repo, &resolved_parent_branch, qa_receipt,
            );
            if let Err(message) = self.check_rule_reference_delivery(
                &task,
                &evidence_repo,
                rule_head.as_deref(),
                req.reason.as_deref().unwrap_or(""),
                &resolved_parent_branch,
                TaskCommitAttribution { receipt: qa_receipt, window: commit_receipt_window.as_ref() },
            ) {
                gate_refusals.push(message);
            }
            // cas-d68f: name every symbol the delivery left without a caller.
            // gate[G-169 park as-of]: Delivery leaves symbols without callers (dead-code sweep)
            match dead_code::at_park(&evidence_repo, &resolved_parent_branch, rule_head.as_deref()) {
                Ok(None) => {}
                Ok(Some(note)) => close_notes.record(&mut task, &note),
                Err(message) if supervisor_override => {
                    accepted_override_codes.push("G-169");
                    close_notes.record(&mut task, &format!(
                        "✅ DECISION dead-code sweep waived by supervisor override: {}. Waived refusal: {message}",
                        req.reason.as_deref().unwrap_or("").trim()
                    ));
                }
                Err(message) => gate_refusals.push(crate::gates::tag("G-169", message)),
            }
            if let Some(note) = added_comments::at_park(&evidence_repo, &resolved_parent_branch, rule_head.as_deref()) {
                close_notes.record(&mut task, &note);
                registry_upkeep_notices.push(note);
            }
            let (waits, note) = added_test_smells::at_park(&evidence_repo, &resolved_parent_branch, rule_head.as_deref());
            smell_note = note;
            if let Some(note) = &smell_note {
                close_notes.record(&mut task, note);
            }
            match waits {
                Some(message) if supervisor_override => {
                    accepted_override_codes.push("G-180");
                    close_notes.record(&mut task, &format!(
                        "✅ DECISION added fixed waits waived by supervisor override: {}. Waived refusal: {message}",
                        req.reason.as_deref().unwrap_or("").trim()
                    ));
                }
                Some(message) => gate_refusals.push(message),
                None => {}
            }
            // cas-4b33: journey registry upkeep (G-49) runs as the lane lint
            // and CODEMAP/PRODUCT_OVERVIEW are regenerated at release prep, so
            // park no longer re-judges shared docs (G-50 removed).
            // cas-5d07: a report reaches the operator only as the report the
            // skill describes; not deferred by the fast lane.
            // gate[G-51 park as-of]: Report not ready for the operator (report quality)
            match report_quality::at_park(
                &mut close_notes, &mut task, &evidence_repo,
                &resolved_parent_branch, commit_receipt_window.as_ref(), qa_receipt,
                supervisor_override.then(|| req.reason.as_deref().unwrap_or("")),
            ) {
                Ok(notices) => registry_upkeep_notices.extend(notices),
                Err(message) => gate_refusals.push(crate::gates::tag("G-51", message)),
            }
            let qa_base = qa_window.and_then(|window| {
                let head = super::super::qa_evidence_gate::delivered_head(
                    &task, &evidence_repo, &resolved_parent_branch, qa_receipt,
                )?;
                task_attribution::delivery_base(
                    &evidence_repo, &resolved_parent_branch, window, Some(&head),
                )
            });
            if let Err(message) = super::super::qa_evidence_gate::ledger_preflight(&self.cas_root, &task, false) {
                gate_refusals.push(message);
            }
            let fast_lane_qa = match &fast_lane_stage {
                fast_lane_gate::LaneClose::Off => None,
                fast_lane_gate::LaneClose::Park => {
                    let proof = super::super::qa_evidence_gate::fast_lane_visual_park_gate(
                        &self.cas_root, &task, &evidence_repo, &resolved_parent_branch,
                        qa_receipt, attributed_paths.as_deref(), qa_base.as_deref(),
                    );
                    if proof.is_ok() {
                        close_notes.record(&mut task, "FAST LANE: QA evidence is deferred to the post-merge receipt.");
                    }
                    Some(proof.map_err(|message| crate::gates::tag("G-53", message)))
                }
                fast_lane_gate::LaneClose::Merged { .. } => {
                    let ledger = crate::config::Config::load(&self.cas_root)
                        .map(|config| crate::config::resolved_factory_artifact_paths(
                            &self.cas_root, config.factory().artifacts_root.as_deref(),
                        ).task_dirs(&task.id)[0].join("LEDGER.md"))
                        .unwrap_or_default();
                    match self.fast_lane_receipt_gate(
                        &mut close_notes, &mut task, &fast_lane_stage, &evidence_repo,
                        &resolved_parent_branch, &ledger,
                    ) {
                        fast_lane_gate::ReceiptGate::Passed => {
                            fast_lane_receipt_passed = true;
                            Some(Ok(super::super::qa_evidence_gate::DeliveryEvidence::default()))
                        }
                        // gate[G-54 close-after-merge as-of]: Fast-lane post-merge receipt (pending, failed, unreadable, revert needed, walk failed)
                        fast_lane_gate::ReceiptGate::Hold(message) => Some(Err(crate::gates::tag("G-54", message))),
                        fast_lane_gate::ReceiptGate::Failed(message) => {
                            // A failed receipt/revert requires a new source delivery;
                            // ordinary post-merge upkeep remains supervisor-owned.
                            let actor = self.get_agent_id().unwrap_or_else(|_| "cassy".into());
                            let recovery = super::super::merge_close::return_merged_delivery_for_source_fix(
                                &self.cas_root, &actor, &task, &evidence_repo,
                                &resolved_parent_branch, &message,
                            ).unwrap_or_else(|error| format!("Cassy could not return task {} for its source fix ({error}); run task action=request_changes id={}.", task.id, task.id));
                            gate_refusals.push(crate::gates::tag("G-54", format!("{message}\n\n{recovery}")));
                            return Ok(Self::tool_error(gate_preflight::park_reply(gate_refusals)));
                        }
                    }
                }
            };
            // gate[G-53 park as-of]: QA evidence rejected (implementer evidence bundle, pair coverage, batch deferral)
            match fast_lane_qa.unwrap_or_else(|| super::super::qa_evidence_gate::qa_evidence_close_gate_for_paths(
                &self.cas_root,
                &task,
                &evidence_repo,
                &resolved_parent_branch,
                qa_receipt,
                attributed_paths.as_deref(),
                qa_base.as_deref(),
            ).map_err(|message| crate::gates::tag("G-53", message))) {
                Ok(evidence) => {
                    visual_park_files = evidence.visual_files;
                    for note in evidence.notes {
                        close_notes.record(&mut task, &note);
                    }
                }
                Err(message) if task.task_type != TaskType::Epic
                    && crate::gates::codes_in(&message).contains(&"G-53")
                    && !crate::gates::codes_in(&message).contains(&"G-171") => {
                    close_notes.record(&mut task, &format!("Advisory: {message}"));
                    registry_upkeep_notices.push(message);
                }
                Err(message) if supervisor_override => {
                    accepted_override_codes.push("G-53");
                    if crate::gates::codes_in(&message).contains(&"G-171") {
                        accepted_override_codes.push("G-171");
                    }
                    close_notes.record(
                        &mut task,
                        &format!(
                            "✅ DECISION QA evidence gate waived by supervisor override: {}. Waived refusal: {message}",
                            req.reason.as_deref().unwrap_or("").trim()
                        ),
                    );
                }
                Err(message) => gate_refusals.push(message),
            }
        }

        // GH #2270: the operator decision covers only measured non-Tier-2
        // deliveries; an unmeasurable tier keeps every check.
        let operator_recovery_below_tier_two = operator_recovery.is_some()
            && super::super::review_tier::tier_for_delivery(&task, &close_project_root).is_some_and(|decision| {
                decision.tier != super::super::review_tier::VerificationTier::Adversarial
            });
        if close_disposition.requires_delivery_gates()
            && task.task_type != TaskType::Epic
            // Renew the explicit review before handing this delivery to merge.
            // QA and content gates above still run before requesting it.
            && renew_expired_task_dispatch.is_none()
            && (has_delivery_to_measure(&task) || req.commit_receipt.is_some())
            && !empty_delivery
            && (close_repo_verified || worker_worktree_path.is_some())
        {
            let mut merge_outcome = run_factory_branch_merge_gate_for_delivery(
                &task,
                &req,
                &resolved_parent_branch,
                &close_project_root,
                TaskCommitAttribution {
                    receipt: req.commit_receipt.as_deref(),
                    window: commit_receipt_window.as_ref(),
                },
                recovery_branch.as_deref(),
            );
            if crate::cloud::peer_mailbox::train_parks::host_worker(&self.cas_root,&task).is_some()
                && matches!(merge_outcome, MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_))
            {
                if let MergeStateGateOutcome::ProceedWithNote(note) = &merge_outcome { close_notes.record(&mut task,note); }
                merge_outcome = MergeStateGateOutcome::Reject("MERGE REQUIRED\n\nWorker-host delivery requires its train owner's verification and close, including work already integrated into the target.".into());
            }
            match merge_outcome {
                MergeStateGateOutcome::Proceed => {}
                // cas-e74c: the delivery is proven integrated (or nothing on
                // the lane belongs to this task) — record the residue note
                // on the task and let the close continue.
                MergeStateGateOutcome::ProceedWithNote(note) => {
                    close_notes.record(&mut task, &note);
                }
                MergeStateGateOutcome::Unresolved(message) => {
                    gate_refusals.push(if message.ends_with("\n\n[G-56]") || message.ends_with("\n\n[G-55]") {
                        message
                    } else {
                        crate::gates::tag("G-55", message)
                    });
                    return Ok(Self::tool_error(gate_preflight::park_reply(gate_refusals)));
                }
                MergeStateGateOutcome::HistoricalDeliveryRejection(message) => {
                    // A reverted or unproven batch remains a historical
                    // reconciliation failure. Keep its existing lifecycle;
                    // its worker branch is not a new merge candidate.
                    gate_refusals.push(crate::gates::tag("G-55", message));
                    return Ok(Self::tool_error(gate_preflight::park_reply(gate_refusals)));
                }
                MergeStateGateOutcome::Reject(msg) => {
                    // MERGE REQUIRED is the park these refusals stand in front
                    // of; anything else this outcome carries is another refusal.
                    if !gate_refusals.is_empty() && !gate_preflight::is_merge_handoff(&msg) {
                        gate_refusals.push(msg.clone());
                    }
                    // Only a mergeable delivery may enter the merge queue.
                    // The merge-state gate has refreshed origin; measure that
                    // live target rather than a stale local train branch.
                    let measured_branch = recovery_branch.clone().or_else(|| {
                        task.assignee.as_deref().map(|assignee| {
                            close_measured_factory_branch(&close_project_root, &task, assignee)
                        }).or_else(|| task_delivery_branch(&close_project_root, &task))
                    });
                    let conflict_refusal = measured_branch.as_deref().and_then(|branch| {
                        match factory_branch_merge_conflict_paths(
                            &close_project_root, &resolved_parent_branch, branch,
                        ) {
                            Ok(paths) if paths.is_empty() => None,
                            Ok(paths) => Some(format!(
                                "PARK REFUSED: {branch} conflicts with {resolved_parent_branch}; conflicting paths: {}.\n\nAlternative: run `git merge {}` on {branch}, resolve and commit the conflicts, then close task {} again.",
                                paths.iter().map(|path| crate::worktree::GitOperations::visible_git_label(path)).collect::<Vec<_>>().join(", "),
                                freshest_target_ref(&close_project_root, &resolved_parent_branch), task.id,
                            )),
                            Err(error) => Some(format!(
                                "PARK REFUSED: cannot prove {branch} merges into {resolved_parent_branch}: {error}. No park was recorded.",
                            )),
                        }
                    });
                    let merge_conflicted = conflict_refusal.is_some();

                    // cas-627f: a worker looping `close` before the
                    // supervisor merges (the documented #1 worker failure
                    // mode) used to re-run `park_task_awaiting_merge` on
                    // EVERY retry — appending a duplicate audit note to
                    // `task.notes` and emitting a duplicate
                    // `WorkerVerificationBlocked` close-rejection activity
                    // event each time, unboundedly. Park (and record the
                    // rejection activity) only the first time a task
                    // transitions into `AwaitingMerge`; once it's already
                    // parked, a retry gets the same rejection message unless
                    // a new branch tip requires the delivery anchor to move.
                    let anchor = measured_branch.as_deref()
                        .and_then(|branch| delivery_branch_tip(&close_project_root, &task, branch));
                    // A parked delivery already integrated into the target has
                    // nothing left to merge. Reject also carries content
                    // refusals (G-56 dropped, unverifiable, review rejected):
                    // keep that decision, whether the source refs were cleaned
                    // up (re-parking would replace it with a missing-source
                    // error) or still exist (re-parking would confirm the park
                    // and answer COMMITTED while changing nothing).
                    if (anchor.is_none() || !is_merge_handoff(&msg))
                        && task.status == TaskStatus::AwaitingMerge
                        && task.deliverables.factory_branch_anchor.as_deref().is_some_and(|anchor| {
                            commit_is_merged_into_parent(
                                &close_project_root, anchor, &resolved_parent_branch,
                            )
                        })
                    {
                        if !gate_refusals.is_empty() {
                            return Ok(Self::tool_error(gate_preflight::park_reply(gate_refusals)));
                        }
                        return Ok(Self::tool_error(msg));
                    }
                    // cas-44e93: the merge reads the pushed branch, so a
                    // commit origin lacks can never be the delivery anchor.
                    // The anchor checks below judge a pushed tip, so they wait
                    // for the push; the tip's receipts can be read already.
                    // gate[G-59 park integrity]: Unpushed delivery tip (close refused at park)
                    let unpushed_refusal = measured_branch.as_deref().zip(anchor.as_deref()).and_then(|(branch, tip)| {
                        let pushed = unpushed_delivery_tip(&close_project_root, branch, tip, task.delivery_mode);
                        (pushed.is_some() || never_pushed_delivery_branch(&close_project_root, branch, task.delivery_mode))
                            .then(|| crate::gates::tag("G-59", unpushed_delivery_tip_refusal(branch, tip, pushed.as_deref())))
                    });
                    let tip_is_pushed = unpushed_refusal.is_none();
                    gate_refusals.extend(unpushed_refusal);
                    if let Some(tip) = anchor.as_deref()
                        && let Some(error) = gate_allocations::claim_refusal(
                            &close_project_root, task_store.as_ref(), &task, &resolved_parent_branch, tip,
                        )
                    {
                        gate_refusals.push(crate::gates::tag("G-160", error));
                    }
                    let mut parking = task.clone();
                    let park_anchor = anchor.clone();

                    if let Some(refusal) = conflict_refusal {
                        if task.status == TaskStatus::AwaitingMerge
                            && !task.deliverables.merge_conflicted
                        {
                            self.mark_awaiting_merge_conflicted(task_store.as_ref(), &task.id);
                        }
                        gate_refusals.push(crate::gates::tag("G-55", refusal));
                        return Ok(Self::tool_error(gate_preflight::park_reply(gate_refusals)));
                    }
                    // Focused-test receipts at this
                    // exact tip, read (never run) while the worker can still
                    // fix them; cas-d6eb: the blast-radius module check before
                    // parking locks the proof scope.
                    // Proof follows the accepted delivery boundary. An
                    // unattributed continuation cannot borrow its own receipt
                    // to prove the retained checkpoint. A genuine restoration
                    // merge has already advanced that boundary to the tip.
                    let receipt_tip = if tip_is_pushed && gate_refusals.is_empty() {
                        park_anchor.as_deref()
                    } else { anchor.as_deref() };
                    if (task.status != TaskStatus::AwaitingMerge
                        || !tip_is_pushed
                        || park_anchor != task.deliverables.factory_branch_anchor)
                        && let Some(tip) = receipt_tip
                        && let Some(window) = commit_receipt_window.as_ref()
                        && let Some(paths) =
                            task_attribution::paths(&close_project_root, &resolved_parent_branch, window, Some(tip))
                    {
                        let mut receipt_refusals = receipt_scope::park_refusals(
                            &self.cas_root,
                            worker_worktree_path.as_deref().unwrap_or(close_project_root.as_path()),
                            &task,
                            &paths,
                            tip,
                            &resolved_parent_branch,
                            task_attribution::range_bounds(
                                &close_project_root, &resolved_parent_branch, window, Some(tip),
                            ).as_deref(),
                        );
                        receipt_refusals.retain(|diagnostic| {
                            if crate::gates::codes_in(diagnostic).iter()
                                .any(|code| matches!(*code, "G-61" | "G-167" | "G-168"))
                            {
                                parking.notes.push_str(&format!("\n\nAdvisory: {diagnostic}"));
                                registry_upkeep_notices.push(diagnostic.clone());
                                false
                            } else {
                                true
                            }
                        });
                        gate_refusals.extend(receipt_refusals);
                    }
                    // Every park must make cited proof portable before a peer
                    // verifier can be asked to review the delivery (cas-dae1).
                    let evidence_warning = if gate_refusals.is_empty() {
                        let mut evidence_task = task.clone();
                        evidence_task.deliverables.parked_close_reason = req.reason.clone();
                        match crate::artifacts::proof::publish_park_evidence(
                            &self.cas_root, &evidence_task,
                            worker_worktree_path.as_deref().unwrap_or(close_project_root.as_path()),
                            &visual_park_files,
                        ) {
                            Ok(warning) => warning,
                            Err(refusal) => {
                                gate_refusals.push(refusal);
                                None
                            }
                        }
                    } else { None };
                    if !gate_refusals.is_empty() {
                        return Ok(Self::tool_error(gate_preflight::park_reply(gate_refusals)));
                    }
                    if task.status == TaskStatus::AwaitingMerge
                        && is_merge_handoff(&msg)
                        && let Some(branch) = task.deliverables.parked_branch.as_deref().or(measured_branch.as_deref())
                        && self.resolve_live_supervisor_authority().is_ok()
                        && !cas_store::has_active_verification_dispatch(&self.cas_root, &task.id)
                            .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?
                    {
                        let prefix = crate::tools::core::guidance::caller_prefix();
                        let command = format!("{prefix}factory action=worktree_merge id={branch} task_id={}", task.id);
                        return Ok(close_refusal::gate(
                            "worktree_merge_required",
                            &command,
                            format!("Task {} is already parked. To start merge admission, run `{command}`.", task.id),
                        ));
                    }
                    drop(_phase);
                    let allocation_warning = measured_branch.as_deref().zip(park_anchor.as_deref())
                        .and_then(|(branch, tip)| gate_allocations::check(
                            &close_project_root, task_store.as_ref(), &task, &resolved_parent_branch, tip,
                        ).err().map(|warning| format!("WARNING: {branch}: {warning}")));
                    if let Some(warning) = &allocation_warning {
                        parking.notes.push_str(&format!("\n\n{warning}"));
                    }
                    // cas-289b: carry this machine's passing receipts at the
                    // parked tip, so a close on another machine can count them.
                    let portable = exported_test_receipts(
                        &self.cas_root,
                        worker_worktree_path.as_deref().unwrap_or(close_project_root.as_path()),
                        receipt_tip,
                        &resolved_parent_branch,
                    );
                    if !portable.is_empty() {
                        parking.deliverables.test_receipts = portable.clone();
                    }
                    if task.status != TaskStatus::AwaitingMerge {
                        // cas-00eb: a commit-time anchor recorded earlier in
                        // this cycle survives the park (`record_park`). When
                        // the measured tip descends from it through this
                        // task's own commits only, the tip is the delivery:
                        // advance first, so the park and its
                        // merge request all name the tip.
                        // cas-4b3f: snapshot the factory branch's current
                        // tip so later retries anchor to THIS task's own
                        // commit range, not whatever HEAD drifts to if a
                        // second task starts on the same branch.
                        #[cfg(any(test, feature = "test-support"))]
                        lifecycle_race_hook::fire_before_park(&task.id);
                        if let Err(error) = self.park_task_awaiting_merge(
                            task_store.as_ref(),
                            &parking,
                            &task,
                            &close_snapshot,
                            "MERGE REQUIRED",
                            &msg,
                            anchor.clone(),
                            false,
                            measured_branch.clone(),
                            req.reason.as_deref(),
                            ParkSource::Delivery,
                        ) {
                            return Ok(Self::tool_error(format!("PARK REFUSED: {error}")));
                        }
                    } else {
                        // GH #744 / #743: a worker may push again after the
                        // first park. Re-anchor before the retry returns its
                        // merge-required refusal so the queued request and
                        // supervisor status describe the current tip.
                        // cas-e571: evidence publication only appended notes.
                        let current = task_store.get(&task.id).ok()
                            .filter(|current| same_except_close_audit(&task, current));
                        if let Err(error) = self.advance_awaiting_merge_anchor(
                            task_store.as_ref(),
                            current.as_ref().unwrap_or(&task),
                            &close_project_root,
                            &resolved_parent_branch,
                            anchor.as_deref(),
                        ) {
                            return Ok(Self::tool_error(format!("PARK REFUSED: {error}")));
                        }
                        // The advanced anchor keeps this machine's fresh receipts.
                        keep_fresh_test_receipts(task_store.as_ref(), &task.id, portable);
                        // A fully checked same-tip retry confirms the existing
                        // durable park without writing another anchor or cycle.
                        // Do not borrow a changed or unreadable task snapshot.
                        if let Some(parked) = current.as_ref()
                            && anchor.as_deref().zip(parked.deliverables.factory_branch_anchor.as_deref())
                                .is_some_and(|(tip, recorded)| tip == recorded)
                        {
                            crate::tools::service::mutation_receipt::task_disposition_committed(
                                &task.id,
                                &format!("task `{}` parked awaiting_merge on {} at {}", task.id,
                                    parked.deliverables.parked_branch.as_deref().unwrap_or("recorded delivery branch"),
                                    anchor.as_deref().expect("checked unchanged park anchor")),
                            );
                        }
                    }

                    // cas-0b77: where CI runs only on a pull request, park starts it.
                    if tip_is_pushed
                        && task.delivery_mode == cas_types::DeliveryMode::PushBranch
                        && !resolved_parent_branch.is_empty()
                        && let (Some(branch), Some(tip)) = (measured_branch.as_deref(), anchor.as_deref())
                    {
                        park_pr::open_in_background(
                            close_project_root.clone(),
                            task.title.clone(),
                            remote_branch_name(branch).to_string(),
                            tip.to_string(),
                            remote_branch_name(&resolved_parent_branch).to_string(),
                        );
                        // A park opens no QA round; the required check still needs its status.
                        crate::qa_pass::github_gate::publish_not_required(&self.cas_root, &close_project_root, tip);
                    }
                    if let Some(worker) = crate::cloud::peer_mailbox::train_parks::host_worker(&self.cas_root,&task) {
                        if self.get_agent_id()? != worker.id { return Err(Self::error(ErrorCode::INVALID_REQUEST,crate::gates::tag("G-113","Only the registered host worker may publish its park"))); }
                        if let Err(error) = crate::cloud::peer_mailbox::train_parks::publish_ready(&self.cas_root,&task,&worker) {
                            let mut reply = Self::tool_error(format!("Delivery is parked, but its owner notification is not durable: {error}. The close journal retains publication for daemon recovery; do not close again. code=park_publication_failed"));
                            reply.structured_content = Some(serde_json::json!({
                                "code": "park_publication_failed", "task_id": task.id,
                                "mutation_outcome": "COMMITTED",
                            }));
                            return Ok(reply);
                        }
                    }
                    let qa_anchor = anchor.clone();
                    // G7 never refuses a park: snapshot the attributed delivery.
                    let impact_warning = qa_anchor.as_deref().and_then(|head| {
                        self.attach_delivery_qa_impact(&task, &close_project_root,
                            &resolved_parent_branch, head).err()
                    }).map(|error| format!("\nWARNING: authoritative QA impact unavailable (non-blocking): {error:#}"))
                        .unwrap_or_default();
                    // Supervisors keep the full text: it names their exits.
                    let msg = if crate::harness_policy::is_worker_from_env() {
                        gate_text::parked_reply(&msg, qa_anchor.as_deref(), measured_branch.as_deref(), &resolved_parent_branch)
                    } else {
                        msg
                    };
                    let msg = format!("{msg}{impact_warning}{}", evidence_warning.unwrap_or_default());
                    let msg = match allocation_warning {
                        Some(warning) => format!("{msg}\n\n{warning}"),
                        None => msg,
                    };
                    // The code would count this accepted park as a refusal.
                    let msg = match &smell_note {
                        Some(note) => format!("{msg}\n\n{}", note.trim_end_matches("\n\n[G-180]")),
                        None => msg,
                    };
                    let artifacts_root = self.load_config().factory().artifacts_root;
                    let msg = gate_text::upkeep_receipt(&self.cas_root,
                        artifacts_root.as_deref(), &task.id, "park", msg, &registry_upkeep_notices);
                    let msg = accepted_override_codes.iter().fold(msg, |message, code|
                        crate::gates::override_tag(code, message));
                    // Preserve the legacy error-shaped reply while naming
                    // this successful committed park for outcome consumers.
                    let mut reply = Self::tool_error(msg);
                    reply.structured_content = Some(serde_json::json!({
                        "code": "parked_awaiting_merge", "mutation_outcome": "COMMITTED",
                        "task_id": task.id,
                    }));
                    return Ok(reply);
                }
            }
            if !gate_refusals.is_empty() {
                return Ok(Self::tool_error(gate_preflight::park_reply(gate_refusals)));
            }

            // Exact approved B must land, even when legacy branch selection
            // or patch-equivalence admitted its earlier merged anchor A.
            if let Some(reviewed) = reviewed_delivery.as_ref()
                && let Some(refusal) = reviewed.merge_refusal(&self.cas_root, &close_project_root, &task, &resolved_parent_branch, req.commit_receipt.as_deref())
            {
                return Ok(Self::tool_error(refusal));
            }
        }
        if !gate_refusals.is_empty() {
            return Ok(Self::tool_error(gate_preflight::park_reply(gate_refusals)));
        }

        // cas-87e7 (GH #382): a child delivery that is already proven on an
        // epic's declared integration branch is the authority to advance the
        // epic base.  The worker is not selecting a merge target here: the
        // parent epic declared both refs, and the ordinary merge gate above
        // already accepted this delivery.  Advancement is deliberately
        // best-effort.  A network failure, concurrent pusher, or divergent
        // epic must never turn a valid child close back into a deadlock; each
        // outcome is instead preserved on the child's audit trail.
        if close_disposition.requires_delivery_gates()
            && task.task_type != TaskType::Epic
            && close_repo_verified
            && let Some(epic) = parent_epic.as_ref()
            && !epic.is_terminal()
            && let (Some(epic_branch), Some(target)) = (
                crate::tools::core::task::repo_context::effective_epic_branch(epic),
                epic.deliverables.work_target.as_ref(),
            )
        {
            let integration_branch = target.target_branch.trim();
            let delivery_proven_on_integration = resolved_parent_branch == integration_branch
                || req.commit_receipt.as_deref().is_some_and(|receipt| {
                    commit_receipt_window.as_ref().is_some_and(|window| {
                        validate_task_commit_receipt(
                            &close_project_root,
                            receipt,
                            integration_branch,
                            window,
                        )
                        .is_ok()
                    })
                });
            if delivery_proven_on_integration {
                if let Some(note) = advance_clean_epic_after_child_integration(
                    &close_project_root,
                    &epic.id,
                    epic_branch,
                    integration_branch,
                    epic.deliverables.epic_branch_origin.as_ref(),
                ) {
                    close_notes.record(&mut task, &note);
                }
            }
        }

        // A trusted fast-lane receipt replaces batch QA, never its own approval.
        let depth_light = depth_light && !fast_lane_receipt_passed && !report_covered;
        // Check verification status if enabled
        let is_factory_worker = crate::harness_policy::is_worker_from_env()
            && std::env::var("CAS_FACTORY_MODE").is_ok();
        let verification_enabled = verification_configured
            && (report_covered
                || if task.task_type == TaskType::Epic {
                    if is_supervisor_from_env() {
                        policy.epic_required()
                    } else {
                        true
                    }
                } else {
                    policy.task_required()
                });

        // Classify before orphan recovery: losing the implementer's session
        // cannot waive an enforcement delivery's own adversarial review.
        let delivery_verification_tier = (verification_enabled
            && !depth_light
            && close_disposition.requires_delivery_gates())
        .then(|| super::super::review_tier::tier_for_delivery(&task, &close_project_root))
        .flatten();
        let tier_two = delivery_verification_tier.as_ref().is_some_and(|decision| {
            decision.tier == super::super::review_tier::VerificationTier::Adversarial
        });

        let assignee_state = self.compute_verification_skip_reason(&task, &req);
        let skip_reason = if close_disposition == TaskCloseDisposition::PublishedDelivery {
            VerificationSkipReason::AlreadyShipped
        } else if close_disposition == TaskCloseDisposition::Decision {
            VerificationSkipReason::SupervisorDecision
        } else if close_disposition == TaskCloseDisposition::EvidenceOnly {
            VerificationSkipReason::SupervisorEvidenceOnly
        } else if !close_disposition.requires_delivery_gates() {
            VerificationSkipReason::SupervisorNegativeResult
        } else if verification_enabled && is_supervisor_from_env() && !in_cassy_merge_close()
            && req.supervisor_override.unwrap_or(false)
        {
            VerificationSkipReason::SupervisorBypass
        } else {
            VerificationSkipReason::None
        };
        // Orphan/supervisor convenience may not erase an explicit current
        // proof cycle. Once a typed dispatch exists, only its exact verdict or
        // named supervisor-direct recovery can authorize close.
        // A covered report is never skipped, sampled or recovered: its gate
        // read the dispatch and verdict once, so these probes are uncovered-only.
        let exact_dispatch_allows_skip = !report_covered && matches!(
            cas_store::get_latest_verification_dispatch(&self.cas_root, &req.id),
            Ok(None)
                | Ok(Some(cas_types::VerificationDispatch {
                    state: cas_types::VerificationDispatchState::Invalidated,
                    ..
                }))
        );
        // GH #2226/#2244: the prescribed historical override must not loop
        // merely because a completed reviewer failed before giving a verdict.
        // Only the exact recorded delivery already on its target can recover;
        // pending/rejected reviews and unintegrated work retain their authority.
        let historical_error_recovery = (verification_enabled
            && !report_covered
            && matches!(skip_reason, VerificationSkipReason::SupervisorBypass)
            && close_disposition.requires_delivery_gates()
            && task.task_type != TaskType::Epic)
        .then(|| {
            let actor = self.resolve_live_supervisor_authority().ok()?;
            let receipt = resolve_task_commit_receipt_sha(&close_project_root, req.commit_receipt.as_deref()?).ok()?;
            let anchor = resolve_task_commit_receipt_sha(&close_project_root, task.deliverables.factory_branch_anchor.as_deref()?).ok()?;
            if receipt != anchor || !commit_is_merged_into_parent(&close_project_root, &receipt, &resolved_parent_branch) {
                return None;
            }
            let (dispatch, prior) = cas_store::current_verification(&self.cas_root, &task.id).ok()?;
            let prior = prior.filter(|row| row.status == VerificationStatus::Error)?;
            if dispatch.is_some_and(|d| d.state != cas_types::VerificationDispatchState::Resolved) {
                return None;
            }
            Some((actor.id, receipt, prior))
        }).flatten();
        if let Some((actor, receipt, prior)) = &historical_error_recovery {
            close_notes.record(&mut task, &format!(
                "Historical integrated-delivery recovery: supervisor {actor} audited {receipt} on {resolved_parent_branch} after Error {} (dispatch {}). Original Error retained; no pre-merge approval created. Reason: {}",
                prior.id, prior.dispatch_id.as_deref().unwrap_or("legacy"), req.reason.as_deref().unwrap_or_default(),
            ));
        }
        // Legacy errors also retain their authority when no typed dispatch exists.
        let skip_verification = !report_covered && (published_delivery.is_some() || historical_error_recovery.is_some()
            || skip_reason.is_skip() && exact_dispatch_allows_skip
            && self.open_verification_store().is_ok_and(|store| {
                store.get_latest_for_task(&req.id).is_ok_and(|latest| latest.is_none_or(|row| {
                    row.dispatch_id.is_some()
                        || matches!(row.status, VerificationStatus::Approved | VerificationStatus::Skipped)
                }))
            }));

        if skip_verification && !depth_light && matches!(skip_reason, VerificationSkipReason::SupervisorBypass) {
            accepted_override_codes.push("G-68");
        }

        // Also allow supervisor to skip verification jail when they are the
        // task assignee for a non-epic task (fixes supervisor self-close deadlock).
        let supervisor_is_assignee = is_supervisor_from_env()
            && task.task_type != TaskType::Epic
            && self.caller_is_task_assignee(&task);

        // cas-6538: `depth_light` short-circuits the verification jail. The
        // jail arms `pending_verification=true` and demands a `task-verifier`
        // verdict before close; light tasks skip it entirely. For `Deep`/unset
        // (`!depth_light`) the condition is unchanged, so the jail arms exactly
        // as today.
        // cas-1b4d: a migration delivery under an open rapid-response window
        // keeps every gate and also needs the operator's human review.
        if close_disposition.requires_delivery_gates()
            && let Some(refusal) = crate::rapid_response::migration_review_refusal(&self.cas_root, &task)
        {
            return Ok(Self::tool_error(refusal));
        }
        // cas-1b4d: in an operator's rapid-response window close verification
        // is sampled: an unsampled task does not dispatch a new verifier, and
        // the skip back-fills when the window closes. A verdict or typed
        // dispatch already on record keeps the block below (its VERIFICATION
        // FAILED refusal and dispatch authority). Data-state guards are
        // unaffected.
        let no_verification_on_record = exact_dispatch_allows_skip
            && cas_store::get_latest_verification_dispatch(&self.cas_root, &req.id)
                .is_ok_and(|dispatch| dispatch.is_none())
            && self
                .open_verification_store()
                .is_ok_and(|store| store.get_latest_for_task(&task.id).is_ok_and(|latest| latest.is_none()));
        let rapid_unsampled = verification_enabled
            && !report_covered
            && !fast_lane_receipt_passed
            && !skip_verification
            && !depth_light
            && no_verification_on_record
            && task.task_type != TaskType::Epic
            && !crate::rapid_response::verification_sampled(&task.id)
            && crate::rapid_response::active_for_task_at(&self.cas_root, &task, None).is_some_and(|window| {
                crate::rapid_response::record_skip(
                    &self.cas_root,
                    &window,
                    &task.id,
                    "verification",
                    "close verification not sampled (one task in four runs it)",
                )
            });
        // cas-5207: a delivery that changes nothing that runs has no independent
        // verifier. An existing dispatch or verdict keeps its authority, and the
        // delivery, CI and QA gates all sit outside this decision.
        let verification_tier = delivery_verification_tier.filter(|_| !skip_verification);
        let tier_skips_verifier = verification_tier.as_ref().is_some_and(|decision| {
            decision.tier == super::super::review_tier::VerificationTier::Mechanical
        }) && no_verification_on_record && !fast_lane_receipt_passed && !report_covered;
        if let Some(decision) = verification_tier.as_ref()
            && (decision.tier != super::super::review_tier::VerificationTier::Mechanical || tier_skips_verifier)
            && !task.notes.contains(&decision.note())
        {
            close_notes.record(&mut task, &decision.note());
        }
        // Code delivery approvals already exist at merge. Parent acceptance
        // retains its separate explicit release-evidence boundary.
        let parent_release_review = crate::qa_batch::release_close::parent_review(&self.cas_root, &task.id);
        let release_verdict_covers = parent_release_review.is_some() && !report_covered;

        let finalize_receipt = |mut receipt: String,
                                codes: Vec<&'static str>,
                                notes: &CloseNoteTracker<'_>,
                                notices: &[String]| {
            for code in codes.into_iter().chain(notes.override_codes.iter().copied())
                .chain(crate::gates::override_codes_in(&notices.join("\n")))
            {
                receipt = crate::gates::override_tag(code, receipt);
            }
            Self::success(receipt)
        };

        crate::async_runtime::heap_future(|| {
            self.verify_and_commit_close(CloseAfterParkChecks {
                req,
                inline_external_ref,
                phase: _phase,
                caller_task,
                task_store: &task_store,
                task,
                close_snapshot,
                close_notes,
                accepted_override_codes,
                registry_upkeep_notices,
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
            }, finalize_receipt)
        }).await
    }
}
