use super::audit;
use crate::tools::core::imports::*;
use crate::tools::core::workflow::verification_tools::VERIFICATION_REJECTED_REOPEN_LABEL;
use crate::worktree::GitOperations;
use thiserror::Error;

/// Typed failures from lifecycle gates. The MCP boundary renders these with
/// `Display`; lifecycle callers retain the failure kind instead of deriving it
/// from response text.
#[derive(Debug, Error)]
pub enum TaskLifecycleGateError {
    #[error(
        "Epic {epic_id} is owned by epic_verification_owner={owner}; caller identity is unknown — refusing close (fail closed, cas-9fff). Present Cassy agent id / CAS_AGENT_NAME / CAS_SESSION_ID matching the owner, or transfer epic_verification_owner first."
    )]
    OwnerIdentityUnknown { epic_id: String, owner: String },
    #[error(
        "Epic {epic_id} is owned by epic_verification_owner={owner}; this session cannot close it. Update epic_verification_owner if ownership has transferred (cas-9fff)."
    )]
    OwnerMismatch { epic_id: String, owner: String },
    #[error("{message}")]
    ArtifactPath { message: String },
    #[error("{message}")]
    NegativeResultReference { message: String },
    #[error("{message}")]
    SupervisorOnly { message: String },
    #[error("{message}")]
    MissingGateDecision { message: String },
    #[error("{message}")]
    DeliveryState { message: String },
    #[error("{message}")]
    UnmergedChildBranch { message: String },
    #[error("{message}")]
    PreCloseWorktree { message: String },
    #[error("{message}")]
    ProofScope { message: String },
    #[error("{message}")]
    RepositoryProof { message: String },
    #[error("{message}")]
    PromptDelivery { message: String },
}

#[cfg(test)]
impl TaskLifecycleGateError {
    /// Keeps legacy wording assertions focused on the rendered MCP text while
    /// production callers use enum variants.
    fn contains(&self, needle: &str) -> bool {
        self.to_string().contains(needle)
    }
}

pub mod close_ops;
pub(crate) mod parked_conflicts;
pub mod epic_lane;
mod epic_overlap;
mod recall_terms;
pub mod merge_close;

/// Publish a newly recorded delivery start base as
/// `refs/cas/delivery-base/<branch>` on origin, where lane CI reads it
/// (cas-2e1b). Best effort: a missing remote or a failed push leaves lane CI
/// on its inferred base, which it logs.
fn publish_delivery_base(repo: &std::path::Path, branch: &str, base_sha: &str) {
    let refspec = format!("+{base_sha}:refs/cas/delivery-base/{branch}");
    let pushed = crate::bounded_process::Command::new("git")
        .args(["push", "--quiet", "--no-verify", "origin", &refspec])
        .current_dir(repo)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .output();
    if !pushed.as_ref().is_ok_and(|output| output.status.success()) {
        tracing::debug!(branch, "delivery start base not published; lane CI will use its inferred base");
    }
}

#[cfg(test)]
mod gate_error_tests;
#[cfg(test)] mod source_claim_tests;
pub(crate) mod proof_scope;
pub mod qa_dispatch;
pub mod qa_impact;
pub mod qa_evidence_gate;
pub mod repository_proof;
pub mod report_proof;
pub mod review_loop;
pub mod review_tier;
pub(crate) mod stale_close_guard;
pub mod supervisor_push;

mod create;
mod factory_branch;
mod recall;
mod start;
#[cfg(test)]
mod demo_statement_gate_tests;
#[cfg(test)]
mod factory_epic_owner_tests;
#[cfg(test)]
mod reused_factory_branch_tests;

pub(crate) use create::{resolve_factory_epic_owner, validate_demo_statement_requirement};
pub use create::{DUPLICATE_TITLE_SIMILARITY_THRESHOLD, title_similarity};
use create::{
    is_generic_task_token, open_task_similarity, overlap_description,
    recent_other_epic_planner, validate_parent_blockers,
};
pub(crate) use factory_branch::initial_factory_branch_reset_target;
use factory_branch::{
    ReusedFactoryBranchStart, checkout_task_beside_parked_delivery, foreign_task_branch_start_refusal,
    occupied_lane_refusal, parked_tip_target_conflicts, publish_parked_delivery_branch,
    reconcile_reused_factory_branch, restore_removed_worker_checkout,
};
#[cfg(any(test, feature = "test-support"))]
pub use factory_branch::worker_start_target_base;
pub use recall::task_recall_query;
#[cfg(any(test, feature = "test-support"))]
pub use recall::{RELATED_RECALL_CHAR_CAP, RELATED_RECALL_LIMIT};
use start::{no_code_external_ref_guidance, peer_claim_refusal, shared_epic_note, start_guidance};

