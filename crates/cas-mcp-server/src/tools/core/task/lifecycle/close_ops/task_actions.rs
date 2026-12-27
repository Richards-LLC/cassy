//! Supervisor-owned task actions: epic adoption, authority, cancel, request-changes and worktree resolution.
use super::*;

impl CasCore {
    /// Resolve the authority shared by every supervisor-owned non-delivery
    /// outcome. Callers map the typed failure into operation-specific text,
    /// but identity, registration, role, and liveness checks are identical.
    /// cas-7f60 (GH #1232): a live registered supervisor adopts an epic whose
    /// `epic_verification_owner` is a registered agent with positive evidence
    /// that it is gone (shut down, or its harness process dead by the daemon's
    /// liveness gate), instead of a manual owner transfer. The adoption is persisted
    /// with a decision note naming the dead owner's evidence. Unknown owners
    /// (perhaps a supervisor on another machine) are never adopted.
    pub(super) fn adopt_dead_owner_epic(
        &self,
        close_notes: &mut CloseNoteTracker<'_>,
        task: &mut Task,
        owner: &str,
    ) -> bool {
        let Some(caller) = self
            .acting_supervisor()
            .or_else(|| self.resolve_live_supervisor_authority().ok())
        else {
            return false;
        };
        let Ok(agents) = self.open_agent_store().and_then(|store| {
            store.list(None).map_err(|error| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(error.to_string()),
                data: None,
            })
        }) else {
            return false;
        };
        let Some(evidence) = epic_autoclose::dead_owner_adoption(
            owner,
            &agents,
            chrono::Utc::now(),
            epic_autoclose::owner_process,
        )
        .or_else(|| self.ended_owner_evidence(&caller, owner)) else {
            return false;
        };
        task.epic_verification_owner = Some(caller.id.clone());
        close_notes.record(
            task,
            &format!(
                "decision: live supervisor `{name}` ({id}) adopted epic `{epic}` from dead \
                 owner `{owner}`: {evidence}. epic_verification_owner is now {id} (cas-7f60).",
                name = caller.name,
                id = caller.id,
                epic = task.id,
            ),
        );
        true
    }

    pub fn resolve_live_supervisor_authority(
        &self,
    ) -> Result<cas_types::Agent, SupervisorAuthorityError> {
        let caller_id = self.get_registered_agent_id_read_only().map_err(|error| {
            let busy = error.data.as_ref().and_then(|data| data.get("error_code"))
                == Some(&serde_json::json!(crate::server::STORE_BUSY_CODE));
            if busy {
                SupervisorAuthorityError::StoreBusy(error.message.to_string())
            } else {
                SupervisorAuthorityError::Identity(error.to_string())
            }
        })?;
        let caller = self
            .open_agent_store()
            .map_err(|error| SupervisorAuthorityError::Store(error.to_string()))?
            .get(&caller_id)
            .map_err(|error| match crate::server::store_busy_error(&error) {
                Some(_) => SupervisorAuthorityError::StoreBusy(error.to_string()),
                None => SupervisorAuthorityError::NotRegistered {
                    caller_id,
                    error: error.to_string(),
                },
            })?;
        if caller.role != cas_types::AgentRole::Supervisor || !caller.is_alive() {
            return Err(SupervisorAuthorityError::NotLive(caller));
        }
        Ok(caller)
    }

    // gate[G-26 park as-of]: Gate task close needs a recorded DECISION note
    // gate-audit[forward]: G-26 Typed validation error; close_task_with_dispositions_inner emits its code.
    pub(super) fn validate_gate_decision_close(
        &self,
        task: &cas_types::Task,
    ) -> Result<(), TaskLifecycleGateError> {
        self.resolve_live_supervisor_authority().map_err(|error| {
            TaskLifecycleGateError::SupervisorOnly {
                message: gate_supervisor_authority_error("CLOSE", error),
            }
        })?;
        if !has_recorded_gate_decision(&task.notes) {
            return Err(TaskLifecycleGateError::MissingGateDecision {
                message: format!(
                    "GATE CLOSE REJECTED: task {} has no non-empty recorded DECISION note. Record the decision first with {tool_prefix}task action=notes id={} note_type=decision notes=\"...\", then retry close.",
                    task.id,
                    task.id,
                    tool_prefix = crate::tools::core::guidance::caller_prefix()
                ),
            });
        }
        Ok(())
    }

    // gate[G-24 park integrity]: Non-integration close authority and receipt fields (evidence_only, negative_result)
    // gate-audit[forward]: G-24 Typed non-integration receipt validation; close producer tags the refusal.
    pub(super) fn validate_nonintegration_close(
        &self,
        task_id: &str,
        req: &TaskCloseRequest,
        negative_result: Option<&NegativeResultCloseRequest>,
        flag: &str,
    ) -> Result<Option<NonIntegrationCloseReceipt>, String> {
        let Some(negative_result) = negative_result else {
            return Ok(None);
        };

        let label = if flag == "evidence_only" { "EVIDENCE ONLY" } else { "NEGATIVE RESULT" };
        let caller = self.resolve_live_supervisor_authority().map_err(|error| match error {
            SupervisorAuthorityError::Identity(error) => format!(
                "{label} CLOSE REJECTED: {flag}=true requires an authenticated registered supervisor; caller identity could not be resolved ({error})."
            ),
            SupervisorAuthorityError::Store(error) | SupervisorAuthorityError::StoreBusy(error) => format!(
                "{label} CLOSE REJECTED: supervisor authority could not be checked ({error})."
            ),
            SupervisorAuthorityError::NotRegistered { caller_id, error } => format!(
                "{label} CLOSE REJECTED: caller `{caller_id}` is not a registered supervisor ({error})."
            ),
            SupervisorAuthorityError::NotLive(caller) => format!(
                "{label} CLOSE REJECTED: only a live registered supervisor may use {flag}=true. Caller `{}` has role {}. The normal MERGE REQUIRED delivery gate remains in force.",
                caller.name, caller.role
            ),
        })?;

        let missing = negative_result_missing_receipts(req, negative_result);
        if !missing.is_empty() {
            return Err(format!(
                "{label} CLOSE REJECTED: {flag}=true is missing required receipt field(s): {}. Supply durable evidence under configured [factory] artifacts_root/<project-key>/<task-id>/, a closed-unmerged PR/branch reference, and a non-empty supervisor decision rationale.",
                missing.join(", ").replace("negative_result", flag)
            ));
        }

        let artifact_path = negative_result
            .artifact_path
            .as_deref()
            .expect("missing receipt list checked artifact path")
            .trim();
        validate_completion_artifact_path(&self.cas_root, task_id, artifact_path).map_err(
            |error| {
                format!(
                    "{label} CLOSE REJECTED: invalid {flag}_artifact_path: {error}"
                )
            },
        )?;

        let reference = negative_result
            .reference
            .as_deref()
            .expect("missing receipt list checked reference")
            .trim();
        // cas-3d72: this declaration belongs only to the successful evidence
        // disposition. Negative-result references retain their exact grammar.
        let validation_reference = if flag == "evidence_only"
            && let Some(proof) = reference.strip_prefix("never-merge:")
        {
            if !proof.starts_with("branch:") || reference.len() > 512 {
                return Err("EVIDENCE ONLY CLOSE REJECTED: use never-merge:branch:<proof-ref> (at most 512 bytes) for a workflow-only non-delivery declaration.".into());
            }
            if req.commit_receipt.is_some() {
                return Err("EVIDENCE ONLY CLOSE REJECTED: a never-merge proof declaration cannot also supply a product commit_receipt.".into());
            }
            proof
        } else {
            reference
        };
        validate_negative_result_reference(validation_reference)
            .map_err(|error| format!("{label} CLOSE REJECTED: {}", error.to_string().replace("negative_result", flag)))?;

        Ok(Some(NonIntegrationCloseReceipt {
            artifact_path: artifact_path.to_string(),
            reference: reference.to_string(),
            rationale: req
                .reason
                .as_deref()
                .expect("missing receipt list checked rationale")
                .trim()
                .to_string(),
            supervisor_id: caller.id,
            supervisor_name: caller.name,
        }))
    }

    /// Resolve the filesystem path for the **worker's isolated
    /// worktree**, if this task has one.
    ///
    /// Returns `Some(worktree_path)` for factory tasks spawned with
    /// `isolate=true` — there's a distinct git worktree per worker,
    /// resolved from `task.worktree_id` → `WorktreeStore`. This is the
    /// only surface where worktree-scoped close gates
    /// (cas-895d uncommitted-work, cas-bc1b additive-only) should fire.
    ///
    /// Returns `None` when NEITHER system below resolves — i.e. "this
    /// task does not have a worker-owned worktree to check":
    ///
    /// 1. `task.worktree_id` is absent, the worktree store can't be
    ///    opened, or the row exists but has been `removed_at` / its
    ///    on-disk path no longer exists (System A — see below) — AND
    /// 2. no `<cas_root>/worktrees/<assignee>` directory exists either
    ///    (System B — see below).
    ///
    /// A task with genuinely no worker worktree (non-isolated
    /// `spawn_workers isolate=false`, or a direct CLI flow) hits both
    /// misses and correctly returns `None`; checking the main worktree
    /// would reject every close because of unrelated in-flight work
    /// from the supervisor or other non-isolated workers. This was the
    /// pre-cas-895d/cas-bc1b follow-up bug.
    ///
    /// ## Two independent worktree systems (cas-4b3f)
    ///
    /// - **System A** — `WorktreeStore` rows keyed by `task.worktree_id`.
    ///   Set ONLY for epic-type tasks when `[worktrees] enabled = true`
    ///   (`cas_task_start`, `lifecycle.rs:563` — "Worktrees are scoped
    ///   to epics, not individual tasks"), and that config flag is
    ///   "experimental and disabled by default" per the `worktree_*`
    ///   MCP action gate. In practice this System is rarely populated
    ///   for ordinary worker tasks.
    /// - **System B** — factory worker isolation from
    ///   `spawn_workers isolate=true` (the actual day-to-day factory
    ///   path). Each worker gets a real git worktree at the fixed
    ///   convention `<cas_root>/worktrees/<assignee>` on branch
    ///   `factory/<assignee>` — but this is created directly by the
    ///   worktree manager and is **never written back onto the task
    ///   row's `worktree_id`** (confirmed: `worktree_id = Some(...)`
    ///   has exactly one call site in the whole crate, and it's the
    ///   epic-only System-A path above).
    ///
    /// Before this fix, `resolve_worker_worktree_path` only ever
    /// consulted System A. For the overwhelmingly common case — a
    /// single (non-epic) worker task closed by its System-B-isolated
    /// factory worker — `task.worktree_id` is always `None`, so this
    /// returned `None` unconditionally and EVERY gate gated on it
    /// (cas-895d uncommitted-work, cas-490f commit-claim, cas-762e/B2
    /// merge-reality, cas-ee2b zero-commit ambiguity, cas-bc1b
    /// additive-only) silently no-opped for real factory workers —
    /// exactly the "closed while uncommitted / never-pushed" data-loss
    /// near-miss from BUG-merge-gate-inconsistent-close-without-integration.
    /// This fix adds System B as a fallback so those gates actually run.
    // gate[G-40 park integrity]: Worker worktree resolution (close hook context rejected)
    pub(crate) fn resolve_worker_worktree_path(
        &self,
        task: &cas_types::Task,
        declared_repo_context: Option<&crate::tools::core::task::repo_context::RepoContext>,
    ) -> Result<Option<std::path::PathBuf>, String> {
        let system_a = task.worktree_id.as_deref().and_then(|worktree_id| {
            self.open_worktree_store()
                .ok()
                .and_then(|store| store.get(worktree_id).ok())
                .filter(|wt| wt.removed_at.is_none() && wt.path.exists())
        });
        // Preserve legacy System-A precedence when no explicit repository was
        // declared. Explicit targets instead reject multiple distinct
        // candidates rather than guessing which checkout owns the task.
        if declared_repo_context.is_none()
            && let Some(worktree) = system_a.as_ref()
        {
            return Ok(Some(worktree.path.clone()));
        }
        let system_b = task
            .assignee
            .as_deref()
            .and_then(|assignee| match declared_repo_context {
                Some(context) => resolve_system_b_worktree_path_for_repo(
                    &self.cas_root,
                    &context.repo_root,
                    assignee,
                ),
                None => resolve_system_b_worktree_path(&self.cas_root, assignee),
            });
        // cas-43d2: with no worktree for the worker, close gates run in the
        // project root; say so, since a removed worktree looks the same.
        if system_a.is_none() && system_b.is_none() && let Some(assignee) = task.assignee.as_deref() {
            tracing::info!(
                task_id = %task.id, %assignee,
                "close gates fall back to the project root: the worker has no worktree"
            );
        }
        let Some(expected) = declared_repo_context else {
            return Ok(system_b);
        };
        if let (Some(worktree), Some(system_b_path)) = (system_a.as_ref(), system_b.as_ref())
            && worktree.path != *system_b_path
        {
            return Err(crate::gates::tag(
                "G-40",
                "PRE-CLOSE HOOK CONTEXT REJECTED: multiple distinct task worktrees match the \
                 declared target. No close-time executable gate was run.",
            ));
        }
        if let Some(worktree) = system_a {
            validate_pre_close_worktree(&worktree.path, expected, Some(&worktree.branch))
                .map_err(|error| crate::gates::tag("G-40", error.to_string()))?;
            if let Some(assignee) = task.assignee.as_deref() {
                // cas-8606 follow-through: any of the worker's own branches,
                // including a per-task branch, as on the System-B path.
                let expected_branch = system_b_expected_branch(
                    assignee,
                    crate::factory_isolation::branch_at(&worktree.path).as_deref(),
                );
                validate_pre_close_worktree(&worktree.path, expected, Some(&expected_branch))
                    .map_err(|error| crate::gates::tag("G-40", error.to_string()))?;
            }
            return Ok(Some(worktree.path));
        }
        if let Some(path) = system_b.as_ref() {
            let assignee = task
                .assignee
                .as_deref()
                .expect("System B requires assignee");
            let expected_branch = system_b_expected_branch(
                assignee,
                crate::factory_isolation::branch_at(path).as_deref(),
            );
            validate_pre_close_worktree(path, expected, Some(&expected_branch))
                .map_err(|error| crate::gates::tag("G-40", error.to_string()))?;
        }
        Ok(system_b)
    }

    /// Whether the authenticated caller owns this task's assigned agent.
    ///
    /// Task assignees may be persisted as either the registered display name
    /// or opaque agent id. Keep every close-time ownership branch on the same
    /// registry-backed canonical comparison.
    pub(super) fn caller_is_task_assignee(&self, task: &cas_types::Task) -> bool {
        let Ok(caller_id) = self.get_agent_id() else {
            return false;
        };
        let Ok(agent_store) = self.open_agent_store() else {
            return false;
        };
        let Ok(caller) = agent_store.get(&caller_id) else {
            return false;
        };
        super::super::super::task_assignee_matches_agent(
            agent_store.as_ref(),
            task.assignee.as_deref(),
            &caller,
        )
    }

    /// Resolve implementer availability for reporting and receipt recovery.
    /// Identity states do not waive review. A requested bypass is applied only
    /// by the separate authenticated close policy and exact-proof checks.
    ///
    /// Resolution order:
    ///
    /// 1. No assignee at all → `NoAssignee`.
    /// 2. Consult the task's active lease via `agent_store.get_lease`.
    ///    `TaskLease.agent_id` is the real session-id even when
    ///    `task.assignee` stores a display name, so this is the most
    ///    reliable liveness source. If the lease is valid and the
    ///    referenced agent is alive+fresh → not a skip (unless the
    ///    supervisor passed `supervisor_override=true`, in which case
    ///    we honor it as `SupervisorBypass`). If the lease is stale or
    ///    the referenced agent is dead → `AssigneeInactive`.
    /// 3. No lease — resolve either the legacy agent id or display name from
    ///    the registry. Same liveness logic as above.
    /// 4. Everything failed → `AssigneeUnregistered` (never falsely reported
    ///    as "assignee inactive" — the agent row is simply missing).
    // gate-audit[bypass_requested]: bypass G-68 Pure verification classification; final close producer tags the actual accepted waiver.
    // gate-audit[accepted_by]: close_task_with_dispositions_inner
    pub fn compute_verification_skip_reason(
        &self,
        task: &cas_types::Task,
        req: &TaskCloseRequest,
    ) -> VerificationSkipReason {
        let Some(assignee) = task.assignee.as_deref() else {
            return VerificationSkipReason::NoAssignee;
        };

        let Ok(agent_store) = self.open_agent_store() else {
            // Can't reach the agent store at all — be conservative and
            // let verification run (None is the safe default).
            return VerificationSkipReason::None;
        };

        let bypass_requested = req.supervisor_override.unwrap_or(false);
        let alive_result = cas_runtime::agent_liveness::holds_its_work;
        let stale_minutes = |agent: &cas_types::Agent| {
            chrono::Utc::now()
                .signed_duration_since(agent.last_heartbeat)
                .num_minutes()
        };

        // 1) Lease-based path. TaskLease.agent_id always holds the real
        //    session id, so this survives the name-vs-id mismatch that
        //    broke the pre-cas-3bd4 path.
        if let Ok(Some(lease)) = agent_store.get_lease(&task.id) {
            if lease.is_valid() {
                if let Ok(agent) = agent_store.get(&lease.agent_id) {
                    return if alive_result(&agent) {
                        if bypass_requested {
                            VerificationSkipReason::SupervisorBypass
                        } else {
                            VerificationSkipReason::None
                        }
                    } else {
                        VerificationSkipReason::AssigneeInactive {
                            minutes_stale: Some(stale_minutes(&agent)),
                        }
                    };
                }
                // Lease is valid but the referenced agent row is gone —
                // agent was unregistered but the lease wasn't cleaned up.
                return VerificationSkipReason::AssigneeUnregistered { assignee: assignee.into() };
            }
            // Lease exists but expired.
            return VerificationSkipReason::AssigneeInactive {
                minutes_stale: None,
            };
        }

        // 2) No lease — resolve either the legacy agent id or display name.
        if let Some(agent) = super::super::super::resolve_agent_identity(agent_store.as_ref(), assignee) {
            return if alive_result(&agent) {
                if bypass_requested {
                    VerificationSkipReason::SupervisorBypass
                } else {
                    VerificationSkipReason::None
                }
            } else {
                VerificationSkipReason::AssigneeInactive {
                    minutes_stale: Some(stale_minutes(&agent)),
                }
            };
        }

        // Only report registry absence when the registry can actually be read.
        if agent_store.list(None).is_err() {
            return VerificationSkipReason::None;
        }
        // A named assignee remains known even after its registration is gone.
        VerificationSkipReason::AssigneeUnregistered { assignee: assignee.into() }
    }

    /// End planned work without claiming a delivery.
    pub async fn cas_task_cancel(
        &self,
        Parameters(req): Parameters<TaskCancelRequest>,
    ) -> Result<CallToolResult, McpError> {
        let supervisor = self
            .cancellation_supervisor()
            .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
        let reason = req.reason.trim();
        if reason.is_empty() {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                "TASK CANCEL REJECTED: reason is required and must not be blank.",
            ));
        }
        if let Some(message) = crate::tools::core::task::caller_note_marker_rejection(reason) {
            return Err(Self::error(ErrorCode::INVALID_PARAMS, message));
        }
        let superseded_by = req
            .superseded_by
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        if let Some(message) = superseded_by
            .as_deref()
            .and_then(crate::tools::core::task::caller_note_marker_rejection)
        {
            return Err(Self::error(ErrorCode::INVALID_PARAMS, message));
        }
        if let Some(pointer) = superseded_by.as_deref()
            && (pointer.len() > 512 || !delivery_audit_text_is_portable(pointer))
        {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                "TASK CANCEL REJECTED: superseded_by must be portable task/commit/PR text no longer than 512 bytes, without local paths, control characters, or secret-shaped values.",
            ));
        }

        let task_store = self.open_task_store()?;
        let mut task = task_store.get(&req.id).map_err(|error| {
            Self::error(
                ErrorCode::INVALID_PARAMS,
                format!("Task not found: {error}"),
            )
        })?;
        if task.status == TaskStatus::Cancelled {
            // cas-54b0: a runtime before cas-7877 cancelled QA work items
            // without withdrawing their rounds. A retry repairs that.
            let recorded = task
                .close_reason
                .clone()
                .unwrap_or_else(|| reason.to_string());
            let repaired =
                self.withdraw_round_of_cancelled_qa_task(&task.id, &recorded, chrono::Utc::now());
            return Ok(Self::success(format!(
                "Already cancelled: {} - {}. This call did not rewrite its reason or history.{repaired}",
                task.id, task.title
            )));
        }
        if task.status == TaskStatus::Closed {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                format!(
                    "TASK CANCEL REJECTED: task {} is already closed as a completed outcome. Reopen it first only if that outcome was mistaken.",
                    task.id
                ),
            ));
        }
        if task.task_type == TaskType::Epic {
            let nonterminal: Vec<String> = task_store
                .get_subtasks(&task.id)
                .map_err(|error| {
                    Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        format!("TASK CANCEL REJECTED: failed to inspect epic children: {error}"),
                    )
                })?
                .into_iter()
                .filter(|child| !child.is_terminal())
                .map(|child| child.id)
                .collect();
            if !nonterminal.is_empty() {
                return Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!(
                        "TASK CANCEL REJECTED: epic {} still has non-terminal child task(s): {}. Cancel or complete every child first.",
                        task.id,
                        nonterminal.join(", ")
                    ),
                ));
            }
        }

        let now = chrono::Utc::now();
        let cancel_note = audit::cancel_note(now, &supervisor, reason, superseded_by.as_deref());
        if task.notes.is_empty() {
            task.notes = cancel_note;
        } else {
            task.notes = format!("{}\n\n{}", task.notes, cancel_note);
        }
        task.status = TaskStatus::Cancelled;
        task.closed_at = Some(now);
        task.close_reason = Some(reason.to_string());
        task.terminal_outcome = Some(cas_types::TaskTerminalOutcome::Cancelled {
            superseded_by: superseded_by.clone(),
        });
        task.pending_verification = false;
        task.pending_worktree_merge = false;
        task.updated_at = task_store.update(&task).map_err(|error| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to cancel task: {error}"),
            )
        })?;

        if let Ok(agent_store) = self.open_agent_store() {
            let _ = agent_store.release_lease_for_task(&task.id, "Task cancelled without delivery");
        }
        crate::cloud::peer_claims::release_task_claim_in_background(&self.cas_root, &task.id);
        crate::cloud::file_leases::release_for_task(&self.cas_root, &task.id);

        crate::worker_lifecycle::retire_after_delivery(&self.cas_root, &task.id)
            .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;

        // cas-7877: cancelling a QA work item is the supervisor deciding the
        // review will not happen. Withdraw its round too, so the delivery is
        // no longer gated on it and the next park does not re-open it.
        // cas-54b0: the round's own link decides, not the item's label.
        let qa_withdrawn = self.withdraw_round_of_cancelled_qa_task(&task.id, reason, now);

        let pointer = superseded_by
            .as_deref()
            .map(|value| format!("; superseded by {value}"))
            .unwrap_or_default();
        Ok(Self::success(format!(
            "Cancelled task without delivery: {} - {} (reason: {}{}){qa_withdrawn}",
            task.id, task.title, reason, pointer
        )))
    }

    /// Record a supervisor's negative review of a parked AwaitingMerge task.
    ///
    /// This is the one sanctioned exception to the delivery-proof scope lock:
    /// a negative verdict invalidates the proof it rejects, reopens the task
    /// without changing its assignee, and clears the parked anchor. It applies
    /// to every parked shape — declined-before-merge, amendment-after-merge
    /// (GH #55), and deliveries whose proof boundary is unbound or absent
    /// (GH #82) — so a failed review always has an exit. It stays distinct
    /// from `reopen`, which handles closed/blocked work, and from `reset`,
    /// which remains orphan recovery and clears ownership.
    pub async fn cas_task_request_changes(
        &self,
        Parameters(req): Parameters<TaskRequestChangesRequest>,
    ) -> Result<CallToolResult, McpError> {
        request_changes_role_gate(is_supervisor_from_env(), &req.id)
            .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message.to_string()))?;
        if req.reason.trim().is_empty() {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                "task request_changes rejected: reason must explain what must change and whether prior commits should stand or be reverted",
            ));
        }
        if let Some(message) =
            crate::tools::core::task::caller_note_marker_rejection(&req.reason)
        {
            return Err(Self::error(ErrorCode::INVALID_PARAMS, message));
        }
        let class_audit = req.class_audit.as_deref().map(str::trim).filter(|class| !class.is_empty());

        let task_store = self.open_task_store()?;
        let task = task_store.get(&req.id).map_err(|error| {
            Self::error(
                ErrorCode::INVALID_PARAMS,
                format!("Task not found: {error}"),
            )
        })?;
        // Only this supervisor request is a command. QA/verifier findings and
        // queue-ejection detail reach the store as inert review text.
        let source_commits = req.reason.split_whitespace()
            .filter_map(|word| word.strip_prefix("merge_source="))
            .map(|source| {
                if !matches!(source.len(), 40 | 64)
                    || !source.bytes().all(|byte| byte.is_ascii_hexdigit())
                {
                    return Err(Self::error(ErrorCode::INVALID_PARAMS,
                        "merge_source requires a full immutable commit SHA"));
                }
                Ok(source.to_ascii_lowercase())
            }).collect::<Result<Vec<_>, _>>()?;

        let observed_open = task.status == TaskStatus::Open
            && task.deliverables.factory_branch_anchor.is_some()
            && crate::pending_delivery::pending_branch(&self.cas_root, task_store.as_ref(), &task)
                .is_some();
        let already_reopened = !observed_open
            && matches!(task.status, TaskStatus::Open | TaskStatus::InProgress)
            && cas_store::is_already_reopened_delivery(&self.cas_root, &task.id)
                .map_err(|error| {
                    Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        format!(
                            "task request_changes could not inspect delivery reopen state: {error}"
                        ),
                    )
                })?;
        let grant_only = !already_reopened
            && !source_commits.is_empty()
            && (task.status == TaskStatus::InProgress
                || (task.status == TaskStatus::Blocked
                    && task.deliverables.parked_branch.is_none()
                    && task.deliverables.factory_branch_anchor.is_none()
                    && cas_store::get_latest_worker_delivery(&self.cas_root, &task.id)
                        .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS,
                            format!("merge_source could not inspect delivery boundary: {error}")))?
                        .is_none()));
        if !grant_only
            && !observed_open
            && !already_reopened
            && !matches!(task.status, TaskStatus::AwaitingMerge | TaskStatus::Blocked)
        {
            // cas-7305: an in-progress task has no park to decline. Its proof
            // invalidation, anchor clearing and repair round all bind to one,
            // and the worker already holds the task. Returning the findings
            // is a decision note plus a wake to the assignee; a pushed PR is
            // closed on its host. Both calls are replayable lines.
            let mut message = format!(
                "task request_changes rejected: {} is {} rather than awaiting_merge or blocked. This action declines a recorded parked delivery.",
                task.id, task.status
            );
            if task.status == TaskStatus::InProgress {
                let note = serde_json::json!({
                    "action": "notes", "id": task.id, "note_type": "decision",
                    "notes": format!("Changes requested: {}", req.reason.trim()),
                });
                message.push_str(&format!(
                    " To return review findings while it is in progress, record them on the task, then wake its worker \
                     (close any open PR for the pushed branch on its host):\ntask {note}"
                ));
                if let Some(assignee) = task.assignee.as_deref() {
                    let wake = serde_json::json!({
                        "action": "message", "target": assignee, "kind": "status",
                        "summary": format!("Changes requested: {}", task.id),
                        "message": format!("Changes requested on {}: {}", task.id, req.reason.trim()),
                    });
                    message.push_str(&format!("\ncoordination {wake}"));
                }
            }
            return Err(Self::error(ErrorCode::INVALID_PARAMS, message));
        }
        let supervisor_id = if source_commits.is_empty() {
            self.get_agent_id().map_err(|error| {
                Self::error(ErrorCode::INVALID_PARAMS,
                    format!("task request_changes requires registered supervisor identity: {error}"))
            })?
        } else {
            self.resolve_live_supervisor_authority().map_err(|error| {
                Self::error(ErrorCode::INVALID_PARAMS,
                    format!("merge_source requires a live registered supervisor: {error:?}"))
            })?.id
        };
        let actor = self.open_agent_store()?.get(&supervisor_id)
            .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS,error.to_string()))?;
        crate::cloud::peer_mailbox::train_parks::authorize(&self.cas_root,&task,&actor)
            .map_err(|error| Self::error(ErrorCode::INVALID_REQUEST,error))?;
        // First-park integration cannot decline a park that has not happened.
        // Apply only the typed grant, preserving the current task revision's status.
        if grant_only {
            let work_target = task.deliverables.work_target.as_ref().ok_or_else(|| {
                Self::error(ErrorCode::INVALID_PARAMS, "merge_source requires a declared task work target")
            })?;
            let mut granted = task.clone();
            for commit in &source_commits {
                if granted.deliverables.authorized_merge_sources.iter().any(|source|
                    &source.commit == commit && &source.work_target == work_target)
                {
                    continue;
                }
                granted.deliverables.authorized_merge_sources.push(cas_types::AuthorizedMergeSource {
                    commit: commit.clone(),
                    supervisor_id: supervisor_id.clone(),
                    work_target: work_target.clone(),
                });
            }
            if granted.deliverables.authorized_merge_sources != task.deliverables.authorized_merge_sources {
                if !granted.notes.is_empty() {
                    granted.notes.push_str("\n\n");
                }
                granted.notes.push_str(&format!(
                    "[{}] DECISION: merge source authorized by {} for {}. {}",
                    chrono::Utc::now().to_rfc3339(),
                    supervisor_id,
                    work_target.target_branch,
                    req.reason.trim(),
                ));
                // The syncing wrapper implements only the guarded update; the
                // receipt variant refused every logged-in supervisor (cas-8144).
                task_store.update_if_current(&granted, &task)
                    .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS,
                        format!("task merge source authorization rejected: {error}")))?;
            }
            return Ok(Self::success(format!(
                "Authorized merge source for task {} at {}. The task remains {}.",
                task.id, source_commits.join(", "), task.status
            )));
        }
        // cas-6ef5: an already-reopened delivery (auto-returned after rejection
        // or returned by an earlier request_changes) accepts idempotent
        // request_changes without advancing the cycle, clearing leases, or
        // fabricating a second rejection.
        if already_reopened {
            super::super::super::repeat_review::refuse_past_limit(&self.cas_root, &task.id)?;
            let outcome = cas_store::record_changes_for_reopened_task(
                &self.cas_root,
                &task.id,
                &supervisor_id,
                &req.reason,
                &source_commits,
            )
            .map_err(|error| {
                Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!("request_changes rejected: {error}"),
                )
            })?;
            if let Some(class) = class_audit {
                task_store
                    .patch_execution_state(&task.id, &serde_json::json!({"class_audit": class}))
                    .map_err(|error| {
                        Self::error(
                            ErrorCode::INTERNAL_ERROR,
                            format!(
                                "task request_changes could not record the class audit: {error}"
                            ),
                        )
                    })?;
            }
            let sync = if !outcome.already_recorded || outcome.merge_sources_added > 0 {
                crate::store::publish_direct_task_write(&self.cas_root, &task.id)
                    .err()
                    .map(|error| {
                        format!(
                            " Cloud sync of this verdict failed ({error}); peer machines will not see it until the task's next write."
                        )
                    })
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let current = task_store.get(&task.id).unwrap_or_else(|_| task.clone());
            let assignee = current.assignee.as_deref().unwrap_or("unassigned");
            let lease_summary = self
                .open_agent_store()
                .ok()
                .and_then(|store| store.get_lease(&task.id).ok().flatten())
                .map(|lease| {
                    if lease.is_valid() {
                        format!(
                            "active lease held by {} (epoch {})",
                            lease.agent_id, lease.epoch
                        )
                    } else {
                        format!(
                            "expired lease held by {} (epoch {})",
                            lease.agent_id, lease.epoch
                        )
                    }
                })
                .unwrap_or_else(|| "no active lease".to_string());
            let record_status = if outcome.already_recorded {
                "Change request was already recorded for this cycle (idempotent replay; recorded once)."
            } else {
                "Change request recorded for this cycle."
            };
            let notice = if outcome.already_recorded {
                "No duplicate worker notification sent.".to_string()
            } else {
                match super::super::supervisor_push::queue_reopened_request_changes_notice(
                    &self.cas_root,
                    &current,
                    req.reason.trim(),
                    outcome.delivery_cycle,
                ) {
                    Ok(super::super::supervisor_push::ReopenedNoticeOutcome::Queued(prompt_id)) => {
                        format!("Assignee {assignee} notified (prompt {prompt_id}).")
                    }
                    Ok(super::super::supervisor_push::ReopenedNoticeOutcome::Skipped(reason))
                    | Err(reason) => format!(
                        "Assignee {assignee} NOT notified: {reason}. Message the worker yourself."
                    ),
                }
            };
            return Ok(Self::success(format!(
                "Changes requested for already-reopened task: {} - {}\n\n{record_status} Current state: status={}, assignee={}, lease={}. Status, assignment, lease, delivery cycle ({}), premerge_repair, and review history were preserved. {notice}{sync}{}\n\nDecision: {}",
                current.id,
                current.title,
                current.status,
                assignee,
                lease_summary,
                outcome.delivery_cycle,
                crate::task_assignment::test_policy_note(&req.reason),
                req.reason.trim(),
            )));
        }

        let (outcome, reason) = super::super::super::repeat_review::supervisor_transition(
            &self.cas_root, &task, &supervisor_id, &req.reason, |reason, reviewed| {
                let effective_class = crate::tools::core::task::repair_class::require_class(task_store.as_ref(), &task.id, class_audit)
                    .unwrap_or_else(|warning| {
                        tracing::warn!(task_id = %task.id, %warning);
                        None
                    });
                if let Some(class) = &effective_class {
                    task_store.patch_execution_state(&task.id, &serde_json::json!({"class_audit": class}))
                        .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR,
                            format!("task request_changes could not record the class audit: {error}")))?;
                }
                cas_store::request_changes_for_reviewed_delivery(
                    &self.cas_root, &task.id, &supervisor_id, reason, &source_commits, reviewed,
                    observed_open.then_some(&task),
                ).map_err(|error| super::super::super::repeat_review::transition_error(error))
            },
        )?;
        let sync = crate::store::publish_direct_task_write(&self.cas_root, &task.id)
            .err()
            .map(|error| format!(" Cloud sync of this verdict failed ({error}); peer machines will not see it until the task's next write."))
            .unwrap_or_default();

        // cas-cff4: tell the assignee, and report what was actually sent.
        let assignee = task.assignee.as_deref().unwrap_or("unassigned");
        let notice = task_store
            .get(&task.id)
            .map_err(|error| format!("task re-read failed: {error}"))
            .and_then(|reopened| {
                super::super::supervisor_push::queue_request_changes_notice(
                    &self.cas_root,
                    &reopened,
                    reason.trim(),
                    &outcome.branch_handling,
                )
            });
        let notice = match notice {
            Ok(prompt_id) => format!("Assignee {assignee} notified (prompt {prompt_id})."),
            Err(reason) => format!(
                "Assignee {assignee} NOT notified: {reason}. Message the worker yourself."
            ),
        };

        Ok(Self::success(format!(
            "Changes requested for task: {} - {}\n\nThe task is Open with assignee {} preserved. {notice}{sync} Branch handling: {} The declined delivery anchor and proof were invalidated, so re-close requires a fresh cycle.{}\n\nDecision: {}",
            task.id,
            task.title,
            assignee,
            outcome.branch_handling,
            crate::task_assignment::test_policy_note(&req.reason),
            req.reason.trim(),
        )))
    }
}