// The create and start bodies stay in this file: gate-audit-authority-baseline.json
// keys their caller-authority refusal sites by this path.
impl CasCore {
    // gate-audit[supervisor_override]: bypass G-130 The missing-demo waiver uses the same policy validator for attribution.
    // gate-audit[confirm_warning]: bypass G-147,G-148 Explicitly accepts a measured competing plan or duplicate create refusal.
    // gate-audit[override_grant]: selector Newly issued source-claim approval from G-133; final creation response retains its tag.
    pub async fn cas_task_create_with_delivery_mode(
        &self,
        req: TaskCreateRequest,
        target_repo: Option<&str>,
        target_branch: Option<&str>,
        confirm_warning: bool,
        delivery_mode: Option<&str>,
    ) -> Result<CallToolResult, McpError> {
        let review_dispatch_id = self.normalize_review_dispatch_id(req.review_dispatch_id.as_deref())?;
        self.ensure_review_assignee(review_dispatch_id.as_deref(), req.assignee.as_deref())?;
        if let Some(message) = [req.notes.as_deref(), req.reason.as_deref()]
            .into_iter()
            .flatten()
            .find_map(super::caller_note_marker_rejection)
        {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(message),
                data: None,
            });
        }
        let task_store = self.open_task_store()?;

        let task_type: TaskType = req.task_type.parse().unwrap_or(TaskType::Task);
        let labels: Vec<String> = req
            .labels
            .map(|l| {
                l.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        let supervisor_override = req.supervisor_override.unwrap_or(false);
        let door = req.door.as_deref().map(str::parse::<cas_types::TaskDoor>)
            .transpose().map_err(|error| McpError {
                code: ErrorCode::INVALID_PARAMS, message: Cow::from(error.to_string()), data: None,
            })?;
        let (risk, proof_targets) = crate::tools::types::parse_task_risk_declaration(
            req.risk.as_deref(),
            req.proof_targets.as_deref(),
        )
        .map_err(|message| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(message),
            data: None,
        })?;

        validate_demo_statement_requirement(
            task_type,
            &labels,
            req.demo_statement.as_deref(),
            supervisor_override,
            crate::harness_policy::is_supervisor_from_env(),
            &self.load_config().qa().user_facing_labels,
        )
        .map_err(|message| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(message),
            data: None,
        })?;

        let mut policy_override_tags = String::new();
        if supervisor_override {
            if validate_demo_statement_requirement(task_type, &labels, req.demo_statement.as_deref(),
                false, true, &self.load_config().qa().user_facing_labels).is_err()
            { policy_override_tags = crate::gates::override_tag("G-130", policy_override_tags); }
        }
        let status = TaskStatus::Open;
        let blocked_by_ids: Vec<String> = req
            .blocked_by
            .as_deref()
            .map(|blocked_by| {
                blocked_by
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let created_by = self.get_agent_id().ok();
        let active_binding = if task_type != TaskType::Epic
            && req.epic.is_none()
            && target_repo.is_none()
            && target_branch.is_none()
        {
            created_by
                .as_deref()
                .map(|agent| self.active_task_create_binding(task_store.as_ref(), agent))
                .transpose()?
                .flatten()
        } else {
            None
        };
        let epic_id = req
            .epic
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| {
                active_binding
                    .as_ref()
                    .and_then(|(_, epic, _)| epic.clone())
            });
        let id = task_store.generate_id().map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to generate ID: {e}")),
            data: None,
        })?;

        // Set when the new task overlaps a sibling under its own epic; shown
        // in the create receipt, never a reason to refuse the write.
        let mut sibling_warning = String::new();

        // A recent sibling plan is a strong signal that another supervisor is
        // decomposing the same epic. Refuse the write until the caller makes a
        // conscious override; no task row or dependency is created on this path.
        if !confirm_warning {
            let mut blocking_warnings = Vec::new();
            if task_type == TaskType::Epic {
                let warning = epic_overlap::warning(
                    self, task_store.as_ref(), &req.title,
                    req.description.as_deref().unwrap_or_default(),
                ).await.map_err(|message| McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(message), data: None,
                })?;
                if let Some(message) = warning {
                    blocking_warnings.push(message);
                }
            }
            if let (Some(epic), Some(creator)) =
                (epic_id.as_deref(), created_by.as_deref())
            {
                if let Some((other_creator, planned_at)) = recent_other_epic_planner(
                    task_store.as_ref(),
                    epic,
                    creator,
                    chrono::Utc::now(),
                )
                .map_err(|error| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!("Failed to inspect recent epic planning: {error}")),
                    data: None,
                })? {
                    // gate[G-147 create]: Concurrent epic-planning admission
                    return Err(McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from(crate::gates::tag("G-147",format!(
                            "PLANNING RACE WARNING: supervisor {other_creator} created children under epic {epic} at {planned_at}. \
                             Review that plan before adding another child; if this is intentional, retry with confirm_warning=true."
                        ))),
                        data: None,
                    });
                }
            }

            // Epic admission owns epic-to-epic comparisons. Keep checking
            // features, tasks and bugs for every create, including epics.
            let overlap = open_task_similarity(
                task_store.as_ref(),
                &req.title,
                req.description.as_deref().unwrap_or_default(),
                epic_id.as_deref(),
                task_type == TaskType::Epic,
            )
            .map_err(|error| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to inspect open task overlap: {error}")),
                data: None,
            })?;
            if let Some(existing) = &overlap.sibling {
                let (existing_id, existing_title, score, _) = existing;
                let (identifier_note, overlap_subject) = overlap_description(existing);
                sibling_warning = format!(
                    "\n\n⚠️ SIBLING OVERLAP: {existing_id} ({existing_title:?}), under the same epic, \
                     overlaps this {overlap_subject} at {:.0}%{identifier_note}. Created anyway; check \
                     the two do not duplicate each other's scope.",
                    score * 100.0,
                );
            }
            if let Some(existing) = &overlap.blocking {
                let (existing_id, existing_title, score, _) = existing;
                let (identifier_note, overlap_subject) = overlap_description(existing);
                blocking_warnings.push(format!(
                    "DUPLICATE TASK WARNING: open task {existing_id} ({existing_title:?}) overlaps this {overlap_subject} \
                     at {:.0}%{identifier_note}. Review or reuse it; if this is intentional, retry with confirm_warning=true.",
                    score * 100.0,
                ));
            }
            if !blocking_warnings.is_empty() {
                return Err(McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    // gate[G-148 create]: Duplicate task or epic admission
                    message: Cow::from(crate::gates::tag("G-148",blocking_warnings.join("\n\n"))),
                    data: None,
                });
            }
        }

        // Measurement only: a confirmation never adds a new failure path.
        if confirm_warning {
            if let (Some(epic),Some(creator))=(epic_id.as_deref(),created_by.as_deref())
                && matches!(recent_other_epic_planner(task_store.as_ref(),epic,creator,chrono::Utc::now()),Ok(Some(_)))
            {policy_override_tags=crate::gates::override_tag("G-147",policy_override_tags);}
            let epic_overlap=task_type==TaskType::Epic && matches!(epic_overlap::warning(self,task_store.as_ref(),&req.title,
                req.description.as_deref().unwrap_or_default()).await,Ok(Some(_)));
            let duplicate=matches!(open_task_similarity(task_store.as_ref(),&req.title,req.description.as_deref().unwrap_or_default(),
                epic_id.as_deref(),task_type==TaskType::Epic),Ok(overlap) if overlap.blocking.is_some());
            if epic_overlap||duplicate{policy_override_tags=crate::gates::override_tag("G-148",policy_override_tags);}
        }

        validate_parent_blockers(epic_id.as_deref(), &blocked_by_ids)?;

        let execution_note =
            crate::tools::types::validate_execution_note(req.execution_note.as_deref())
                .map_err(|msg| McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(msg),
                    data: None,
                })?;

        // Absent/empty depth defaults to Deep (full rigor); an invalid value
        // is rejected with a clear error.
        let depth = crate::tools::types::validate_depth(req.depth.as_deref())
            .map_err(|msg| McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(msg),
                data: None,
            })?
            .unwrap_or_default();
        let requested_delivery_mode =
            crate::tools::types::validate_delivery_mode(delivery_mode).map_err(|msg| {
                McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(msg),
                    data: None,
                }
            })?;
        let tracking_only_epic = task_type == TaskType::Epic
            && labels
                .iter()
                .any(|label| label.eq_ignore_ascii_case(cas_types::TRACKING_ONLY_EPIC_LABEL));
        if tracking_only_epic && epic_lane::adopted_epic_lane(target_branch).is_some() {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(
                    "TRACKING-ONLY EPIC REJECTED: a tracking-only epic creates no epic branch and cannot target an `epic/` branch. Omit target_branch (defaults to trunk) or remove the `tracking-only` label.",
                ),
                data: None,
            });
        }
        let declared_work_target =
            super::repo_context::declare_work_target(&self.cas_root, target_repo, target_branch)
                .map_err(|message| McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(message),
                    data: None,
                })?;
        // A child created under an epic follows that epic's live delivery lane
        // unless the caller explicitly selected a branch. A repository-only
        // declaration carries the resolver's default branch and still inherits
        // the lane (GH #625). A supplied branch is task-owned authority, even
        // when it equals the epic's base (GH #2210).
        let mut inherited_default_note = None;
        let mut inherited_delivery_mode = None;
        let mut work_target_pinned = false;
        let inherited_from_epic = epic_id
            .as_deref()
            .map(|epic_id| {
                task_store.get(epic_id).map_err(|error| McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(format!("Epic not found: {error}")),
                    data: None,
                })
            })
            .transpose()?
            .filter(|epic| epic.task_type == TaskType::Epic)
            .and_then(|epic| {
                inherited_delivery_mode = Some(epic.delivery_mode);
                let inherited = super::repo_context::inherited_work_target_from_epic(&epic)?;
                // An explicit selection of the live lane still follows lane
                // renames, matching ordinary task updates. Off-lane choices
                // must survive the shared show/start/merge default resolver.
                work_target_pinned = target_branch.is_some()
                    && declared_work_target.as_ref().is_some_and(|target| target != &inherited);
                let matches_epic_default = target_branch.is_none()
                    && declared_work_target.as_ref().is_some_and(|target| {
                        target.repo_selector == inherited.repo_selector
                    });
                // An explicitly different repository binding is task-owned
                // authority even if its branch was omitted.
                if declared_work_target.is_none() || matches_epic_default {
                    if matches_epic_default {
                        inherited_default_note = Some(format!(
                            "decision: child WorkTarget matched parent epic {}'s default target; inherited live delivery lane {}.",
                            epic.id, inherited.target_branch
                        ));
                    }
                    Some(inherited)
                } else {
                    None
                }
            });
        let (work_target, default_target_warning) = if let Some((_, _, target)) = &active_binding {
            // Preserve the active task's exact binding, even when its target
            // differs from the parent epic's current lane (or is absent).
            (target.clone(), None)
        } else if let Some(target) = inherited_from_epic.or(declared_work_target) {
            (Some(target), None)
        } else if task_type == TaskType::Epic && !tracking_only_epic {
            // The branch created below is the epic's canonical WorkTarget.
            // A standalone trunk default here would persist `main` first and
            // prevent that branch from replacing it (cas-70ec).
            (None, None)
        } else {
            super::repo_context::standalone_work_target(&self.cas_root).map_err(|message| {
                McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(message),
                    data: None,
                }
            })?
        };
        let in_factory = std::env::var("CAS_FACTORY_MODE").is_ok()
            || std::env::var("CAS_FACTORY_SESSION").is_ok();
        // GH #2507: a factory task naming no mode, in a repository with no
        // `origin`, takes the local route instead of an impossible push.
        let remote_less_default = (in_factory
            && requested_delivery_mode.is_none()
            && inherited_delivery_mode.is_none())
        .then(|| super::repo_context::remote_less_delivery_default(&self.cas_root, target_repo))
        .flatten();
        let delivery_mode = requested_delivery_mode
            .or(inherited_delivery_mode)
            .or(remote_less_default)
            .unwrap_or_default();

        let mut task_notes = req.notes.unwrap_or_default();
        if let Some(note) = inherited_default_note {
            if !task_notes.is_empty() {
                task_notes.push('\n');
            }
            task_notes.push_str(&note);
        }
        if remote_less_default.is_some() {
            if !task_notes.is_empty() {
                task_notes.push('\n');
            }
            task_notes.push_str(
                "decision: delivery_mode defaulted to local_merge because the target repository has no origin remote; the worker commits locally and the supervisor merges. Pass delivery_mode=push_branch after adding an origin to publish instead.",
            );
        }

        let now = chrono::Utc::now();
        // cas-9fff: in factory mode, stamp the creating agent as
        // epic_verification_owner on new epics so director completion
        // notifications route to the owning session (not every concurrent
        // supervisor). Fail closed when identity cannot be resolved —
        // silent None would disable both routing and the close guard.
        // Outside factory mode leave unset (legacy solo flow).
        let epic_verification_owner = if task_type == TaskType::Epic && in_factory {
            match resolve_factory_epic_owner(
                self.get_agent_id().ok(),
                std::env::var("CAS_AGENT_NAME").ok(),
                std::env::var("CAS_SESSION_ID").ok(),
            ) {
                Ok(owner) => Some(owner),
                Err(msg) => {
                    return Err(McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from(msg),
                        data: None,
                    });
                }
            }
        } else {
            None
        };
        // cas-dd56: a task that names its issue in the title records it as
        // external_ref, so issue reconciliation can tell when the fix has
        // shipped. A no-code task's external_ref is its proof artifact, so it
        // only gets the hint.
        let issue_hint = crate::issue_reconcile::external_ref_hint(
            &req.title,
            req.description.as_deref().unwrap_or(""),
            req.external_ref.as_deref(),
            crate::github_issue_attach::default_repo_for(&self.cas_root).as_deref(),
        );
        let issue_hint = match issue_hint {
            crate::issue_reconcile::ExternalRefHint::Set { issue, .. }
                if execution_note.as_deref() == Some("no-code") =>
            {
                crate::issue_reconcile::ExternalRefHint::Suggest { issues: vec![issue] }
            }
            hint => hint,
        };
        let external_ref = match &issue_hint {
            crate::issue_reconcile::ExternalRefHint::Set { url, .. } => Some(url.clone()),
            _ => req.external_ref,
        };
        let issue_hint_note = crate::issue_reconcile::external_ref_hint_note(&issue_hint);
        let source_admission = if execution_note.as_deref() == Some("no-code") {
            super::source_claim::SourceAdmission::default()
        } else {
            self.task_source_admission(external_ref.as_deref(), &id,
                supervisor_override.then_some(req.reason.as_deref().unwrap_or(""))).await?
        };
        if source_admission.override_grant.is_some() { task_notes.push_str(&source_admission.notice); }
        let mut task = Task {
            id: id.clone(),
            scope: crate::types::Scope::Project, // MCP tasks are project-scoped
            origin_project: crate::cloud::resolve_canonical_id(&self.cas_root),
            title: req.title,
            description: req.description.unwrap_or_default(),
            design: req.design.unwrap_or_default(),
            acceptance_criteria: req.acceptance_criteria.unwrap_or_default(),
            demo_statement: req.demo_statement.unwrap_or_default(),
            execution_note,
            notes: task_notes,
            status,
            priority: Priority(req.priority.min(4) as i32),
            task_type,
            risk,
            door,
            review_dispatch_id,
            proof_targets,
            assignee: req.assignee,
            labels,
            created_at: now,
            updated_at: now,
            closed_at: None,
            close_reason: None,
            terminal_outcome: None,
            external_ref,
            content_hash: None,
            branch: None,
            deliverables: crate::types::TaskDeliverables {
                work_target,
                work_target_pinned,
                source_claim_override: source_admission.override_grant.clone(),
                ..Default::default()
            },
            team_id: None,
            worktree_id: None,
            pending_verification: false,
            pending_worktree_merge: false,
            epic_verification_owner,
            share: None,
            depth,
            delivery_mode,
            baseline: Default::default(),
        };

        // Validate before the atomic create or assignment enqueue: refusing
        // the whole create leaves neither a task nor a misleading worker prompt.
        let mut assignee_warnings = Vec::new();
        if !source_admission.notice.is_empty() { assignee_warnings.push(source_admission.notice.clone()); }
        let mut assignee_override_audit = None;
        task.assignee = task.assignee.as_deref()
            .and_then(super::update::normalize_assignee_update_value)
            .map(|assignee| {
                self.validate_task_assignee(
                    task_store.as_ref(),
                    &task,
                    &assignee,
                    task.status,
                    false,
                    None,
                    &mut assignee_override_audit,
                    &mut assignee_warnings,
                )
            })
            .transpose()
            .map_err(|message| McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(format!("Task not created: {message}")),
                data: None,
            })?;
        let assignee_receipt = task.assignee.as_deref()
            .map(|assignee| format!("\nAssignee: {assignee}"))
            .unwrap_or_default();
        let assignee_receipt = if assignee_warnings.is_empty() {
            assignee_receipt
        } else {
            format!("{assignee_receipt}\n{}", assignee_warnings.join("\n"))
        };

        let requested_priority = task.priority;
        crate::finding_triage::apply(&self.cas_root, &mut task);
        let assignee_receipt = match crate::finding_triage::priority_not_applied(
            &task.labels, requested_priority, task.priority, requested_priority,
        ) {
            Some(notice) if requested_priority != Priority::MEDIUM => format!("{assignee_receipt}\n{notice}"),
            _ => assignee_receipt,
        };
        let predicted = qa_impact::predicted(self, &task);
        if !task.notes.is_empty() { task.notes.push_str("\n\n"); }
        task.notes.push_str(&qa_impact::prediction_note(&predicted));

        // Associate the creation event and dependency metadata with the
        // current session for the durable task audit trail.
        task_store
            .create_atomic(
                &task,
                &blocked_by_ids,
                epic_id.as_deref(),
                created_by.as_deref().or(Some("mcp")),
            )
            .map_err(|e| {
                let is_invalid_epic = match &e {
                    cas_store::StoreError::TaskNotFound(missing_id) => {
                        epic_id.as_deref() == Some(missing_id.as_str())
                    }
                    cas_store::StoreError::Parse(msg) => {
                        msg.starts_with("Task ") && msg.contains(" is not an epic")
                    }
                    _ => false,
                };
                let (code, message) = if is_invalid_epic {
                    let msg = match &e {
                        cas_store::StoreError::TaskNotFound(missing_id) => {
                            format!("Epic not found: {missing_id}")
                        }
                        _ => e.to_string(),
                    };
                    (ErrorCode::INVALID_PARAMS, msg)
                } else {
                    (
                        ErrorCode::INTERNAL_ERROR,
                        format!("Failed to create task: {e}"),
                    )
                };
                McpError {
                    code,
                    message: Cow::from(message),
                    data: None,
                }
            })?;

        crate::epic_design_review::observe(&self.cas_root, &id)
            .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR,
                format!("Task created, but epic design review trigger could not be evaluated: {error}")))?;
        crate::tools::service::mutation_receipt::task_committed(&id);
        let triage_notice = if task.assignee.is_some() {
            crate::finding_triage::staffing_notice(&self.cas_root, std::slice::from_ref(&task.id))
        } else { String::new() };
        let mut assignment_warning = match crate::task_assignment::enqueue(&self.cas_root, &task) {
            Ok(_) => String::new(),
            Err(error) => format!("\nAssignment persisted but dispatch could not be queued: {error}. Send the worker a coordination message."),
        };

        if task.assignee.is_some() {
            assignment_warning.push_str(&crate::task_assignment::privileged_assignment_note(&self.cas_root, &task));
            assignment_warning.push_str(&epic_lane::assignment_branch_note(&self.cas_root, task_store.as_ref(), &task));
            assignment_warning.push_str(&epic_lane::published_release_note(&self.cas_root, task_store.as_ref(), &task));
        }

        // Recall before indexing this task so an epic cannot surface itself as
        // "prior context" and turn an otherwise clean create receipt noisy.
        // cas-3e41 (GH #993): every task create, not only an epic, pushes the
        // domain-matched rules and memories back to the creating supervisor.
        // cas-1630: a follow-up citing commits its epic's branch lacks.
        let cited_commit_warning = epic_id
            .as_deref()
            .and_then(|epic| {
                let store = self.open_task_store().ok()?;
                let epic = store.get(epic).ok()?;
                let repo = self.cas_root.parent()?.to_path_buf();
                let text = format!(
                    "{}\n{}\n{}",
                    task.title,
                    task.description,
                    task.acceptance_criteria
                );
                Some(epic_lane::cited_commit_warning(&repo, store.as_ref(), &epic, &text))
            })
            .unwrap_or_default();
        let related_context = sibling_warning
            + &cited_commit_warning
            + &self
                .related_recall(&task_recall_query(
                    &task.title,
                    &task.labels,
                    &task.description,
                ))
                .unwrap_or_default()
            + default_target_warning.as_deref().unwrap_or_default()
            + &crate::task_assignment::test_policy_note(&task.acceptance_criteria)
            + &crate::task_assignment::acceptance_proof_warning(&task.acceptance_criteria)
            + &issue_hint_note;

        if let Ok(search) = self.open_search_index() {
            let _ = search.index_task(&task);
        }

        // GH #1216 (cas-cf8e0): an explicit `epic/` target_branch is the
        // epic's lane. Record it as epic.branch, which children and
        // worktree_merge follow, and create no auto lane.
        // cas-0d51: tracking-only epics intentionally stay branchless so
        // children deliver directly to the epic's target branch (typically main).
        let new_epic_without_branch = task.task_type == crate::types::TaskType::Epic
            && !task.is_tracking_only_epic()
            && task.branch.as_deref().unwrap_or("").is_empty();
        let adopted_lane = new_epic_without_branch
            .then(|| epic_lane::adopted_epic_lane(target_branch))
            .flatten()
            .zip(task.deliverables.work_target.as_ref());
        let branch_info = if task.is_tracking_only_epic() {
            let landing = task
                .deliverables
                .work_target
                .as_ref()
                .map(|target| format!("{} @ {}", target.repo_selector, target.target_branch))
                .unwrap_or_else(|| "default trunk".to_string());
            Some(format!(
                "\n\n📋 Tracking-only epic: no epic branch created; children deliver directly to {landing}."
            ))
        } else if let Some((lane, target)) = adopted_lane {
            let context = super::repo_context::resolve_repo_context(&self.cas_root, target)
                .map_err(|message| McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(message),
                    data: None,
                })?;
            let (receipt, origin) = epic_lane::ensure_adopted_lane(&context.repo_root, lane);
            let task_store = self.open_task_store()?;
            if let Ok(mut updated_task) = task_store.get(&id) {
                updated_task.branch = Some(lane.to_string());
                updated_task.deliverables.epic_branch_origin = origin;
                let _ = task_store.update(&updated_task);
            }
            Some(receipt)
        } else if new_epic_without_branch {
            // Auto-create epic branch for all other epic creates (regardless of
            // start flag). Epics get a branch (not a worktree); workers get
            // worktrees when spawned.
            use crate::worktree::GitOperations;

            let declared_context = match task.deliverables.work_target.as_ref() {
                Some(target) => Some(
                    super::repo_context::resolve_repo_context(&self.cas_root, target).map_err(
                        |message| McpError {
                            code: ErrorCode::INVALID_PARAMS,
                            message: Cow::from(message),
                            data: None,
                        },
                    )?,
                ),
                None => None,
            };
            let project_root = declared_context
                .as_ref()
                .map(|context| context.repo_root.as_path())
                .unwrap_or_else(|| self.cas_root.parent().unwrap_or(&self.cas_root));

            // Try to create epic branch using git operations directly
            // This works regardless of whether worktrees are enabled
            if GitOperations::is_git_available() {
                if let Ok(git_ops) =
                    GitOperations::detect_repo_root(project_root).map(GitOperations::new)
                {
                    let branch_name = crate::tools::epic_branch_name(&task.title, &id);
                    // Base epic branches on the configured trunk, never on
                    // the caller's incidental HEAD (cas-dc28).
                    let trunk = declared_context
                        .as_ref()
                        .map_or_else(|| git_ops.default_branch(), |context| Ok(context.target_branch.clone()));
                    // The supervisor checkout normally never checks out its
                    // delivery branch. Resolve the fetched tracking ref before
                    // cutting the epic so its stale local copy cannot backdate
                    // every worker that later inherits this branch.
                    let base = trunk.and_then(|trunk| Ok((git_ops.resolve_fresh_base(&trunk)?, trunk)));
                    let (resolved, trunk) = match base {
                        Ok(base) => base,
                        Err(error) => {
                            return Ok(Self::success(format!(
                                "Created task: {} - {} (P{}){}{}{}{}\n\n⚠️ No epic branch was created: {error}",
                                id,
                                task.title,
                                task.priority.0,
                                assignee_receipt,
                                related_context,
                                no_code_external_ref_guidance(&task),
                                assignment_warning + &triage_notice,
                            )));
                        }
                    };
                    // cas-a85e (GH #99): trunk stays the default anchor, but a
                    // checkout sitting on the PREVIOUS epic branch must not
                    // silently strand that epic's commits — base from it, or
                    // say plainly what was left out.
                    let base_choice = git_ops.resolve_epic_base(&resolved.branch_ref);
                    let base_ref = base_choice.base_ref.clone();
                    let base_sha = if base_choice.used_head {
                        git_ops.ref_sha(&base_ref).unwrap_or_default()
                    } else {
                        resolved.sha.clone()
                    };
                    // cas-1630: an epic created blocked_by an open epic is its
                    // successor. Cut it from the predecessor's fresh tip, so
                    // follow-ups on that unreleased code can start; its
                    // delivery target is unchanged.
                    let predecessor = self
                        .open_task_store()
                        .ok()
                        .and_then(|store| epic_lane::open_predecessor_epic(store.as_ref(), &blocked_by_ids))
                        .and_then(|(id, branch)| {
                            // resolve_fresh_base reports success with an empty
                            // SHA for a branch that exists neither locally nor
                            // on origin (another repo, or deleted). Stack only
                            // on a tip that resolves to a commit here, falling
                            // back to a local-only lane, else to trunk.
                            let resolves = |sha: &str| {
                                !sha.is_empty()
                                    && git_ops.ref_sha(&format!("{sha}^{{commit}}")).is_ok()
                            };
                            match git_ops.resolve_fresh_base(&branch) {
                                Ok(fresh) if resolves(&fresh.sha) => {
                                    Some((id, branch, fresh.branch_ref, fresh.sha))
                                }
                                _ => git_ops
                                    .ref_sha(&branch)
                                    .ok()
                                    .filter(|sha| resolves(sha))
                                    .map(|sha| (id, branch.clone(), branch, sha)),
                            }
                        });
                    let (base_ref, base_sha) = match &predecessor {
                        Some((_, _, predecessor_ref, sha)) => (predecessor_ref.clone(), sha.clone()),
                        None => (base_ref, base_sha),
                    };
                    let sha_preview = &base_sha[..base_sha.len().min(8)];
                    match git_ops.create_branch_from(&branch_name, &base_sha) {
                        Ok(created) => {
                            // Update epic with branch info (no worktree)
                            let task_store = self.open_task_store()?;
                            if let Ok(mut updated_task) = task_store.get(&id) {
                                if updated_task.branch.as_deref().unwrap_or("").is_empty() {
                                    updated_task.branch = Some(branch_name.clone());
                                    updated_task.deliverables.epic_branch_origin = epic_lane::branch_origin(&branch_name);
                                }
                                // A newly-created epic owns its coordination
                                // branch. Persist that same canonical ref as
                                // its WorkTarget so child creation, spawn, and
                                // close all consume recorded authority rather
                                // than re-slugging the title later.
                                if updated_task.deliverables.work_target.is_none()
                                    && let Some(repo) = project_root.to_str()
                                {
                                    match super::repo_context::declare_work_target(
                                        &self.cas_root,
                                        Some(repo),
                                        Some(&branch_name),
                                    ) {
                                        Ok(target) => {
                                            updated_task.deliverables.work_target = target;
                                        }
                                        Err(error) => {
                                            serve_stderr!(
                                                "[Cassy] Warning: Failed to persist epic WorkTarget for {branch_name}: {error}"
                                            );
                                        }
                                    }
                                }
                                let _ = task_store.update(&updated_task);
                            }

                            // Push to origin only when explicitly enabled
                            let push_enabled = std::env::var("CAS_PUSH_EPIC_BRANCH")
                                .map(|v| {
                                    let v = v.to_ascii_lowercase();
                                    v == "1" || v == "true" || v == "on"
                                })
                                .unwrap_or(false);
                            let push_state = if !push_enabled {
                                "Push state: local-only (CAS_PUSH_EPIC_BRANCH is disabled); it will be published on first focus or spawn."
                                    .to_string()
                            } else if created {
                                match git_ops.push_branch(&branch_name) {
                                    Ok(()) => {
                                        format!("Push state: published {branch_name} to origin.")
                                    }
                                    Err(error) => format!(
                                        "Push state: local-only; publishing {branch_name} to origin failed: {error}."
                                    ),
                                }
                            } else {
                                format!(
                                    "Push state: local branch {branch_name} already existed; publication will be checked on first focus or spawn."
                                )
                            };

                            let divergence = match &predecessor {
                                Some((id, branch, _, _)) => format!(
                                    "\n   STACKED ON PREDECESSOR: {id} ({branch}) is open, so this epic starts from its tip. Merge {branch} into {branch_name} again until {id} lands on '{trunk}'."
                                ),
                                None => base_choice
                                    .notice
                                    .as_deref()
                                    .map(|notice| format!("\n   {notice}"))
                                    .unwrap_or_default(),
                            };
                            let freshness = (predecessor.is_none()
                                && !base_choice.used_head
                                && resolved.behind_count > 0)
                                .then(|| {
                                    if resolved.used_remote {
                                        format!(
                                            "\n   BASE REFRESHED: local '{trunk}' was {} commit(s) behind; used '{}' @ {sha_preview}.",
                                            resolved.behind_count, resolved.branch_ref
                                        )
                                    } else {
                                        format!(
                                            "\n   BASE REF DIVERGED: local '{trunk}' has {} local-only and {} remote-only commit(s); used local '{base_ref}' @ {sha_preview}.",
                                            resolved.ahead_count, resolved.behind_count
                                        )
                                    }
                                })
                                .unwrap_or_default();
                            let explicit_base =
                                epic_lane::explicit_base_note(target_branch, &branch_name);
                            Some(format!(
                                "\n\n🌿 Epic branch created: {branch_name}\n   Base: '{base_ref}' @ {sha_preview}. Workers will branch from this when spawned.\n   {push_state}{freshness}{divergence}{explicit_base}"
                            ))
                        }
                        Err(e) => {
                            // The epic stands without a branch; say so.
                            Some(format!("\n\n⚠️ No epic branch was created: {e}"))
                        }
                    }
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };

        let inherited_receipt = active_binding
            .as_ref()
            .map(|(source, epic, target)| {
                let mut receipt = format!(
                    "\nInherited epic: {} (active task {source})",
                    epic.as_deref().unwrap_or("(standalone)")
                );
                if let Some(target) = target {
                    receipt.push_str(&format!(
                        "\n  Repository: {}\n  Branch: {}",
                        target.repo_selector, target.target_branch
                    ));
                } else {
                    receipt.push_str("\n  Work target: (unbound)");
                }
                receipt
            })
            .unwrap_or_default();
        crate::quality_ledger::bug_labelled(
            &self.cas_root,
            &id,
            &task.title,
            task.task_type,
            &task.labels,
            None,
        );
        crate::quality_ledger::rendered_escape(&self.cas_root, &task);
        crate::quality_ledger::bug_filed(
            &self.cas_root,
            &id,
            &task.title,
            task.task_type,
            task.priority.0,
            task.created_at,
        );
        Ok(Self::success(format!(
            "Created task: {} - {} (P{}){}{}{}{}{}{}",
            id,
            task.title,
            task.priority.0,
            inherited_receipt,
            assignee_receipt,
            branch_info.unwrap_or_default() + &related_context,
            no_code_external_ref_guidance(&task),
            assignment_warning,
            policy_override_tags,
        ) + &crate::factory_build_routing::platform_prefix_warning(&task.title, &task.risk)
            .map(|warning| format!("\n\n{warning}"))
            .unwrap_or_default()))
    }

    // gate-audit[force]: bypass G-15 Starts despite an actual peer claim; peer_notes carries the successful tag.
    async fn start_task_with_principal(
        &self, req: TaskStartRequest, mut principal: Option<crate::worker_task_queue::QueueStartPrincipal<'_>>,
    ) -> Result<CallToolResult, McpError> {
        let mut queued_start = principal.is_some();
        let agent_id = match principal.as_ref() {
            Some(principal) => principal.agent().id.clone(),
            None => self.get_agent_id()?,
        };
        let agents = self.open_agent_store()?;
        let worker = agents.get(&agent_id).ok().filter(|a| a.role == cas_types::AgentRole::Worker);
        let load_worker_queue = || worker.as_ref().filter(|a| a.factory_session.is_some())
            .map(|worker| cas_store::worker_task_queue_store::SqliteWorkerTaskQueueStore::open(&self.cas_root)
                .and_then(|queues| queues.get(worker.factory_session.as_deref().unwrap_or_default(), &worker.name)))
            .transpose().map_err(|e| Self::error(ErrorCode::INTERNAL_ERROR, e.to_string()));
        let mut worker_queue = load_worker_queue()?;
        let queue_enabled = worker_queue.as_ref().is_some_and(|queue|
            queue.current_task.is_some() || queue.starting || !queue.pending.is_empty());
        let _start_lock = if queued_start { None } else {
            match worker.as_ref().filter(|a| a.factory_session.is_some()) {
                Some(worker) if queue_enabled => Some(crate::worker_task_queue::worker_lock(
                    &self.cas_root, worker, "start")?),
                Some(worker) => Some(crate::worker_task_queue::wait_for_worker_start(
                    &self.cas_root, worker).await?),
                None => None,
            }
        };
        // Even a plain start fences first queue configuration/refill. Re-read
        // after waiting so any queue configured before us is observed.
        if _start_lock.is_some() {
            worker_queue = load_worker_queue()?;
        }
        let queue_enabled = worker_queue.as_ref().is_some_and(|queue|
            queue.current_task.is_some() || queue.starting || !queue.pending.is_empty());
        // gate[G-09 start]: Queued-start consistency (fresh context, snapshot changed, declared target)
        if let (Some(queue), Some(worker)) = (worker_queue.as_ref(), worker.as_ref())
            && queue.current_task.as_deref() == Some(req.id.as_str())
            && queue.context_reset_from.as_deref() == Some(crate::worker_task_queue::conversation_generation(worker).as_str())
        {
            return Err(Self::error(ErrorCode::INVALID_PARAMS,
                crate::gates::tag("G-09", "Queued successor is waiting for a fresh context; the daemon will restart this worker before it starts that task")));
        }
        if !queued_start && let Some(queue) = worker_queue.as_ref() {
            if queue.starting && queue.current_task.as_deref() == Some(req.id.as_str()) {
                queued_start = true;
            } else if queue.starting && !queue.current_started {
                return Err(Self::error(ErrorCode::INVALID_PARAMS,
                    crate::gates::tag("G-09", "The worker has a reserved queue task; resolve or start that task before starting another")));
            }
        }
        let task_store = self.open_task_store()?;

        if queue_enabled && let Some(worker) = worker.as_ref() {
            // GH #1695: a close saved with its active verification dispatch
            // resumes on the verdict without the worker; it is not WIP.
            let handed_off = |id: &str| task_store.get(id).is_ok_and(|task| {
                task.pending_verification
                    && task.deliverables.no_delivery_close_intent.as_ref().is_some_and(|intent|
                        cas_store::get_latest_verification_dispatch(&self.cas_root, id).ok().flatten()
                            .is_some_and(|dispatch| dispatch.id == intent.dispatch_id && matches!(dispatch.state,
                                cas_types::VerificationDispatchState::Pending | cas_types::VerificationDispatchState::Claimed)))
            });
            let mut active = task_store.list(Some(TaskStatus::InProgress))
                .map_err(|e| Self::error(ErrorCode::INTERNAL_ERROR, e.to_string()))?
                .into_iter().filter(|task| task.id != req.id
                    && !matches!(task.task_type, TaskType::Epic | TaskType::Gate)
                    && cas_types::task_assignee_matches(task.assignee.as_deref(), &worker.id, &worker.name))
                .map(|task| task.id).collect::<Vec<_>>();
            active.extend(crate::worker_task_queue::unfinished_worker_leases(task_store.as_ref(), agents.as_ref(), worker)
                .map_err(|e| Self::error(ErrorCode::INTERNAL_ERROR, e.to_string()))?
                .into_iter().filter(|lease| lease.task_id != req.id)
                .map(|lease| lease.task_id));
            active.retain(|id| !handed_off(id));
            active.sort();
            active.dedup();
            // gate[G-08 start]: Single active WIP per worker
            if !active.is_empty() {
                let prefix = self.guidance_prefix();
                let holds = active.iter().map(|id|
                    format!("{prefix}task action=update id={id} status=blocked"))
                    .collect::<Vec<_>>().join("\n");
                return Err(Self::error(ErrorCode::INVALID_PARAMS, crate::gates::tag("G-08", format!(
                    "Cannot start task {} while {} has active work: {}. Finish active work before starting unrelated work. For returned-delivery recovery, checkpoint the unfinished branch and put its task on hold:\n{holds}\nThen switch to the returned task's recorded branch (see `{prefix}task action=show id={} full=true`) and retry `{prefix}task action=start id={}`. The held successor keeps its queue slot. After the returned delivery is parked, switch back, set the held task open and start it again.",
                    req.id, worker.name, active.join(", "), req.id, req.id))));
            }
        }

        let mut task = task_store.get(&req.id).map_err(|e| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!("Task not found: {e}")),
            data: None,
        })?;

        let resolve_declared_repo = |task: &Task| {
            task.deliverables.work_target.as_ref()
                .map(|target| super::repo_context::resolve_repo_context(&self.cas_root, target))
                .transpose()
                .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))
        };
        let resuming_awaiting_merge = task.status == TaskStatus::AwaitingMerge;
        let (parked_repo_context, live_conflict) = if resuming_awaiting_merge && !task.deliverables.merge_conflicted {
            let context = resolve_declared_repo(&task)?;
            let conflict = context.as_ref().and_then(|context| {
                let tip = task.deliverables.factory_branch_anchor.as_deref()
                    .or(task.deliverables.parked_branch.as_deref())?;
                parked_tip_target_conflicts(&context.repo_root, &context.target_branch, tip)
            });
            if conflict.is_none() {
                // gate[G-05 start]: Clean AwaitingMerge task cannot be restarted by worker
                return Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    close_ops::gate_text::awaiting_merge_start_refusal(
                        &req.id,
                        self.supervisor_guidance_prefix().unwrap_or(""),
                    ),
                ));
            }
            (context, conflict)
        } else {
            (None, None)
        };

        let claim_error = |error| super::repeat_review::lease_claim_error(error, |error| Self::error(
            ErrorCode::INTERNAL_ERROR,
            format!("Failed to claim task before start: {error}"),
        ));
        let repair_review = if !task.is_terminal() {
            agents.preview_task_claim(&task.id, &agent_id).map_err(claim_error)?
        } else {
            None
        };
        if let Some(worker) = worker.as_ref() {
            crate::worker_lifecycle::ensure_assignment(task_store.as_ref(), worker, &task)
                .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
        }
        let _queue_lock = if queued_start {
            let worker = worker.as_ref().ok_or_else(|| Self::error(ErrorCode::INVALID_PARAMS,
                crate::gates::tag("G-09", "Queued start requires its registered worker")))?;
            let artifact_id = repair_review.as_deref();
            let lock = if task.status != TaskStatus::Open {
                None
            } else if let Some(principal) = principal.as_mut() {
                principal.persist_review(artifact_id)?;
                None
            } else {
                Some(crate::worker_task_queue::checkpoint_reserved_start_review(
                    &self.cas_root, worker, &req.id, artifact_id,
                )?)
            };
            // GH #2592: a queue-reserved successor meets its removed checkout
            // here, before the branch logic below. Resolution errors are the
            // later declared-repo lookup's to report.
            if let Ok(Some(context)) = resolve_declared_repo(&task)
                && let Some(clone) = worker.metadata.get("clone_path")
            {
                restore_removed_worker_checkout(
                    worker, std::path::Path::new(clone), &context.repo_root, &context.target_branch, true,
                ).map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
            }
            crate::worker_task_queue::ensure_owned_queue_checkout(&self.cas_root, worker, Some(&req.id))?;
            lock
        } else { None };

        crate::task_assignment::ensure_review_assignment(
            task.review_dispatch_id.as_deref(),
            agents.get(&agent_id).ok().filter(|agent| agent.is_alive()).map(|agent| agent.role),
        ).map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;

        let mut queued_start_snapshot = queued_start.then(|| task.clone());
        let branch_start_snapshot = task.clone();

        // cas-a0d2: an unattributed row is adopted into this project here. The
        // in-progress write below persists it, so the repair survives and every
        // later ownership check (claim, mine, board filters) agrees.
        if let Some(adopted) = super::ensure_task_origin(&task, &self.cas_root, "start")? {
            task.origin_project = Some(adopted);
        }

        if task.is_terminal() {
            // cas-3c23: this message used to tell EVERY caller "Use reopen
            // first" — a factory worker follows that verbatim, reopens an
            // already-merged task, re-verifies already-shipped code, and
            // re-closes it (the cas-a7c8 thrash loop). Reopen is now a
            // supervisor-only action (see `cas_task_reopen`), so the
            // guidance must differ by role: a supervisor may still reopen,
            // a worker must not.
            // cas-b269 review: do NOT clear halt_task_work here — failed
            // starts must preserve the urgent-stop halt.
            // gate[G-04 start]: Terminal task cannot start
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                crate::gates::tag("G-04", if crate::harness_policy::is_supervisor_from_env() {
                    "Cannot start a terminal task. Use reopen first if this task \
                     genuinely needs rework."
                        .to_string()
                } else {
                    format!(
                        "Cannot start a terminal task. Task {} is {} — do not \
                         reopen it; report to your supervisor if you believe \
                         this task needs rework.",
                        req.id, task.status
                    )
                }),
            ));
        }

        let declared_repo_context = match parked_repo_context {
            Some(context) => Some(context),
            None => resolve_declared_repo(&task)?,
        };

        // Artifact-only work does not own the shared repository checkout.
        // Keep branch checks and start boundaries for isolated worker trees.
        let shared_no_code_start = task.execution_note.as_deref() == Some("no-code")
            && declared_repo_context.as_ref().is_some_and(|context| {
                worker.as_ref().is_some_and(|worker| {
                    let checkout = worker.metadata.get("clone_path")
                        .map(std::path::Path::new).unwrap_or(&context.repo_root);
                    checkout.canonicalize().is_ok_and(|root| root == context.repo_root)
                })
            });

        // Use the commit guard's identity predicate before claiming QA or
        // mutating the task, lease or checkout. A foreign factory ref must not
        // silently fall back to the reusable worker lane (cas-b153).
        // gate[G-10 start]: Worker lane identity (foreign, occupied, parked, dirty or unresolved lane)
        if !shared_no_code_start
            && let Some(worker) = worker.as_ref()
            && let Some(checkout) = worker.metadata.get("clone_path")
                .map(std::path::Path::new)
                .or_else(|| declared_repo_context.as_ref().map(|context| context.repo_root.as_path()))
            && let Some(branch) = crate::factory_isolation::branch_at(checkout)
            && matches!(
                crate::factory_isolation::classify_worker_binding(&worker.name, Some(&branch)),
                crate::factory_isolation::WorkerBinding::Sibling { .. }
                    | crate::factory_isolation::WorkerBinding::Unowned
            )
        {
            // GH #2844: another worker's recorded delivery branch is adopted
            // with its tip, never replaced by a fresh cut from the target.
            if crate::factory_isolation::is_recorded_delivery_branch(&task, &branch) {
                return Err(Self::error(ErrorCode::INVALID_PARAMS, crate::gates::tag("G-10", format!(
                    "Cannot start task {}: '{branch}' is this task's recorded delivery branch, not worker '{}'s factory branch. {}",
                    task.id, worker.name,
                    crate::factory_isolation::adopt_recorded_delivery_advice(&worker.name, &task.id),
                ))));
            }
            let own = crate::factory_isolation::worker_task_branch(&worker.name, &task.id);
            let base = declared_repo_context.as_ref().map(|context| context.target_branch.clone())
                .unwrap_or_else(|| crate::factory_isolation::expected_worker_branch(&worker.name));
            let [switch] = GitOperations::git_remedies([&["switch", "-c", &own, &base]])
                .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
            return Err(Self::error(ErrorCode::INVALID_PARAMS, crate::gates::tag("G-10", format!(
                "Cannot start task {}: '{branch}' is not worker '{}'s factory branch.\n\
                 Use your own per-task branch '{own}' before starting:\n{switch}",
                task.id, worker.name,
            ))));
        }

        // cas-619f: a QA work item may never be started by the implementer of
        // the delivery it reviews; starting it claims the round.
        let qa_claim_note = self.claim_qa_round_on_start(&task, principal.as_ref().map(|p| p.agent().id.as_str()))?.unwrap_or_default();
        // cas-31a3: the QA preflight (cas-d5c1) appends its report to this
        // task's notes in the store. The start writes `task` back below, so
        // take the notes as they are now; the copy read above would overwrite
        // the ready report with the notes from before it.
        if !qa_claim_note.is_empty()
            && let Ok(fresh) = task_store.get(&req.id)
        {
            if let Some(expected) = queued_start_snapshot.as_mut() {
                let mut comparable = fresh.clone();
                comparable.notes = expected.notes.clone();
                comparable.updated_at = expected.updated_at;
                if serde_json::to_value(&comparable).ok() != serde_json::to_value(&*expected).ok() {
                    return Err(Self::error(ErrorCode::INVALID_PARAMS,
                        crate::gates::tag("G-09", "Queued task changed during QA preflight; retry before preparing Git")));
                }
                *expected = fresh.clone();
            }
            task.notes = fresh.notes;
        }

        crate::phase_outcome::check(&self.cas_root, task_store.as_ref(), &req.id, false)
            .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
        let open_blocker_ids = super::open_blocker_ids(task_store.as_ref(), &req.id)?;
        super::ensure_no_start_gates(task_store.as_ref(), &req.id)?;
        super::ensure_no_external_blockers(&self.cas_root, &req.id, "start")?;
        let mut blocker_warning = if open_blocker_ids.is_empty() {
            qa_claim_note
        } else {
            format!(
                "{qa_claim_note}\n⚠️ STARTING WITH OPEN BLOCKERS: {}. Start is allowed for parallel preparation, but close remains gated until these tasks are done.",
                open_blocker_ids.join(", ")
            )
        };

        if let Some(snapshot) = queued_start_snapshot.as_ref() {
            let fresh = task_store.get(&req.id).map_err(|e| Self::error(ErrorCode::INTERNAL_ERROR, e.to_string()))?;
            if snapshot.status != TaskStatus::Open || worker.as_ref().map_or(
                snapshot.assignee.is_some(),
                |worker| !cas_types::task_assignee_matches(snapshot.assignee.as_deref(), &worker.id, &worker.name),
            )
                || serde_json::to_value(snapshot).ok() != serde_json::to_value(&fresh).ok() {
                return Err(Self::error(ErrorCode::INVALID_PARAMS, crate::gates::tag("G-09", "Queued task changed before start; no Git or lease mutation was applied")));
            }
        }

        if queued_start && declared_repo_context.is_none() {
            return Err(Self::error(ErrorCode::INVALID_PARAMS,
                crate::gates::tag("G-09", "Queued task needs a declared work target before its branch can be allocated")));
        }

        if resuming_awaiting_merge {
            if let Some((target_ref, paths)) = live_conflict.as_ref() {
                task.notes = format!(
                    "{}{}[{}] ✅ DECISION parked tip conflicts with {target_ref} in {}; owner resumes for a conflict-only repair (cas-2bdf). Merge the target into the branch rather than rebasing: prior test receipts stay valid when the resolution touches only CHANGELOG.md or generated hub-web/dist files",
                    task.notes,
                    if task.notes.is_empty() { "" } else { "\n\n" },
                    chrono::Utc::now().format("%Y-%m-%d %H:%M"),
                    paths.join(", "),
                );
            }

            let now = chrono::Utc::now();
            let parked_branch = task.deliverables.parked_branch.as_deref()
                .unwrap_or("the parked factory branch");
            let audit = audit::merge_recovery_note(now, parked_branch, task.delivery_mode);
            task.notes = if task.notes.is_empty() {
                audit
            } else {
                format!("{}\n\n{}", task.notes, audit)
            };
        }

        crate::epic_design_review::ensure_staffing_allowed(&self.cas_root, &req.id)
            .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error.to_string()))?;

        // The caller or validated queue principal owns this execution lease.
        let agent_store = self.open_agent_store()?;

        // A supervisor may grant exactly this registration one start. Check
        // before worker-assignee checks or worktree mutation; force is not
        // authority to take a child promised to a peer.
        // gate[G-07 start]: Epic split hold (supervisor-granted start)
        let split_note = match crate::cloud::epic_split::split_hold_for(&self.cas_root, &req.id) {
            Some(hold) => {
                let agent = agent_store.get(&agent_id).ok();
                let authorization = task.deliverables.split_takeover.as_ref().filter(|authorization| {
                    authorization.split_id == hold.split_id
                        && authorization.worker_id == agent_id
                        && !authorization.supervisor_id.is_empty()
                        && !authorization.reason.trim().is_empty()
                        && agent.as_ref().is_some_and(|agent| {
                            agent.role == cas_types::AgentRole::Worker
                                && super::task_assignee_matches_agent(
                                    agent_store.as_ref(), task.assignee.as_deref(), agent,
                                )
                        })
                });
                match authorization {
                    Some(authorization) => crate::gates::override_tag("G-07", hold.override_note(&req.id, authorization)),
                    None => return Err(Self::error(
                        ErrorCode::INVALID_PARAMS,
                        hold.refusal(&req.id, &crate::tools::core::guidance::caller_prefix()),
                    )),
                }
            }
            None => String::new(),
        };
        // Cloud admission below awaits I/O. A reassignment or another start
        // must invalidate this snapshot before its grant can be consumed.
        let split_start_snapshot = (!split_note.is_empty()).then(|| task.clone());

        // cas-7844 / GH #259: Gate tasks are supervisor-owned decisions,
        // not worker execution. Reuse the same live registered-supervisor
        // resolver as the other non-delivery terminal outcomes so env-role
        // spoofing cannot authorize the start.
        if task.task_type == crate::types::TaskType::Gate {
            self.resolve_live_supervisor_authority().map_err(|error| {
                Self::error(
                    ErrorCode::INVALID_PARAMS,
                    close_ops::gate_supervisor_authority_error("START", error),
                )
            })?;
        }

        // Check agent role for supervisor/worker-specific logic
        let is_worker = agent_store
            .get(&agent_id)
            .map(|a| a.role == cas_types::AgentRole::Worker)
            .unwrap_or(false);
        // Anchors identify prior work; they must not bypass the foreign-commit
        // check when an Open task resumes after review.
        let mut factory_branch_start = None;
        let mut delivery_base_repo = None;
        let mut reassigned_branch = None;
        let mut current_checkout_branch = None;
        let reused_factory_branch_reset = if is_worker && !shared_no_code_start && task.deliverables.work_target.is_some() {
            if let Ok(worker) = agent_store.get(&agent_id) {
                // A declared WorkTarget is the only authoritative target. Do
                // not guess from the worker's incidental checkout when legacy
                // test/local tasks have no repository binding; that can make
                // an unrelated existing branch look like a foreign delivery.
                if let Some(context) = declared_repo_context.as_ref() {
                    let target_repo_root = &context.repo_root;
                    let target_branch = &context.target_branch;
                    let worker_checkout = worker
                        .metadata
                        .get("clone_path")
                        .map(std::path::Path::new)
                        .unwrap_or(target_repo_root);
                    // cas-22c6 (GH #2286): queued or direct, a start that
                    // would move this checkout's branch or HEAD waits while a
                    // detached run reads it or it holds uncommitted work
                    // (G-165). A start that keeps the checkout as it is, such
                    // as a same-branch resume, is never refused here. Every
                    // move below runs before the task, lease or checkout
                    // records change; artifact-only shared starts skip this
                    // block (GH #2022).
                    let admit_task = task.id.clone();
                    let admit_switch = || -> Result<(), String> {
                        if !worker.metadata.contains_key("clone_path") {
                            return Ok(());
                        }
                        crate::worker_task_queue::admit_checkout_switch(&self.cas_root, &worker, &admit_task)
                            .map_err(|error| error.message.into_owned())
                    };
                    restore_removed_worker_checkout(&worker, worker_checkout, target_repo_root, target_branch, false)
                        .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
                    let (worker_repo_root, _) = super::repo_context::git_layout(worker_checkout)
                        .map_err(|error| {
                            Self::error(
                                ErrorCode::INVALID_PARAMS,
                                format!("Cannot inspect worker checkout before task start: {error}"),
                            )
                        })?;
                    // gate[G-11 start]: Worker checkout belongs to another repository
                    if !super::repo_context::repo_answers_to(&worker_repo_root, &context.repo_selector)
                    {
                        return Err(Self::error(
                            ErrorCode::INVALID_PARAMS,
                            crate::gates::tag("G-11", "Cannot start task: worker checkout belongs to another repository"),
                        ));
                    }
                    // A completed per-task lane is owned just like the base
                    // lane. Reconcile the branch actually checked out so an
                    // accepted clean-idle assignment also starts on fresh code.
                    let checkout_branch = crate::factory_isolation::branch_at(worker_checkout);
                    let detached_checkout = checkout_branch.is_none();
                    // cas-ce0d: only a fresh assignment may allocate a new
                    // branch from detached HEAD; a resume must name its work.
                    if detached_checkout
                        && initial_factory_branch_reset_target(&task, task.status).is_none()
                    {
                        let own = task.deliverables.factory_branch_start.as_ref()
                            .map(|start| start.branch.clone())
                            .unwrap_or_else(|| crate::factory_isolation::worker_task_branch(&worker.name, &task.id));
                        return Err(Self::error(ErrorCode::INVALID_PARAMS, crate::gates::tag("G-10", format!(
                            "Cannot resume task from detached HEAD. Preserve detached work and switch to its recorded branch `{own}` before retrying task start."
                        ))));
                    }
                    let mut worker_branch = checkout_branch
                        .filter(|branch| {
                            crate::factory_isolation::classify_worker_binding(
                                &worker.name,
                                Some(branch),
                            ) == crate::factory_isolation::WorkerBinding::Own
                        })
                        .unwrap_or_else(|| {
                            crate::factory_isolation::expected_worker_branch(&worker.name)
                        });
                    // A preassigned replacement can already carry the retired
                    // worker's delivery. Keep that owned lane only when the
                    // same ancestry proof used at persistence permits succession;
                    // a fresh queued successor still gets its own target lane.
                    let inherited_reassignment = queued_start
                        && task.status == TaskStatus::Open
                        && cas_types::task_assignee_matches(task.assignee.as_deref(), &worker.id, &worker.name)
                        && task.deliverables.factory_branch_start.as_ref().is_some_and(|start| {
                            !cas_types::task_assignee_matches(Some(&start.assignee), &worker.id, &worker.name) && start.branch != worker_branch
                                && Some(&start.work_target) == task.deliverables.work_target.as_ref()
                        })
                        && super::rebind::reassigned_branch_start(
                            &self.cas_root, worker_checkout, &task, &worker, &worker_branch, queued_start,
                        ).is_some();
                    // GH #1353: both the reusable and per-task parked refs
                    // must remain stable while the next task starts.
                    let parked_branch_note = if (queued_start || detached_checkout)
                        && task.status == TaskStatus::Open && !inherited_reassignment {
                        let previous = worker_branch.clone();
                        worker_branch = checkout_task_beside_parked_delivery(
                            worker_checkout, &worker.name, &task.id, target_branch,
                            task.deliverables.factory_branch_start.is_none(), &admit_switch,
                        ).map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
                        Some(format!("\nTask start preserved {previous}; starting on {worker_branch}."))
                    } else if task.status == TaskStatus::Open {
                        crate::tools::worktree_head(worker_checkout)
                            .and_then(|tip| crate::tools::parked_delivery_at_tip(
                                task_store.as_ref(), &worker, &tip,
                            ))
                            .filter(|parked| parked.task_id != task.id
                                && crate::factory_isolation::branch_at(worker_checkout).as_deref()
                                    == Some(worker_branch.as_str()))
                            .map(|parked| {
                                let preserved = parked.branch.clone().unwrap_or_else(|| worker_branch.clone());
                                worker_branch = checkout_task_beside_parked_delivery(
                                    worker_checkout, &worker.name, &task.id, target_branch, false, &admit_switch,
                                ).map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
                                Ok::<_, McpError>(format!(
                                    "\n\n🔀 PARKED BRANCH PRESERVED: {} stays on {preserved} at {}. This task uses {worker_branch}.",
                                    parked.task_id, parked.tip,
                                ))
                            })
                            .transpose()?
                    } else {
                        None
                    };
                    // A proof-scope correction can reopen the same task while
                    // its delivery branch remains checked out. That branch is
                    // the task's own history, not a reusable worker lane to
                    // reconcile against a temporarily missing retarget.
                    // cas-dd0e: a fresh assignment has no work of its own to
                    // keep, so it never waits on a lane that still holds an
                    // earlier task's PR: it gets its own branch from the target.
                    let fresh_start =
                        initial_factory_branch_reset_target(&task, task.status).is_some();
                    let mut beside_note = None;
                    // cas-ff6c: another task's per-task branch is that task's
                    // delivery ref, never a reusable lane. A supervisor
                    // rebind that recorded this branch for the task is exempt.
                    if let Some(owner_task) = crate::factory_isolation::own_task_branch_task_id(
                        &worker.name,
                        &worker_branch,
                    )
                    .filter(|owner_task| {
                        *owner_task != task.id
                            && !owner_task.starts_with(&format!("{}-", task.id))
                    })
                        && task
                            .deliverables
                            .factory_branch_start
                            .as_ref()
                            .is_none_or(|start| start.branch != worker_branch)
                    {
                        if !fresh_start {
                            return Err(Self::error(
                                ErrorCode::INVALID_PARAMS,
                                crate::gates::tag("G-10", foreign_task_branch_start_refusal(
                                    worker_checkout,
                                    &worker.name,
                                    &worker_branch,
                                    owner_task,
                                    &task,
                                    target_branch,
                                )),
                            ));
                        }
                        let owner_task = owner_task.to_string();
                        let previous = worker_branch.clone();
                        worker_branch = checkout_task_beside_parked_delivery(
                            worker_checkout, &worker.name, &task.id, target_branch, false, &admit_switch,
                        ).map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
                        beside_note = Some(format!(
                            "\n\n🔀 TASK BRANCH CUT: {previous} stays {owner_task}'s delivery, unchanged. This task starts on {worker_branch} from `{target_branch}`."
                        ));
                    }
                    let is_current_task_branch = crate::factory_isolation::own_task_branch_task_id(
                        &worker.name,
                        &worker_branch,
                    )
                    .is_some_and(|owner_task| {
                        owner_task == task.id.as_str()
                            || owner_task.starts_with(&format!("{}-", task.id))
                    });
                    // cas-ff6c: another task's per-task branch is that task's
                    // delivery ref, never a reusable lane. A supervisor
                    // rebind that recorded this branch for the task is exempt.
                    if let Some(owner_task) = crate::factory_isolation::own_task_branch_task_id(
                        &worker.name,
                        &worker_branch,
                    )
                    .filter(|owner_task| {
                        *owner_task != task.id
                            && !owner_task.starts_with(&format!("{}-", task.id))
                    })
                        && task
                            .deliverables
                            .factory_branch_start
                            .as_ref()
                            .is_none_or(|start| start.branch != worker_branch)
                    {
                        return Err(Self::error(
                            ErrorCode::INVALID_PARAMS,
                            crate::gates::tag("G-10", foreign_task_branch_start_refusal(
                                worker_checkout,
                                &worker.name,
                                &worker_branch,
                                owner_task,
                                &task,
                                target_branch,
                            )),
                        ));
                    }
                    let mut reset_start_base = false;
                    let reset_note = if task.status == TaskStatus::Open && !is_current_task_branch {
                        let identity =
                            close_ops::task_commit_identity_in_repo(worker_checkout, &task, None)
                                .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
                        let spawn_parent = task_store
                            .epic_for_branch(target_branch)
                            .ok()
                            .flatten()
                            .and_then(|epic| epic.deliverables.work_target)
                            .map(|parent| parent.target_branch.trim().to_string())
                            .filter(|parent| !parent.is_empty() && parent != target_branch);
                        match reconcile_reused_factory_branch(
                            worker_checkout,
                            &worker.name,
                            &worker_branch,
                            &target_branch,
                            spawn_parent.as_deref(),
                            Some(&identity),
                            task.deliverables.factory_branch_start.as_ref().map(|start| start.branch.as_str()),
                            |tip| {
                                crate::tools::parked_delivery_at_tip(
                                    task_store.as_ref(),
                                    &worker,
                                    tip,
                                )
                                .filter(|parked| parked.task_id != task.id)
                                .map(|parked| parked.task_id)
                            },
                            &admit_switch,
                        ) {
                            Ok(ReusedFactoryBranchStart::Reset) => {
                                reset_start_base = true;
                                Some(format!(
                                    "\n\n🔄 REUSED FACTORY BRANCH RESET: {worker_branch} was already merged into `{target_branch}` and was reset to that target before starting."
                                ))
                            }
                            Ok(ReusedFactoryBranchStart::MovedFromParked {
                                task_id,
                                tip,
                                delivery_branch,
                            }) => Some(format!(
                                "\n\n🔀 PARKED BRANCH MOVED: {task_id} is parked for merge at anchor {tip}; that SHA is its delivery. \
                                 {worker_branch} was reset to `{target_branch}` for this task. \
                                 Don't force-push {worker_branch} while a PR is open on it.{}",
                                publish_parked_delivery_branch(
                                    worker_checkout,
                                    &task_id,
                                    delivery_branch.as_deref(),
                                ),
                            )),
                            Ok(ReusedFactoryBranchStart::Unchanged) => None,
                            Ok(ReusedFactoryBranchStart::Occupied { commit }) if fresh_start => {
                                let lane = worker_branch.clone();
                                let tip = crate::git_evidence::git_text(
                                    worker_checkout, &["log", "-1", "--format=%H (%s)", &lane],
                                ).ok_or_else(|| Self::error(
                                    ErrorCode::INVALID_PARAMS,
                                    format!("Cannot inspect retained branch {lane} before starting task {}.", task.id),
                                ))?;
                                let tip = tip.trim();
                                worker_branch = checkout_task_beside_parked_delivery(
                                    worker_checkout, &worker.name, &task.id, target_branch, false, &admit_switch,
                                ).map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
                                Some(format!(
                                    "\n\n🔀 TASK BRANCH CUT: {lane} stays unchanged at tip {tip}. Unattributed work outside `{target_branch}` includes {commit}. This task starts on {worker_branch} from `{target_branch}`, so its PR does not wait for that work."
                                ))
                            }
                            Ok(ReusedFactoryBranchStart::Occupied { commit }) => {
                                return Err(Self::error(
                                    ErrorCode::INVALID_PARAMS,
                                    crate::gates::tag("G-10", occupied_lane_refusal(&worker_branch, &commit, target_branch)),
                                ));
                            }
                            Err(message) => {
                                return Err(Self::error(ErrorCode::INVALID_PARAMS, crate::gates::tag("G-10", message)));
                            }
                        }
                    } else {
                        None
                    };
                    // Persist only with the successful InProgress transition
                    // below. Repeated starts preserve this boundary unless
                    // reconciliation actually reset the lane to its target;
                    // then the old base would attribute target history to it.
                    current_checkout_branch = Some(
                        crate::factory_isolation::branch_at(worker_checkout)
                            .unwrap_or_else(|| "(detached HEAD)".into()),
                    );
                    // Reassignment preserves prior deliveries. A queued,
                    // untouched successor can also adopt its fresh target;
                    // inspect before the guarded start write and shared audit.
                    let reassigned = task.deliverables.factory_branch_start.as_ref().is_some_and(|start| {
                            !cas_types::task_assignee_matches(Some(&start.assignee), &worker.id, &worker.name) && start.branch != worker_branch
                        })
                        && (task.assignee.is_none() || cas_types::task_assignee_matches(task.assignee.as_deref(), &worker.id, &worker.name));
                    if crate::factory_isolation::branch_at(worker_checkout).as_deref()
                        == Some(worker_branch.as_str())
                    {
                        if reassigned {
                            reassigned_branch = Some((
                                worker_checkout.to_path_buf(), worker.clone(), worker_branch,
                            ));
                        } else if task.deliverables.factory_branch_start.is_none() || reset_start_base {
                            delivery_base_repo = Some(worker_repo_root.clone());
                            let base_sha = GitOperations::new(worker_repo_root)
                                .ref_sha(&worker_branch)
                                .map_err(|error| {
                                    Self::error(
                                        ErrorCode::INVALID_PARAMS,
                                        format!("Cannot record task start base: {error}"),
                                    )
                                })?;
                            factory_branch_start = Some(cas_types::FactoryBranchStart {
                                work_target: task
                                    .deliverables
                                    .work_target
                                    .clone()
                                    .expect("declared target"),
                                assignee: task.assignee.clone().unwrap_or_else(|| worker.name.clone()),
                                branch: worker_branch,
                                base_sha,
                            });
                        }
                    }
                    parked_branch_note.or(beside_note).or(reset_note)
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };

        // cas-3558: reject a worker starting a task explicitly assigned to
        // someone else. This is the code-level half of the self-dispatch
        // guard — the skill-level half tells an idle worker to wait for an
        // explicit assignment instead of grabbing from `action=ready`. Only
        // fires for factory workers with a *pre-existing, different*
        // assignee: `assignee.is_none()` (the normal first-start case) and
        // Standard/interactive sessions are both exempt, so this can't
        // regress the auto-assign-on-start behavior above.
        if is_worker {
            if let (Ok(agent), Some(assignee)) =
                (agent_store.get(&agent_id), task.assignee.as_deref())
            {
                if !super::task_assignee_matches_agent(agent_store.as_ref(), Some(assignee), &agent)
                {
                    let assigned_identity =
                        super::agent_identity_label(agent_store.as_ref(), assignee);
                    let caller_identity = format!("{} ({})", agent.name, agent.id);
                    // gate[G-12 start]: Assignee mismatch (no self-dispatch)
                    return Err(Self::error(
                        ErrorCode::INVALID_PARAMS,
                        crate::gates::tag("G-12", format!(
                            "Task {} is assigned to {}, not you ({}). Do not self-dispatch — \
                            wait for an explicit assignment, or ask the supervisor to \
                            reassign it: {tool_prefix}task action=transfer id={} to_agent=<your-agent-id>",
                            req.id,
                            assigned_identity,
                            caller_identity,
                            req.id,
                            tool_prefix = self.supervisor_guidance_prefix().unwrap_or("")
                        )),
                    ));
                }
            }
        }

        // cas-7a19 (GH #305): a pre-assigned worker's startup prompt runs
        // `mine` -> `start` immediately after registration. A supervisor
        // correction queued while the pane was still booting can therefore
        // lose to this transition even though it predates registration. Gate
        // the transition on unread messages from the live owning supervisor
        // and surface those rows in this very tool result. This is a cheap
        // indexed query, not a poll/sleep: the common empty-inbox path proceeds
        // immediately, while a real correction gets one turn before work.
        //
        // Deliberately source-filtered: the daemon's own `director` task brief
        // is also unread during this window and must not defer every spawn.
        if is_worker
            && task.status == TaskStatus::Open
            && let Ok(worker) = agent_store.get(&agent_id)
            && task.assignee.as_deref().is_some_and(|assignee| {
                super::task_assignee_matches_agent(agent_store.as_ref(), Some(assignee), &worker)
            })
            && let Some(factory_session) = worker.factory_session.as_deref()
        {
            let mut supervisor_sources = vec!["supervisor".to_string()];
            if let Ok(agents) = agent_store.list(None) {
                for agent in agents.into_iter().filter(|agent| {
                    agent.role == cas_types::AgentRole::Supervisor
                        && agent.visible_to_factory_session(Some(factory_session))
                }) {
                    for source in [agent.name, agent.id] {
                        if !supervisor_sources
                            .iter()
                            .any(|known| known.eq_ignore_ascii_case(&source))
                        {
                            supervisor_sources.push(source);
                        }
                    }
                }
            }
            let source_refs = supervisor_sources
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>();
            let queue = crate::store::open_prompt_queue_store(&self.cas_root).map_err(|error| {
                Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    format!(
                        "Could not inspect queued supervisor corrections before start: {error}"
                    ),
                )
            })?;
            let corrections = queue
                .surface_unseen_from_sources_for_recipient(
                    &worker.name,
                    Some(factory_session),
                    &source_refs,
                    20,
                )
                .map_err(|error| {
                    Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        format!(
                            "Could not surface queued supervisor corrections before start: {error}"
                        ),
                    )
                })?;
            // gate[G-13 start]: Task start deferred for unread supervisor messages
            if !corrections.is_empty() {
                let rendered = corrections
                    .iter()
                    .map(|message| {
                        format!(
                            "Message from {} (notification {}):\n{}",
                            message.source, message.id, message.prompt
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n---\n\n");
                return Err(Self::error(
                    ErrorCode::INVALID_REQUEST,
                    crate::gates::tag("G-13", format!(
                        "TASK START DEFERRED: {} queued supervisor message(s) must be read before task {} starts. No lease or task status transition was applied. Act on the message(s) below, then retry the task start for {}.\n\n{}",
                        corrections.len(),
                        req.id,
                        req.id,
                        rendered
                    )),
                ));
            }
        }

        // Check if supervisor is trying to start an ordinary non-epic task.
        // Gate is the deliberate narrow exception: the authority check above
        // already proved the caller is a live registered supervisor.
        if let Ok(agent) = agent_store.get(&agent_id) {
            // gate[G-14 start]: Supervisors cannot start non-epic tasks
            if agent.role == cas_types::AgentRole::Supervisor
                && !matches!(
                    task.task_type,
                    crate::types::TaskType::Epic | crate::types::TaskType::Gate
                )
            {
                return Err(McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(crate::gates::tag("G-14", format!(
                        "Supervisors cannot start non-epic tasks. To delegate work:\n\n\
                        1. Assign to existing worker:\n\
                           {tool_prefix}task action=update id=<task_id> assignee=<worker_name>\n\
                           {tool_prefix}coordination action=message target=<worker_name> summary=\"task assigned\" message=\"Task <task_id> assigned\"\n\n\
                        2. Or spawn a new worker:\n\
                           {tool_prefix}factory action=spawn_workers count=1 task_id=<task_id>\n\n\
                        Supervisors coordinate and review; workers execute tasks.",
                        tool_prefix = crate::tools::core::guidance::caller_prefix()
                    ))),
                    data: None,
                });
            }
        }

        // cas-5f28: a task pulled from the cloud already in progress under an
        // assignee who is not an agent here is being worked on another
        // machine. Say who, before this start takes it over.
        let elsewhere_note = match task.assignee.as_deref() {
            Some(assignee) if task.status == TaskStatus::InProgress => {
                let local = agent_store.list(None).map(|agents| {
                    agents.iter().any(|agent| cas_types::task_assignee_matches(Some(assignee), &agent.id, &agent.name))
                });
                if matches!(local, Ok(false)) {
                    format!(
                        "\n\n⚠️  IN PROGRESS ON ANOTHER MACHINE — {} is in progress for {assignee}, who is not an agent on this host. If they are still working it, you are duplicating their work: ask them first ({}coordination action=message target={assignee} summary=\"{}\" message=\"Are you still on {}?\").",
                        req.id,
                        crate::tools::core::guidance::caller_prefix(),
                        req.id,
                        req.id,
                    )
                } else {
                    String::new()
                }
            }
            _ => String::new(),
        };

        // cas-156b (GH #135): a task with no work target used to be leased with
        // no nativity check at all, so replicated foreign rows were claimed,
        // worked and closed from the wrong repository. Gather the four local
        // signals and warn (never block) when none of them anchors this task
        // here. Evaluated before the assignee defaults to the starting agent
        // further down — otherwise `start` would manufacture its own anchor and
        // the check could never fire. Every lookup is best-effort: a failed read
        // must not turn an advisory check into a failed start, and each
        // "unknown" resolves toward silence, preserving the fail-silent contract.
        let unanchored_warning = {
            let evidence = super::repo_context::TaskAnchorEvidence {
                has_work_target: task.deliverables.work_target.is_some(),
                dependency_edge_count: task_store
                    .get_dependencies(&req.id)
                    .map(|deps| deps.len())
                    .unwrap_or(usize::MAX),
                assignee_is_local_agent: match task.assignee.as_deref() {
                    // `None` status filter on purpose: a registered agent that
                    // is idle or stopped is still local provenance.
                    Some(assignee) => agent_store
                        .list(None)
                        .map(|agents| {
                            agents.iter().any(|agent| {
                                cas_types::task_assignee_matches(Some(assignee), &agent.id, &agent.name)
                            })
                        })
                        // An unreadable agent registry must not manufacture a
                        // warning about an assignee we simply could not check.
                        .unwrap_or(true),
                    None => false,
                },
                cloud_sync_configured:
                    crate::cloud::CloudConfig::load_from_cas_dir_inheriting_user_credentials(
                        &self.cas_root,
                    )
                    .map(|config| config.is_logged_in())
                    .unwrap_or(false),
            };
            if super::repo_context::task_has_no_local_anchor(&evidence) {
                Some(super::repo_context::unanchored_task_start_warning(
                    &req.id,
                    &self.cas_root,
                    crate::cloud::resolve_canonical_id(&self.cas_root).as_deref(),
                ))
            } else {
                None
            }
        };

        let config = self.load_config();
        let lease_duration = (config.lease().default_duration_mins as i64) * 60;

        // cas-5f28: a task leased here may be leased in another database of
        // this repository (another machine or clone). Mirror the lease as a
        // Cassy Cloud claim first, so a peer's live claim refuses this start
        // before anything changes. Not logged in, or no repository id: no
        // peers to see, nothing said.
        let peer_claims = crate::cloud::peer_claims::PeerClaims::for_project(&self.cas_root);
        let agent_name = agent_store
            .get(&agent_id)
            .map(|agent| agent.name)
            .unwrap_or_else(|_| agent_id.clone());
        // cas-0078: every cloud round trip below runs off the async runtime,
        // all of them within one bounded budget.
        let peer_budget = crate::cloud::peer_claims::PeerBudget::default();
        let peer_claims = peer_claims.map(|claims| claims.with_budget(peer_budget));
        let local_agents = std::sync::Arc::new(crate::cloud::peer_claims::local_agent_ids(
            agent_store.as_ref(),
        ));
        let cloud_duration = lease_duration.clamp(1, 3600) as u32;
        let mut peer_notes = elsewhere_note;
        let source_admission = self.task_source_admission_for(&task, None).await?;
        peer_notes.push_str(&source_admission.notice);
        peer_notes.push_str(&split_note);
        let mut cloud_claimed = false;
        let mut peer_claim_fence = None;
        let mut claim_snapshot = None;
        // cas-0078: another agent of this database holds the cloud claim. It
        // moves here only if this start wins the local lease below.
        let mut cloud_local_holder: Option<String> = None;
        let task_claim_kind = if task.task_type == crate::types::TaskType::Epic {
            crate::cloud::peer_claims::ClaimKind::Epic
        } else {
            crate::cloud::peer_claims::ClaimKind::Task
        };
        if let Some(claims) = peer_claims.as_ref() {
            use crate::cloud::peer_claims::{Acquire, ClaimKind};
            let kind = task_claim_kind;
            let (answer, fence, snapshot) = {
                let (claims, id, agent, name, local) = (
                    claims.clone(),
                    req.id.clone(),
                    agent_id.clone(),
                    agent_name.clone(),
                    std::sync::Arc::clone(&local_agents),
                );
                let cas_root = self.cas_root.clone();
                peer_budget
                    .run(move || {
                        claims.acquire_for_local_lease(&cas_root, &id, kind, &agent, &name, cloud_duration, &|holder| {
                            local.contains(holder)
                        })
                    })
                    .await
                    .unwrap_or_else(|reason| (Acquire::Unavailable(reason), None, None))
            };
            peer_claim_fence = fence;
            claim_snapshot = snapshot;
            match answer {
                Acquire::Claimed => cloud_claimed = true,
                Acquire::LocalHolder(holder) => cloud_local_holder = Some(holder),
                // Peers share epics; the overlap is worth knowing, not a block.
                Acquire::PeerHolds(hold) if kind == ClaimKind::Epic => {
                    peer_notes.push_str(&shared_epic_note(&req.id, &hold));
                }
                // The consumed supervisor decision also authorizes proceeding
                // past this split peer's claim; leave their Cloud lease intact.
                Acquire::PeerHolds(_) if !split_note.is_empty() => {}
                // gate[G-15 start]: Held by a peer (Cloud claim)
                Acquire::PeerHolds(hold) if !req.force.unwrap_or(false) => {
                    return Err(Self::error(
                        ErrorCode::INVALID_PARAMS,
                        crate::gates::tag("G-15", peer_claim_refusal(&req.id, &hold)),
                    ));
                }
                Acquire::PeerHolds(hold) => {
                    peer_notes = crate::gates::override_tag("G-15", peer_notes);
                    peer_notes.push_str(&format!(
                        "\n\n⚠️  PEER CLAIM OVERRIDE — {} holds the claim on {} until {}; started anyway (force=true). Tell your supervisor to coordinate the handoff: {}coordination action=message target=supervisor summary=\"took over {}\" message=\"...\"",
                        hold.describe(),
                        req.id,
                        hold.until(),
                        crate::tools::core::guidance::caller_prefix(),
                        req.id,
                    ));
                }
                Acquire::StalePeer(hold) => {
                    peer_notes.push_str(&format!(
                        "\n\n⚠️  STALE PEER CLAIM — {}'s claim on {} {}; Cloud recovery was not confirmed. Started here on the local lease.",
                        hold.describe(),
                        req.id,
                        hold.stale_reason(chrono::Utc::now()),
                    ));
                }
                Acquire::Unavailable(reason) => {
                    peer_notes.push_str(&format!(
                        "\n\n⚠️  PEERS NOT CHECKED — Cassy Cloud is unreachable ({}), so claims on {} from other machines could not be checked. Started on the local lease only.",
                        crate::tools::truncate_str(&reason, 200),
                        req.id,
                    ));
                }
            }
        }

        let local_claim =
            agent_store.try_claim(&req.id, &agent_id, lease_duration, Some("Task started"));
        let won = match &local_claim {
            Ok(ClaimResult::Success(_)) => true,
            Ok(ClaimResult::AlreadyClaimed { held_by, .. }) => held_by == &agent_id,
            _ => false,
        };
        if !won && cloud_claimed && let Some(claims) = peer_claims.clone() {
            // A refusal or failed local write leaves no newly acquired claim
            // behind. Never release a claim retained by another local agent.
            // cas-da31: the release holds the claim fence until it really
            // ends, even past this call's budget, so a same-agent restart
            // cannot claim first and then lose that claim to this release.
            // cas-da31: release only the lock this start claimed, so a late
            // copy of this release cannot drop a restart's newer claim.
            let (id, agent, fence) = (req.id.clone(), agent_id.clone(), peer_claim_fence.take());
            let _ = peer_budget
                .run(move || {
                    let _fence = fence;
                    claims.release_own_at(&id, &agent, claim_snapshot)
                })
                .await;
        }

        let mut start_lease_epoch = None;
        let claim_info = match local_claim {
            Ok(ClaimResult::Success(lease)) => {
                start_lease_epoch = Some(lease.epoch);
                Some(format!(" (claimed until {})", lease.expires_at.format("%H:%M")))
            }
            Ok(ClaimResult::AlreadyClaimed {
                held_by,
                expires_at,
                ..
            }) => {
                if held_by == agent_id {
                    Some(format!(
                        " (already claimed by you until {})",
                        expires_at.format("%H:%M")
                    ))
                } else {
                    // Resolve UUID → friendly name so the supervisor can
                    // identify the worker without cross-referencing worker_status.
                    let holder_display = agent_store
                        .get(&held_by)
                        .map(|a| format!("{} ({})", a.name, held_by))
                        .unwrap_or_else(|_| held_by.clone());
                    // gate[G-16 start]: Local task lease lock / lease refused
                    return Err(Self::error(
                        ErrorCode::INVALID_PARAMS,
                        crate::gates::tag("G-16", format!(
                            "Task is locked by {} until {}. A registered live supervisor can release it: {tool_prefix}task action=release id={}",
                            holder_display,
                            expires_at.format("%H:%M"),
                            task.id,
                            tool_prefix = self.supervisor_guidance_prefix().unwrap_or_else(
                                crate::tools::core::guidance::caller_prefix,
                            ),
                        )),
                    ));
                }
            }
            Ok(refused) => return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                crate::gates::tag("G-16", format!("Cannot start task: local lease refused: {refused:?}")),
            )),
            Err(error) => return Err(claim_error(error)),
        };
        // A delayed synchronous release now sees this lease under the same
        // fence. Never expose the Cloud-first/local-later publication gap.
        drop(peer_claim_fence);
        // Record working epic if this task belongs to one
        // This is used by the exit blocker to ensure all epic subtasks are completed
        // Also look up the parent epic's worktree and sibling notes
        let brief = req.brief.unwrap_or(true);
        let mut parent_worktree_info: Option<String> = None;
        let mut epic_ownership_info: Option<String> = None;
        let mut sibling_notes_info: Option<String> = None;
        if let Ok(deps) = task_store.get_dependencies(&req.id) {
            for dep in deps {
                if dep.dep_type == crate::types::DependencyType::ParentChild {
                    // This task is a subtask - dep.to_id is the parent epic
                    if let Ok(parent) = task_store.get(&dep.to_id) {
                        if parent.task_type == crate::types::TaskType::Epic {
                            let _ = agent_store.add_working_epic(&agent_id, &parent.id);

                            // Brief start is deliberately own-task-only. It
                            // still records the working epic, but avoids even
                            // fetching sibling notes so large sibling payloads
                            // cannot consume worker context (cas-0447).
                            if !brief {
                                if let Ok(sibling_notes) =
                                    task_store.get_sibling_notes(&parent.id, &req.id)
                                {
                                    if !sibling_notes.is_empty() {
                                        let mut notes_output = String::from(
                                            "\n\n📋 SIBLING TASK NOTES (from other workers on this epic):",
                                        );
                                        for (task_id, title, notes) in sibling_notes {
                                            notes_output.push_str(&format!(
                                                "\n\n**[{task_id}] {title}**\n{notes}"
                                            ));
                                        }
                                        sibling_notes_info = Some(notes_output);
                                    }
                                }
                            }

                            // Epic ownership logic - only for supervisors, not workers
                            // Workers just execute their assigned tasks; supervisors own the epic
                            if !is_worker {
                                // Auto-start epic if not already in progress
                                let epic_was_started = if parent.status != TaskStatus::InProgress {
                                    let mut parent_mut = parent.clone();
                                    parent_mut.status = TaskStatus::InProgress;
                                    parent_mut.updated_at = chrono::Utc::now();
                                    task_store.update(&parent_mut).is_ok()
                                } else {
                                    false
                                };

                                // Claim epic for this agent (they now own the entire epic)
                                let epic_claim_status = match agent_store.try_claim(
                                    &parent.id,
                                    &agent_id,
                                    lease_duration,
                                    Some("Epic auto-claimed from subtask start"),
                                ) {
                                    Ok(ClaimResult::Success(lease)) => {
                                        format!(
                                            "claimed until {}",
                                            lease.expires_at.format("%H:%M")
                                        )
                                    }
                                    Ok(ClaimResult::AlreadyClaimed {
                                        held_by,
                                        expires_at,
                                        ..
                                    }) => {
                                        if held_by == agent_id {
                                            format!(
                                                "already yours until {}",
                                                expires_at.format("%H:%M")
                                            )
                                        } else {
                                            format!("held by {held_by}")
                                        }
                                    }
                                    _ => "unclaimed".to_string(),
                                };

                                // Get subtask count
                                let subtask_count = task_store
                                    .get_subtasks(&parent.id)
                                    .map(|s| s.len())
                                    .unwrap_or(0);

                                // Build epic ownership message
                                let started_note = if epic_was_started {
                                    " (auto-started)"
                                } else {
                                    ""
                                };
                                if !brief {
                                    epic_ownership_info = Some(format!(
                                        "\n\n📋 EPIC OWNERSHIP: You are now responsible for epic [{}] {}{}\n   Subtasks: {} total | Status: {}",
                                        parent.id,
                                        parent.title,
                                        started_note,
                                        subtask_count,
                                        epic_claim_status
                                    ));
                                }
                            }

                            // Look up the parent epic's worktree
                            if let Some(ref worktree_id) = parent.worktree_id {
                                if let Ok(wt_store) = self.open_worktree_store() {
                                    if let Ok(worktree) = wt_store.get(worktree_id) {
                                        if worktree.path.exists() {
                                            parent_worktree_info = Some(format!(
                                                "\n\n🌳 This task belongs to epic [{}] {}\n   Work in directory: {}\n   Branch: {}",
                                                parent.id,
                                                parent.title,
                                                worktree.path.display(),
                                                worktree.branch
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // Try to create worktree if enabled AND task is an epic
        // Worktrees are scoped to epics, not individual tasks
        let worktree_info = if task.task_type == crate::types::TaskType::Epic {
            // Track this epic in working_epics for exit blocker
            // This ensures we can't stop while epic subtasks remain incomplete
            let _ = agent_store.add_working_epic(&agent_id, &req.id);

            if !task.is_tracking_only_epic()
                && let Some(manager) = self.worktree_manager()
            {
                match manager.create_for_epic(&req.id, Some(&agent_id)) {
                    Ok(worktree) => {
                        // Store the worktree record
                        if let Ok(wt_store) = self.open_worktree_store() {
                            let _ = wt_store.add(&worktree);
                        }

                        // Update epic with worktree info
                        task.branch = Some(worktree.branch.clone());
                        task.worktree_id = Some(worktree.id.clone());

                        Some(format!(
                            "\n\n🌳 Worktree created for isolated development:\n   Branch: {}\n   Path: {}\n\n⚠️  Work in this directory for all changes.",
                            worktree.branch,
                            worktree.path.display()
                        ))
                    }
                    Err(e) => {
                        // Log but continue - worktree is optional enhancement
                        serve_stderr!("Warning: Failed to create worktree: {e}");
                        None
                    }
                }
            } else {
                None
            }
        } else {
            None
        };

        // cas-6945: `start` previously left `task.assignee` untouched, so the TUI's
        // epic-focus inference gate (task_assigned_to_session_agent, tasks.rs) could
        // never pass without the supervisor manually running
        // `task action=update assignee=<worker>`. Default the assignee to the
        // starting agent's display name — lifecycle ownership accepts either
        // the display name or registered agent id through the shared resolver
        // (cas-dbbb, see task/update.rs) — whenever it's unset.
        // Never clobber an existing assignee (e.g. the supervisor already assigned
        // it to someone else, or this is a resume after reassignment).
        if task.assignee.is_none() {
            if let Ok(agent) = agent_store.get(&agent_id) {
                task.assignee = Some(agent.name.clone());
            }
        }

        if let Some(reset_note) = reused_factory_branch_reset.as_deref() {
            task.notes = if task.notes.is_empty() {
                reset_note.trim().to_string()
            } else {
                format!("{}\n\n{}", task.notes, reset_note.trim())
            };
        }

        // A worker has acted on the supervisor's recovery choice; remove the
        // structured rejection-reopen marker so a later unrelated Open state
        // cannot be rendered as waiting on the supervisor.
        task.labels
            .retain(|label| label != VERIFICATION_REJECTED_REOPEN_LABEL);
        task.status = TaskStatus::InProgress;
        if !split_note.is_empty() {
            task.notes.push_str(&split_note);
        }
        task.deliverables.split_takeover = None;
        if let Some(start) = factory_branch_start {
            let actor = task.assignee.clone().unwrap_or_default();
            super::rebind::rebind_start(
                &mut task, start, &actor, "task start", super::rebind::StartAudit::Note,
            );
        }
        let automatic_rebind = reassigned_branch.and_then(|(checkout, worker, branch)| {
            super::rebind::reassigned_branch_start(
                &self.cas_root, &checkout, &task, &worker, &branch, queued_start,
            )
        });
        if let Some((start, _)) = automatic_rebind.as_ref() {
            let actor = task.assignee.clone().unwrap_or_default();
            super::rebind::rebind_start(
                &mut task, start.clone(), &actor, "reassigned start",
                super::rebind::StartAudit::Recorded,
            );
        }
        task.updated_at = chrono::Utc::now();

        // cas-ec74: `updated_at` is store-owned. Adopt the stamp the store
        // actually persisted so the lifecycle occurrence below is derived from
        // the same clock read as the stored row, not from a second one.
        // cas-d5f4: there is no await between acquiring the local lease and
        // persisting InProgress. A response deadline can cancel before this
        // local transition or after it, never between its two writes.
        let start_update = if let Some((_, audit)) = automatic_rebind.as_ref() {
            audit.persist(
                &self.cas_root,
                task_store.as_ref(),
                queued_start_snapshot.as_ref().or(split_start_snapshot.as_ref())
                    .unwrap_or(&branch_start_snapshot),
                &mut task,
            )
        } else {
            match queued_start_snapshot.as_ref().or(split_start_snapshot.as_ref()) {
                Some(expected) => task_store.update_if_current(&task, expected),
                None => task_store.update(&task),
            }
        };
        task.updated_at = match start_update {
            Ok(updated_at) => updated_at,
            Err(error) => {
                if matches!(error, crate::store::StoreError::SyncDegradedAfterCommit { .. }) {
                    // The local status committed, but publishing its sync intent
                    // failed. Keep the matching lease and report the commit.
                    crate::tools::service::mutation_receipt::task_terminal_committed(&req.id);
                } else if let Some(epoch) = start_lease_epoch {
                    agent_store.release_lease_if_owner_epoch(
                        &req.id, &agent_id, epoch, "Task start status write failed",
                    ).map_err(|rollback| Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        format!("Failed to start: {error}; lease rollback failed: {rollback}; re-query before retrying"),
                    ))?;
                }
                return Err(Self::error(ErrorCode::INTERNAL_ERROR, format!("Failed to update: {error}")));
            }
        };
        if is_worker {
            crate::worker_lifecycle::bind_task(&self.cas_root, &agent_id, &req.id)
                .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
            blocker_warning.push_str(&epic_lane::assignment_branch_note(&self.cas_root, task_store.as_ref(), &task));
        }
        // cas-2e1b: lane CI binds its impact selection to this newly recorded
        // start base. A repeated start without a new record leaves the ref.
        if let (Some(repo), Some(start)) = (
            delivery_base_repo.as_deref(),
            task.deliverables.factory_branch_start.as_ref(),
        ) {
            publish_delivery_base(repo, &start.branch, &start.base_sha);
        }
        // cas-b269 review 2: clear urgent-stop halt ONLY after start fully
        // succeeds, and only if halt gen is not newer than this start's
        // ceiling (concurrent urgent stop must win).
        if let Ok(agent_store) = self.open_agent_store() {
            if let Ok(mut agent) = agent_store.get(&agent_id) {
                if stale_close_guard::agent_task_work_halted(&agent.metadata) {
                    let clear_ceiling = chrono::Utc::now().timestamp_millis().max(0) as u64;
                    let stored_gen = stale_close_guard::halt_generation(&agent.metadata);
                    if stale_close_guard::should_clear_halt_at_generation(stored_gen, clear_ceiling)
                    {
                        let read = agent.clone();
                        stale_close_guard::clear_halt_metadata(&mut agent.metadata);
                        let _ = agent_store.update_if_current(&read, &agent);
                    }
                }
            }
        }

        // Explicit even when notifications and Cloud syncing are disabled:
        // the receipt belongs to this start's completed local transition.
        crate::tools::service::mutation_receipt::task_terminal_committed(&req.id);

        // cas-0078: this start won the local lease, so a cloud claim another
        // agent of this database holds now moves here.
        if claim_info.is_some()
            && let (Some(claims), Some(holder)) = (peer_claims.clone(), cloud_local_holder.take())
        {
            let (id, agent, name) = (req.id.clone(), agent_id.clone(), agent_name.clone());
            let kind = task_claim_kind;
            let _ = peer_budget
                .run(move || claims.take_from_local(&id, kind, &holder, &agent, &name, cloud_duration))
                .await;
        }
        // cas-5f28: a standard agent's start also focuses the parent epic
        // (claimed locally above). Mirror that focus, and say when a peer on
        // another machine already works the same epic. A claim another agent
        // of this database holds stays with it; renewal moves it to whoever
        // holds the epic's local lease (cas-0078).
        if !is_worker && let Some(claims) = peer_claims.as_ref() {
            let parents: Vec<String> = task_store
                .get_dependencies(&req.id)
                .unwrap_or_default()
                .into_iter()
                .filter(|dep| dep.dep_type == crate::types::DependencyType::ParentChild)
                .filter_map(|dep| task_store.get(&dep.to_id).ok())
                .filter(|parent| parent.task_type == crate::types::TaskType::Epic)
                .map(|parent| parent.id)
                .collect();
            if !parents.is_empty() {
                use crate::cloud::peer_claims::{Acquire, ClaimKind};
                let (claims, agent, name, local) = (
                    claims.clone(),
                    agent_id.clone(),
                    agent_name.clone(),
                    std::sync::Arc::clone(&local_agents),
                );
                let answers = peer_budget
                    .run(move || {
                        parents
                            .into_iter()
                            .map(|parent| {
                                let answer = claims.acquire(
                                    &parent,
                                    ClaimKind::Epic,
                                    &agent,
                                    &name,
                                    cloud_duration,
                                    &|holder| local.contains(holder),
                                );
                                (parent, answer)
                            })
                            .collect::<Vec<_>>()
                    })
                    .await
                    .unwrap_or_default();
                for (parent, answer) in answers {
                    if let Acquire::PeerHolds(hold) = answer {
                        peer_notes.push_str(&shared_epic_note(&parent, &hold));
                    }
                }
            }
        }
        let actor = agent_store
            .get(&agent_id)
            .map(|a| a.name)
            .unwrap_or_else(|_| agent_id.clone());

        // For subtasks, show parent epic's worktree; for epics, show newly created worktree
        let wt_info = parent_worktree_info.or(worktree_info).unwrap_or_default();

        let _ = crate::config::operator_policy::append_factory_session_event(
            &self.cas_root,
            "task_started",
            &[
                ("task_id", &req.id),
                ("title", &task.title),
                ("actor", &actor),
                ("assignee", task.assignee.as_deref().unwrap_or("")),
            ],
        );

        // cas-ea9c (GH #1005): the issues this task cites, read from disk
        // where the assigning supervisor or daemon attached them.
        let cited_issues = crate::github_issue_attach::cited_issue_section(&self.cas_root, &task)
            .map(|section| format!("\n\n📎 {section}"))
            .unwrap_or_default();
        // cas-3e41 (GH #993): the worker's first context for this task carries
        // the domain-matched rules and memories, bounded like the create and
        // spawn receipts. Empty when nothing matches.
        // cas-f205: a worker in a project with a production Neon branch is
        // told, in its first context, how to read production read-only.
        let readonly_line = if is_worker
            && let Some(project_root) = self.cas_root.parent()
            && let Ok(worktree) = std::env::var("CAS_CLONE_PATH")
            && std::path::Path::new(&worktree).is_dir()
        {
            // cas-1163: and, where the project has a dev or staging branch, how
            // the task's own database branch reaches it.
            [
                crate::db_branch::readonly_start_line(project_root, &self.cas_root, std::path::Path::new(&worktree), &task.id),
                crate::db_branch::auto_start_line(project_root, &self.cas_root, &task.id),
            ]
            .into_iter()
            .flatten()
            .map(|line| format!("\n\n{line}"))
            .collect::<String>()
        } else {
            String::new()
        };
        let start_guidance = format!("{}{}{readonly_line}", self.close_requirements(&task), start_guidance(&task));
        // cas-96a7: the predicted QA impact is reference context, not a
        // start-only instruction (bisected: brief starts overflowed from train
        // merge 818665b8ec, which added it here; 9abfce90a2 was green). It is saved and shown, but in a brief start
        // it is clipped with the other context instead of pushing the close
        // checks past the response budget.
        let prediction = qa_impact::predicted(self, &task);
        task_store.append_trusted_note(&task.id, &qa_impact::prediction_note(&prediction))
            .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR,
                format!("Task {} started, but saving its current QA impact failed: {error}", task.id)))?;
        let predicted_impact = format!("\n\n{prediction}");
        let related_context = self
            .related_recall_excluding(
                &task_recall_query(&task.title, &task.labels, &task.description),
                Some(&task.id),
            )
            .unwrap_or_default();

        // Diagnostics only: report the persisted boundary after a successful
        // start, including when an idempotent start observed another branch.
        let source_readback = super::query::recorded_source_readback(&task);
        let mut source_readback = if source_readback.is_empty() {
            source_readback
        } else {
            format!("\n{source_readback}")
        };
        if let (Some(start), Some(current)) = (
            task.deliverables.factory_branch_start.as_ref(),
            current_checkout_branch.as_deref(),
        ) && current != start.branch {
            source_readback.push_str(&format!(
                "WARNING: checkout branch {current} differs from recorded source branch {}.\n\
                 Keep working on {current}: commit and push your delivery, then ask the supervisor to use {prefix}task action=rebind_branch id={} (a rebind needs that pushed task commit); repeated start does not rebind.\n",
                start.branch, task.id,
                prefix = crate::tools::core::guidance::supervisor_prefix(),
            ));
        }
        if let Some(warning) = declared_repo_context.as_ref()
            .and_then(|context| super::repo_context::landed_task_warning(context, &task.id))
        {
            source_readback.push_str(&format!("\n{warning}\n"));
        }

        let repair_brief = repair_review.as_deref().map(super::repeat_review::mismatch_brief).unwrap_or_default();
        let acceptance_proof_warning = crate::task_assignment::acceptance_proof_warning(&task.acceptance_criteria);
        if brief {
            use super::query::{
                ReadClipping, TASK_PAGE_LIMIT, task_execution_state, task_read_target, task_scope,
                task_show_notes,
            };
            let mut clipping = ReadClipping::default();
            // Save start-only instructions before budgeting; full show cannot
            // otherwise recover warnings computed only during this start.
            let advisory = format!(
                "{source_readback}{peer_notes}{repair_brief}{acceptance_proof_warning}{}{}{}{}{}",
                blocker_warning,
                reused_factory_branch_reset.as_deref().unwrap_or_default(),
                unanchored_warning.unwrap_or_default(),
                wt_info,
                start_guidance,
            );
            let durable_recall = self
                .related_recall_context(
                    &task_recall_query(&task.title, &task.labels, &task.description),
                    Some(&task.id),
                    false,
                )
                .unwrap_or_default();
            let context = format!("{advisory}{durable_recall}{cited_issues}");
            let context = cas_store::task_note_markers::neutralize_new_markers(&context, None);
            let read_saved = || {
                task_store.get(&task.id).map_err(|error| {
                    Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        format!(
                            "Task {} started, but reading saved start instructions failed: {error}",
                            task.id
                        ),
                    )
                })
            };
            let mut saved = read_saved()?;
            // Only compare the most recent context, ignoring its timestamp and
            // any later progress notes. Lease display is intentionally transient.
            let previous = std::iter::once(0)
                .chain(saved.notes.match_indices("\n\n[").map(|(i, _)| i + 2))
                .filter_map(|offset| {
                    let entry = &saved.notes[offset..];
                    chrono::NaiveDateTime::parse_from_str(entry.get(..18)?, "[%Y-%m-%d %H:%M]")
                        .ok()?;
                    Some((offset, entry.get(18..)?.strip_prefix(" START CONTEXT")?))
                })
                .last();
            let existing = previous
                .filter(|(_, body)| {
                    body.strip_prefix(context.as_ref())
                        .is_some_and(|rest| rest.is_empty() || rest.starts_with("\n\n["))
                })
                .map(|(offset, _)| offset);
            if existing.is_none() {
                let note = format!(
                    "[{}] START CONTEXT{context}",
                    chrono::Utc::now().format("%Y-%m-%d %H:%M"),
                );
                task_store.append_note(&task.id, &note).map_err(|error| Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    format!("Task {} started, but saving complete start instructions failed: {error}. Complete unsaved start advisories (read before acting):{advisory}", task.id),
                ))?;
                saved = read_saved()?;
                saved.notes.find(&note).ok_or_else(|| Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    "Task started, but its saved start instructions are unavailable; read task notes full=true before acting",
                ))?;
            }
            // Cloud reconciliation can reorder timestamped notes ahead of
            // undated history between start and notes. A tail offset from this
            // snapshot may then split UTF-8 or skip the instructions entirely.
            // Begin recovery at the stable document boundary instead.
            let navigation = format!(
                "\nStart advisories: task notes id={} offset=0 limit={TASK_PAGE_LIMIT} (follow next= to end and read the latest START CONTEXT before acting)\nAll start advisories: task notes id={} full=true",
                task.id, task.id
            );
            let state = task_execution_state(task_store.as_ref(), &task.id)?;
            let target = task_read_target(task_store.as_ref(), &saved)?;
            let details = self.task_read_details(&saved, target, state.as_ref(), true)?;
            let execution_state = state.map(|state| format!("Structured execution state: {state}"));
            let cited_pointer =
                crate::github_issue_attach::cited_issue_lines(&self.cas_root, &task)
                    .into_iter()
                    .next()
                    .map(|line| format!("Cited issue: {line}"))
                    .unwrap_or_default();
            let optional = format!(
                "\n{}\nNotes:\n{}\n{}\n{}\n{}\n{}",
                clipping.excerpt(&execution_state.unwrap_or_default(), 120),
                task_show_notes(&task.notes, &task.id, &mut clipping),
                task_scope(&task, &mut clipping),
                clipping.excerpt(&cited_pointer, 220),
                clipping.excerpt(predicted_impact.trim_start(), 600),
                clipping.excerpt(&related_context, 120),
            );
            let prefix = format!(
                "Started task: {} - {}\nDelivery mode: {}{}\n",
                task.id,
                clipping.excerpt(&task.title, 60),
                task.delivery_mode,
                claim_info.unwrap_or_default(),
            );
            return Ok(Self::success(details.render(
                &task.id, "show", &prefix, &navigation, clipping.clipped, |available| {
                    if let Some(fit) = close_ops::gate_preflight::cut_to_fit(&advisory, available) {
                        format!("{fit}{optional}")
                    } else {
                        let overflow = "\nStart advisories exceed the response budget. Read the saved start advisories below BEFORE acting.";
                        if overflow.len() + readonly_line.len() <= available {
                            format!("{overflow}{readonly_line}{optional}")
                        } else {
                            format!("{overflow}{optional}")
                        }
                    }
                },
            )));
        }

        let claim_info = if peer_notes.is_empty() {
            claim_info
        } else {
            Some(format!("{}{peer_notes}", claim_info.unwrap_or_default()))
        };

        Ok(Self::success(format!(
            "Started task: {} - {}\nDelivery mode: {}{}{}{repair_brief}{acceptance_proof_warning}{}{}{}{}{}{}{}{}{}{}{}",
            req.id,
            task.title,
            task.delivery_mode,
            claim_info.unwrap_or_default(),
            source_readback,
            reused_factory_branch_reset.as_deref().unwrap_or_default(),
            blocker_warning,
            // cas-156b: placed directly after the claim line so the nativity
            // warning cannot be pushed out of view by long sibling-note or
            // worktree blocks.
            unanchored_warning.unwrap_or_default(),
            cited_issues,
            related_context,
            epic_ownership_info.unwrap_or_default(),
            wt_info,
            sibling_notes_info.unwrap_or_default(),
            self.workflow_guidance(),
            start_guidance,
            predicted_impact,
        )))
    }
}
