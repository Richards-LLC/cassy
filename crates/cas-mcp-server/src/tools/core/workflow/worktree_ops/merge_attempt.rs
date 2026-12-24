//! One admitted `worktree_merge` attempt: gates, merge, publication and cleanup.

use super::*;

/// cas-e4d3: an approval checked before this merge waited for the target lock
/// failed its re-check under the lock: typically another merge moved the
/// target meanwhile. The caller retries the attempt once, so its conflict
/// preflight and pre-merge gate decide afresh (retire the review and request a
/// new one, or return a conflicting delivery) instead of the refusal reading
/// as an approval that still stands.
pub(super) const APPROVAL_CHANGED_UNDER_LOCK: &str = "approval_changed_under_lock";

// gate-audit[publish_before_ref]: selector Only remote publication can require GitHub auto-merge.
// gate-audit[default_target]: selector The protected PR route applies to the default branch.
// gate-audit[receipt_owed]: selector A required receipt blocks the PR route even without a candidate.
pub(super) fn protected_pr_route<T>(
    publish_before_ref: bool,
    default_target: bool,
    landing: Option<&landing_candidate::Landing>,
    receipt_owed: bool,
    probe: impl FnOnce() -> Result<Option<T>, McpError>,
) -> Result<Option<T>, McpError> {
    if !publish_before_ref || !default_target {
        return Ok(None);
    }
    let route = probe()?;
    if route.is_some() && (landing.is_some() || receipt_owed) {
        return Err(McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(crate::gates::tag("G-108",
                "LANDING RECEIPT REQUIRED: GitHub auto-merge pins only the source commit. It cannot enforce the proven base and tree or rebuild the candidate when the target moves. No pull request was queued. Local target and source retained.")),
            data: Some(serde_json::json!({"reason": "landing_receipt_pr_unsupported"})),
        });
    }
    Ok(route)
}

/// Save a pending-CI merge retry. Returns its notice and, once armed, the
/// reason the refusal carries.
fn arm_pending_ci_retry(root: &Path, request: &crate::factory_ci_retry::Retry) -> (String, Option<serde_json::Value>) {
    match crate::factory_ci_retry::arm(root, request) {
        Ok(()) => (
            format!("\nAutomatic retry armed for {}; green CI retries this merge, red CI or a moved lane sends one notice.", request.sha),
            Some(serde_json::json!({"reason": crate::factory_ci_retry::CI_PENDING_RETRY_ARMED})),
        ),
        Err(error) => (format!("\nAutomatic retry could not be saved: {error}. Retry this merge manually."), None),
    }
}

impl CasCore {
    /// The pending-CI retry of a parked delivery whose merge a live
    /// supervisor with a factory session requested; `None` for any other merge.
    #[allow(clippy::too_many_arguments)]
    fn pending_ci_retry(
        &self,
        task: Option<&cas_types::Task>,
        worktree: &str,
        branch: &str,
        target: &str,
        repo: &Path,
        source_sha: Option<&str>,
        ci_sha: &str,
        force: bool,
        allow_trunk: bool,
        cleanup: Option<bool>,
        fast_lane: bool,
    ) -> Option<crate::factory_ci_retry::Retry> {
        let task = task.filter(|task| task.status == cas_types::TaskStatus::AwaitingMerge)?;
        let source_sha = source_sha?;
        let supervisor = self.resolve_live_supervisor_authority().ok()
            .filter(|supervisor| self.has_server_internal_identity(&supervisor.id))?;
        Some(crate::factory_ci_retry::Retry {
            task: task.id.clone(), worktree: worktree.to_string(),
            branch: branch.to_string(), sha: source_sha.to_string(),
            ci_sha: ci_sha.to_string(),
            target: target.to_string(), repo: repo.to_path_buf(),
            session: supervisor.factory_session.clone()?, supervisor: supervisor.id.clone(),
            force, allow_trunk, cleanup,
            armed_at: Some(chrono::Utc::now()),
            delivery: branch_ci::bind_delivery(repo, branch, ci_sha),
            ci_rerun: Vec::new(),
            fast_lane,
            gate_hold: None,
            unparked: None,
        })
    }

    // gate-audit[force]: bypass G-138 Accepts dirty source handling while preserving shared-target safety.
    // gate-audit[dirty_override]: selector Derived accepted dirty handling; external force owns G-138.
    // gate-audit[allow_trunk]: input Passed to the G-140 resolver, which owns the bypass; read here only to name the trunk notice's authorization (cas-7305).
    // gate-audit[override_reason]: bypass G-178 A supervisor override with a non-empty reason merges now instead of queueing behind the in-flight gate run.
    // gate-audit[gate_released]: selector The daemon drains a queued batch only after the run that held it finished; no override is granted.
    pub(super) async fn worktree_merge_attempt(
        &self,
        id: &str,
        force: bool,
        task_id: Option<&str>,
        allow_trunk: bool,
        cleanup: Option<bool>,
        expected_delivery: Option<&crate::factory_ci_retry::Retry>,
        override_reason: Option<&str>,
        gate_released: bool,
        accepted_override_codes: &mut Vec<&'static str>,
        refresh_task: &mut Option<String>,
    ) -> Result<CallToolResult, McpError> {
        use crate::config::Config;
        use crate::store::open_worktree_store;
        use crate::worktree::{WorktreeConfig, WorktreeManager};

        // gate[G-92 merge-admission integrity]: Project hold
        if let Some(hold) = cas_store::project_hold::notice(&self.cas_root) {
            return Err(Self::error(
                ErrorCode::INVALID_REQUEST,
                crate::gates::tag("G-92", hold),
            ));
        }
        let cas_root = self.cas_root.clone();
        let inferred_task_id = if task_id.is_none() {
            self.open_task_store().ok().and_then(|tasks| {
                per_task_merge_identities(id).find_map(|(worker, task_ref)| {
                    tasks
                        .get(task_ref)
                        .ok()
                        .filter(|task| {
                            let assignee = task.assignee.as_deref();
                            cas_types::task_assignee_matches(assignee, "", worker)
                                || assignee.zip(self.open_agent_store().ok())
                                    .and_then(|(id, agents)| cas_store::resolve_agent_identity(agents.as_ref(), id))
                                    .is_some_and(|agent| agent.name == worker)
                        })
                        .map(|_| task_ref.to_string())
                })
            })
        } else {
            None
        };
        let task_id = task_id.or(inferred_task_id.as_deref());
        let mut scoped_task =
            task_id.and_then(|task_id| self.open_task_store().ok()?.get(task_id).ok()).map(Box::new);
        let worktree_store = open_worktree_store(&cas_root).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to open worktree store: {e}")),
            data: None,
        })?;

        let system_a = match worktree_store.get(id) {
            Ok(wt) => Some(wt),
            Err(_) => worktree_store.get_by_branch(id).map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to get worktree: {e}")),
                data: None,
            })?,
        };

        // A worker-only request must bind one parked task before repository,
        // target, source and containment resolution. A stale lane is not a
        // delivery receipt. Tracked System-A epic worktrees remain explicit.
        let implicit_delivery = if task_id.is_none()
            && system_a.as_ref().is_none_or(|worktree| {
                worktree.epic_id.is_none() || worktree.branch.starts_with("factory/")
            })
        {
            Some(self.parked_delivery_for_worker(id))
        } else {
            None
        };
        if let Some(Ok((task, _))) = implicit_delivery.as_ref() {
            scoped_task = Some(task.clone());
        }
        // cas-bebc (GH #1023 finding 9): never integrate another live factory
        // session's worker or task. Asked once, after inference, before effects.
        // gate[G-93 merge-admission integrity]: Foreign factory-session owner
        if let Some((owner, caller)) = crate::factory_session_scope::foreign_owner_in_store(
            &cas_root,
            |agents, caller, now| crate::factory_session_scope::foreign_owner_of_merge(
                Some(&cas_root), agents, caller, id, scoped_task.as_deref(), now,
            ),
        ) {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(crate::gates::tag("G-93", owner.refusal(
                    &format!("worktree_merge of {id}"),
                    &caller,
                ))),
                data: None,
            });
        }
        let implicit_delivery = implicit_delivery.transpose()?;
        let task_id = task_id.or_else(|| implicit_delivery.as_ref().map(|(task, _)| task.id.as_str()));

        if let Some(task_id) = task_id {
            let tasks = crate::store::open_task_store(&cas_root)
                .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
            crate::phase_outcome::check(&cas_root, tasks.as_ref(), task_id, true)
                .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
            // cas-bddf9: the merging supervisor's own unanswered ask to a
            // peer about this task or its PR holds the merge until answered or
            // visibly overridden.
            let pr = scoped_task.as_deref().and_then(|task| task.deliverables.delivery_pr_number);
            if let Some(refusal) = self.peer_ask_merge_refusal(Some(task_id), pr, accepted_override_codes) {
                return Err(Self::error(ErrorCode::INVALID_PARAMS, refusal));
            }
        }

        // cas-9c34: the supervisor is acting on this task's merge request,
        // whatever this attempt's outcome; it is read.
        if let Some(task_id) = task_id
            && let Ok(caller) = self.get_agent_id()
            && let Some(supervisor) =
                self.open_agent_store().ok().and_then(|store| store.get(&caller).ok())
            && let Ok(queue) = crate::store::open_prompt_queue_store(&cas_root)
        {
            crate::prompt_revalidation::ack_merge_requests_acted_on(queue.as_ref(), &supervisor, task_id);
        }
        let config = Config::load(&cas_root).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to load config: {e}")),
            data: None,
        })?;
        let wt_config = config.worktrees();
        // Resolve an explicit task target before constructing any git-bound
        // object. The manager owns preflight, checkout, merge, and cleanup,
        // so constructing it from the spawn repo would mutate the wrong
        // checkout even if a later identity-only validation succeeded.
        let declared_repo_context = match task_id {
            Some(task_id) => {
                let task_store = self.open_task_store()?;
                let task = task_store.get(task_id).map_err(|error| McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(format!(
                        "worktree_merge cannot load task {task_id} for repository binding: {error}"
                    )),
                    data: None,
                })?;
                match task.deliverables.work_target.as_ref() {
                    Some(target) => Some(
                        crate::tools::core::task::repo_context::resolve_repo_context(
                            &self.cas_root,
                            target,
                        )
                        .map_err(|message| McpError {
                            code: ErrorCode::INVALID_PARAMS,
                            message: Cow::from(message),
                            data: None,
                        })?,
                    ),
                    None => None,
                }
            }
            None => None,
        };
        let cwd = declared_repo_context
            .as_ref()
            .map(|context| context.repo_root.clone())
            .unwrap_or_else(|| cas_root.parent().unwrap_or(&cas_root).to_path_buf());

        let manager_config = WorktreeConfig {
            enabled: wt_config.enabled,
            base_path: wt_config.base_path.clone(),
            branch_prefix: wt_config.branch_prefix.clone(),
            auto_merge: true, // Force merge for this operation
            cleanup_on_close: wt_config.cleanup_on_close,
            promote_entries_on_merge: wt_config.promote_entries_on_merge,
        };

        let manager = WorktreeManager::new(&cwd, manager_config).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to create worktree manager: {e}")),
            data: None,
        })?;

        let active_source = {
            match self.started_task_merge_source(&cwd, scoped_task.as_deref(),
                system_a.as_ref().map(|worktree| worktree.branch.as_str()).unwrap_or(id))?
            {
                Some(StartedMergeSource::AlreadyMerged { branch, tip, target, target_tip }) => {
                    let label = crate::worktree::GitOperations::visible_git_label;
                    return Ok(Self::success(format!(
                        "ALREADY MERGED: task {} delivery {} @ {} is already in {} @ {}. Nothing was merged, and no rebind or restore is needed.",
                        scoped_task.as_deref().map(|task| task.id.as_str()).unwrap_or("?"),
                        label(&branch), label(&tip), label(&target), label(&target_tip),
                    )));
                }
                Some(StartedMergeSource::Merge(source)) => Some(source),
                None => None,
            }
        };
        let can_prepare_remote_source = system_a.is_none()
            || (scoped_task.as_deref().is_some_and(|task| {
                task.status == cas_types::TaskStatus::AwaitingMerge
                    && task.delivery_mode == cas_types::DeliveryMode::PushBranch
            }) && system_a.as_ref().is_some_and(|worktree| {
                worktree.branch.starts_with("factory/") && !is_git_worktree(&worktree.path)
            }));
        let task_source = if active_source.is_some() {
            active_source
        } else if can_prepare_remote_source
        {
            self.task_merge_source(&manager, scoped_task.as_deref(), id)?
        } else {
            None
        };
        // An explicit branch names a delivery, while a worker-only request
        // deliberately follows the task's latest parked source. Do not let a
        // stale explicit branch silently merge a different parked round.
        let requested_branch = id.strip_prefix("origin/").unwrap_or(id);
        if implicit_delivery.is_none()
            && scoped_task.as_deref().is_some_and(|task| task.status == cas_types::TaskStatus::AwaitingMerge)
            && let Some(source) = task_source.as_ref()
            && requested_branch.starts_with("factory/")
            && requested_branch != source.branch
            && let Some(requested_tip) = requested_merge_source_tip(&cwd, requested_branch, id.starts_with("origin/"))?
            && requested_tip != source.anchor
        {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(format!(
                    "PARKED DELIVERY SOURCE CHANGED: requested branch {} at {} has a different tip. Retry with recorded branch {} at {}. No merge was attempted.",
                    crate::worktree::GitOperations::visible_git_label(requested_branch),
                    crate::worktree::GitOperations::visible_git_label(&requested_tip),
                    crate::worktree::GitOperations::visible_git_label(&source.branch),
                    crate::worktree::GitOperations::visible_git_label(&source.anchor),
                )),
                data: None,
            });
        }
        let remote_source = if can_prepare_remote_source {
            self.prepare_remote_merge_source(
                &manager, scoped_task.as_deref(), id, cleanup, task_source.as_ref(),
            )?
        } else {
            None
        };

        let (mut worktree, is_system_b, source_worktree_live, target_reason, trunk_fallback) =
            match system_a.filter(|_| remote_source.is_none()) {
                Some(mut wt) => {
                    if let Some(source) = task_source.as_ref() {
                        wt.branch = source.branch.clone();
                    } else if let Some((task, _)) = implicit_delivery.as_ref() {
                        wt.branch = task.deliverables.parked_branch.clone().expect("validated parked branch");
                    }
                    let source_worktree_live = is_git_worktree(&wt.path);
                    (wt, false, source_worktree_live, String::new(), false)
                }
                None => {
                    // A per-task delivery branch shares the worker's worktree
                    // path, but has its own Git ref (GH #1040).
                    let (assignee, source_branch) = remote_source.as_ref()
                        .map(|source| (source.assignee.clone(), source.branch.clone()))
                        .or_else(|| task_source.as_ref().map(|source| (source.assignee.clone(), source.branch.clone())))
                        .or_else(|| implicit_delivery.as_ref().map(|(task, worker)| (
                            worker.clone(), task.deliverables.parked_branch.clone().expect("validated parked branch"),
                        )))
                        .unwrap_or_else(|| system_b_merge_source(id, task_id));
                    let path = manager.worktree_path_for_worker(&assignee);
                    let source_worktree_live = is_git_worktree(&path);
                    if !source_worktree_live && remote_source.is_none() {
                        return Err(missing_merge_worktree(id, &path, scoped_task.as_deref(), refresh_task));
                    }
                    let task_store = self.open_task_store()?;
                    // cas-bd5f: agent store needed to bind explicit task_id to the
                    // System-B worker (assignee name and/or active lease holder).
                    let agent_store =
                        crate::store::open_agent_store(&cas_root).map_err(|e| McpError {
                            code: ErrorCode::INTERNAL_ERROR,
                            message: Cow::from(format!(
                                "Failed to open agent store for worktree_merge authorization: {e}"
                            )),
                            data: None,
                        })?;
                    let trunk = Config::configured_epic_base_branch(&cwd)
                        .map_or_else(|| manager.git().default_branch(), Ok)
                        .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error.to_string()))?;
                    let resolved_target = resolve_system_b_merge_target(
                        task_store.as_ref(),
                        agent_store.as_ref(),
                        task_id,
                        &assignee,
                        remote_source.as_ref().filter(|source| source.parked_recovery),
                        allow_trunk, // NOT force — dirty bypass stays separate (cas-0b32 review P1)
                        || trunk,
                    )?;
                    // cas-c85e (GH #997): the resolver is the sole merge
                    // authority. The declared WorkTarget binds the repository
                    // (cwd above), but it must not override the branch: a
                    // stale trunk target on a task moved into an epic used to
                    // replace the epic lane here and push straight to trunk.
                    let target_reason = resolved_target.reason;
                    let parent_branch = resolved_target.branch;
                    (
                        crate::types::Worktree::new(
                            format!("system-b-{assignee}"),
                            source_branch,
                            parent_branch,
                            path,
                        ),
                        true,
                        source_worktree_live,
                        target_reason,
                        resolved_target.trunk_fallback,
                    )
                }
            };

        // Stored worktree records can predate a lane rename too. Normalize
        // only an alias whose task/repository identity still proves ownership.
        worktree.parent_branch = crate::tools::core::task::repo_context::effective_epic_ref(
            &self.cas_root, &worktree.parent_branch,
        );
        // An unknown default branch refuses: guessing one skipped both the
        // lead-only and the PR requirement (cas-7412).
        let default_target = merge_target::lead_only_branch(manager.git(), &worktree.parent_branch)
            .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, format!("worktree_merge refused before any merge: {error}")))?;
        let crown_takeover = if default_target {
            crate::cloud::crown::lead_only(
                &cas_root,
                self.get_agent_id().ok().as_deref(),
                "worktree_merge to the default branch",
            )
            .map_err(|refusal| Self::error(ErrorCode::INVALID_PARAMS, refusal))?
        } else {
            None
        };
        let crown_note = crown_takeover.as_ref().map(|note| format!("\n{note}")).unwrap_or_default();

        // Bind this mutation to the task's declared work repository before
        // merge/reachability checks. A cleaned-up source is the sole
        // exception: immutable receipt and target ancestry are authenticated
        // below before source-less reconciliation can proceed.
        // gate[G-102 merge-admission integrity]: Worktree repository mismatch or worktree not found
        if source_worktree_live
            && let (Some(task_id), Some(expected)) = (task_id, declared_repo_context.as_ref())
        {
            let actual = crate::tools::core::task::repo_context::resolve_path_context(
                &worktree.path,
                &worktree.parent_branch,
            )
            .map_err(|reason| McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(crate::gates::tag("G-102", format!(
                    "⚠️ WORKTREE REPOSITORY MISMATCH\n\n\
                     Cannot resolve repository identity for {}: {reason}. \
                     Refusing before merge/reachability checks.",
                    worktree.path.display()
                ))),
                data: None,
            })?;
            // GH #1689/#1692: the declared WorkTarget binds the repository only.
            // The merge branch has one source, the resolver above; comparing it
            // with the raw task target refused an epic child that targets the
            // epic's own base (its lane is the resolved destination).
            let expected = crate::tools::core::task::repo_context::RepoContext {
                target_branch: worktree.parent_branch.clone(),
                ..expected.clone()
            };
            crate::tools::core::task::repo_context::validate_worktree_binding(
                task_id,
                &expected,
                &actual,
                &worktree.parent_branch,
                &worktree.path,
            )
            .map_err(|message| McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(crate::gates::tag("G-102", message)),
                data: None,
            })?;
        }

        // Arm only a released epic source, including System-A requests without task_id.
        // This is a background observation request, never a merge gate.
        if crate::qa_post_release::configured(&cas_root).is_some()
            && let Ok(store) = self.open_task_store()
            && let Ok(tasks) = store.list(None)
            && let Some(epic) = tasks.iter().find(|t|t.task_type == cas_types::TaskType::Epic && t.branch.as_deref() == Some(worktree.branch.as_str()))
            && let Ok(actor) = self.get_agent_id()
            && let Err(error) = crate::qa_post_release::arm_on_merge(&cas_root,epic,&actor)
        { tracing::warn!(%error,epic=%epic.id,"could not arm post-release fallback at merge request"); }

        // cas-7ce6: a stacked worker moves its branch on to the next task, so
        // the branch tip is not the parked task's reviewed SHA. Merge the
        // task's own delivery branch when it holds that SHA, and refuse rather
        // than merge another task's work under this task's name.
        if let Some(task_id) = task_id
            && let Ok(store) = self.open_task_store()
            && let Ok(task) = store.get(task_id)
        {
            match self.parked_merge_source_for_task(
                &cwd, &worktree.branch, &task,
                task_source.as_ref().filter(|source| source.branch == worktree.branch)
                    .map(|source| source.anchor.as_str()),
            ) {
                Ok(Some(delivery_branch)) => worktree.branch = delivery_branch,
                Ok(None) => {}
                Err(refusal) => {
                    return Err(McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from(refusal),
                        data: None,
                    });
                }
            }
            // Later dirty-checkout and merge-intent handling use the same
            // durable anchor that the source guard just validated.
            scoped_task = Some(Box::new(store.get(task_id).map_err(|error| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Cannot reload parked delivery after source validation: {error}")),
                data: None,
            })?));
        }

        // A stale System-A row is not a live worktree. Preserve the legacy
        // no-receipt failure while transactional delivery continues into the
        // immutable receipt/ancestry reconciliation below.
        if !source_worktree_live && remote_source.is_none() {
            return Err(missing_merge_worktree(id, &worktree.path, scoped_task.as_deref(), refresh_task));
        }

        let delivery_mode = scoped_task
            .as_deref()
            .map_or(cas_types::DeliveryMode::PushBranch, |task| task.delivery_mode);
        let local_merge = delivery_mode == cas_types::DeliveryMode::LocalMerge;
        let verification_enabled = self.load_config().verification_enabled();
        let refreshed_target = if scoped_task.is_some() && verification_enabled {
            Some(super::super::premerge_verification::refresh_review_target_status(
                &cwd,
                &worktree.parent_branch,
                delivery_mode,
            )?)
        } else {
            None
        };
        if let Some(super::super::premerge_verification::TargetRefresh::Resolved(Some(target_tip))) =
            refreshed_target.as_ref()
            && let Some(paths) = delivery_conflicts(manager.git(), target_tip, &worktree.branch)
        {
            return Err(self.queued_delivery_conflict(
                scoped_task.as_deref(),
                &worktree,
                target_tip,
                paths,
            )?);
        }

        // The existing task verifier runs on a disposable merge candidate,
        // outside the target lock. Pending/rejected reviews hold only this lane.
        // A previously published source is a receipt/reconciliation request,
        // not another delivery review. This local hint never authorizes a
        // mutation: the existing fresh containment check below must confirm it.
        // cas-a8dd: a candidate binds the review only while it can still be
        // reused: its source is the parked anchor or the branch tip, or it is
        // transactional. An earlier round's candidate would only be replaced
        // by a fresh review, so it must not hide a delivery already merged.
        let deferred_contained_review = if let Some(task) = scoped_task.as_deref() {
            let branch_tip = manager.git().resolve_commit(&worktree.branch);
            let bound = match cas_store::get_latest_verification_dispatch(&cas_root, &task.id)
                .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))? {
                Some(dispatch) => {
                    let transaction = dispatch.receipt().map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error))?.transaction().is_some();
                    super::super::premerge_verification::candidate_for_dispatch(&cas_root, &dispatch)
                    .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error))?
                    .is_some_and(|candidate| transaction
                        || task.deliverables.factory_branch_anchor.as_deref() == Some(candidate.source_sha.as_str())
                        || branch_tip.as_deref() == Some(candidate.source_sha.as_str()))
                },
                None => false,
            };
            let target = match refreshed_target.as_ref() {
                Some(super::super::premerge_verification::TargetRefresh::Resolved(tip)) => tip.clone(),
                Some(super::super::premerge_verification::TargetRefresh::FetchFailed(_)) => None,
                None => super::super::premerge_verification::review_target_for_mode(
                    &cwd,
                    &worktree.parent_branch,
                    task.delivery_mode,
                )
                .ok(),
            };
            !bound
                && target
                    .as_deref()
                    .is_some_and(|target| manager.git().is_ancestor(&worktree.branch, target))
        } else { false };
        let canonical_repo = manager.git().canonical_repo_key().map_err(|error| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Cannot resolve merge target repository identity: {error}")),
            data: None,
        })?;
        // Answer before candidate preparation, which can regenerate artifacts
        // for minutes, when this delivery's own merge already holds the lock.
        if let Some(task_id) = task_id
            && let Some((holder, path)) = crate::worktree::target_lock::same_delivery_holder(
                &cas_root, &canonical_repo, &worktree.parent_branch, task_id,
            ).map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?
        {
            return Err(delivery_merge_in_progress(&holder, &path));
        }
        // Keep one owner for this delivery through close, including daemon
        // calls and retries with different MCP arguments. The colon keeps
        // this key distinct from any Git target ref.
        let _delivery_owner = if let Some(task_id) = task_id {
            let owner = crate::worktree::target_lock::try_lock_delivery_target(
                &cas_root, &canonical_repo, &format!("delivery:{task_id}"),
            ).map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
            Some(owner.ok_or_else(|| McpError {
                code: ErrorCode::INVALID_REQUEST,
                message: Cow::from(format!(
                    "MERGE IN PROGRESS: another merge of {task_id} is still running. Read the task notes for its outcome before retrying."
                )),
                data: Some(serde_json::json!({"reason": "delivery_merge_in_progress"})),
            })?)
        } else {
            None
        };
        // Prepare the local review before any candidate push. Approval resumes
        // this same path, outside the target lock and through every merge gate.
        let premerge_approval = if let Some(task) = scoped_task.as_deref().filter(|_| !deferred_contained_review) {
            match self.prepare_premerge_verification_with_target(
                task,
                &cwd,
                &worktree.branch,
                &worktree.parent_branch,
                refreshed_target.as_ref(),
            ) {
                Ok(approval) => approval,
                Err(refusal) => {
                    // cas-80a2: a conflict first observed during preparation
                    // returns the delivery to its worker using the same
                    // delivery-mode target resolver (never stale origin after
                    // a failed fetch).
                    let conflict = (matches!(
                        refreshed_target,
                        Some(super::super::premerge_verification::TargetRefresh::Resolved(_))
                    ) && refusal.data.is_none()
                        && crate::gates::codes_in(&refusal.message).contains(&"G-104"))
                    .then(|| {
                        super::super::premerge_verification::review_target_for_mode(
                            &cwd,
                            &worktree.parent_branch,
                            task.delivery_mode,
                        )
                        .ok()
                    })
                    .flatten()
                    .and_then(|tip| {
                        delivery_conflicts(manager.git(), &tip, &worktree.branch)
                            .map(|paths| (tip, paths))
                    });
                    match conflict {
                        Some((tip, paths)) => {
                            return Err(self.queued_delivery_conflict(
                                Some(task),
                                &worktree,
                                &tip,
                                paths,
                            )?);
                        }
                        None => return Err(refusal),
                    }
                }
            }
        } else {
            None
        };
        let landing_member = remote_source.as_ref().map(|source| source.anchor.clone())
            .or_else(|| manager.git().resolve_commit(&worktree.branch))
            .filter(|_| !local_merge)
            .map(|sha| landing_candidate::Member {
                task: task_id.map_or_else(|| format!("merge-{sha}"), str::to_string),
                branch: worktree.branch.clone(),
                parked: scoped_task.as_deref().is_some_and(|task| task.status == cas_types::TaskStatus::AwaitingMerge),
                allow_trunk,
                sha,
            });
        if !deferred_contained_review && let Some(member) = &landing_member {
            landing_candidate::stage_delivery(&cas_root, &cwd, &worktree.parent_branch, member);
        }

        // All Cassy merges of this target serialize from the first origin
        // refresh through publication and durable delivery state. Waiting for
        // another merge must not block the async executor's worker thread.
        let lock_root = cas_root.clone();
        let lock_target = worktree.parent_branch.clone();
        let holder = crate::worktree::target_lock::LockHolder {
            pid: std::process::id(),
            task_id: task_id.map(str::to_string),
            source: format!("{} @ {}", worktree.branch,
                manager.git().resolve_commit(&worktree.branch).as_deref().unwrap_or("<unresolved>")),
            candidate: premerge_approval.as_ref().map(|approval| approval.candidate.proof.head_commit.clone()),
            acquired_at: chrono::Utc::now().to_rfc3339(),
        };
        let wait_receipt = crate::tools::service::mutation_receipt::current();
        let target_lock_phase = crate::tools::service::mutation_receipt::phase("target_lock");
        let wait = crate::worktree::target_lock::DELIVERY_LOCK_WAIT;
        let acquired = tokio::task::spawn_blocking(move || {
            let waited = std::cell::Cell::new(false);
            let acquired = crate::worktree::target_lock::lock_delivery_target_for(
                &lock_root, &canonical_repo, &lock_target, &holder, wait, |path, _| {
                    waited.set(true);
                    let deadline = chrono::Utc::now() + chrono::Duration::seconds(wait.as_secs() as i64);
                    crate::tools::service::mutation_receipt::merge_target_lock_wait(
                        wait_receipt.as_deref(), Some((path, deadline)));
                });
            if waited.get() {
                crate::tools::service::mutation_receipt::merge_target_lock_wait(wait_receipt.as_deref(), None);
            }
            acquired
        }).await.map_err(|error| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Merge target lock job failed: {error}")), data: None,
        })?.map_err(|error| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Could not acquire merge target lock: {error}")), data: None,
        })?;
        drop(target_lock_phase);
        let delivery_target_lock = match acquired {
            crate::worktree::target_lock::TargetLockWait::Acquired(lock) => lock,
            crate::worktree::target_lock::TargetLockWait::SameDelivery { holder, path } => {
                return Err(delivery_merge_in_progress(&holder, &path));
            }
            crate::worktree::target_lock::TargetLockWait::Expired { holder, path, waited } => {
                let holder_text = holder.as_ref().map_or_else(
                    || "an unrecorded holder (release assembly or an older Cassy)".to_string(),
                    |holder| holder.describe());
                return Err(McpError {
                    code: ErrorCode::INVALID_REQUEST,
                    message: Cow::from(format!(
                        "TARGET LOCK BUSY: {holder_text} held the target lock {} for the whole {}s wait. \
                         This request attempted nothing. Retry after that merge reports its outcome.",
                        path.display(), waited.as_secs(),
                    )),
                    data: Some(serde_json::json!({"reason": "target_lock_wait_expired",
                        "lock_path": path, "holder": holder})),
                });
            }
        };

        let pending_observation_recovery = {
            has_pending_delivery_observation_recovery(
                &cas_root,
                &worktree.id,
                task_id,
                scoped_task.as_deref(),
                &worktree.branch,
                &worktree.parent_branch,
                manager.git(),
            )?
        };

        // LocalMerge uses its local target. Pushed deliveries need fresh
        // origin containment, or the existing fallback when origin is absent.
        // gate[G-110 merge-admission integrity]: Fresh target from the merge's one origin read (containment, prepare, diverged)
        let mut target_fetched = false;
        // cas-46b9: the origin tip this merge fetched; local target may lag it.
        let fetched_target_tip: Option<String>;
        {
            let refreshed = if local_merge { Ok(None) } else {
                let _phase = crate::tools::service::mutation_receipt::phase("target_fetch");
                manager.git().fetch_merge_target(&worktree.parent_branch)
            };
            target_fetched = matches!(refreshed, Ok(Some(_)));
            fetched_target_tip = refreshed.as_ref().ok().cloned().flatten();
            match contained_merge_receipt(manager.git(), &worktree.branch, &worktree.parent_branch, refreshed) {
                Containment::Contained { receipt, origin_verified, target_tip } => {
                    if origin_verified {
                        crate::factory_ci_retry::clean_landed_candidate_ci(&cwd, &worktree.branch, &target_tip);
                    }
                    let mut contained_close = None;
                    let receipt = if deferred_contained_review {
                        format!("{receipt}\n\nNo review verdict was inferred from containment. A live registered supervisor can record its review directly with {}verification action=add task_id={} dispatch_id=null status=approved|rejected summary=\"<review evidence>\"; the verdict binds the integrated target and parked anchor.",
                            crate::tools::core::guidance::caller_prefix(),
                            scoped_task.as_deref().map(|task| task.id.as_str()).unwrap_or_default())
                    } else if let Some(task) = scoped_task.as_deref()
                        && let Some(close) = self.close_contained_parked_delivery(
                            task, &worktree.branch, &worktree.parent_branch, &target_tip,
                        ).await
                    {
                        use crate::tools::core::task::lifecycle::merge_close::CassyMergeClose;
                        if origin_verified && !pending_observation_recovery {
                            crate::tools::service::mutation_receipt::merge_followup(&close.followup(&task.id));
                            contained_close = Some(serde_json::json!({
                                "reason": "already_contained", "task_id": task.id, "origin_target_tip": target_tip,
                                "closed": matches!(close, CassyMergeClose::Closed { .. } | CassyMergeClose::AlreadyClosed),
                            }));
                        }
                        format!("{receipt}{}", close.receipt(&task.id))
                    } else { receipt };
                    // Preserve the existing behind-local checkout repair, but only
                    // after origin has proved that this source needs no CI/merge.
                    // cas-8315: judged against the local target (no origin, or
                    // origin lacks the branch), there is nothing to repair from
                    // origin, and a sync attempt would only report its failure.
                    if !origin_verified {
                        return Ok(Self::success(receipt));
                    }
                    if !pending_observation_recovery {
                        let refreshed = manager.git().reconcile_target_with_fetched_origin(&worktree.parent_branch);
                        let mut result = Self::success(format!("{receipt}{}", describe_target_reconcile(&worktree.parent_branch, &refreshed)));
                        result.structured_content = contained_close;
                        return Ok(result);
                    }
                }
                Containment::Unverified(message) => return Ok(Self::tool_error(crate::gates::tag("G-110", message))),
                Containment::NotContained if deferred_contained_review => {
                    return Ok(Self::tool_error(crate::gates::tag("G-110", "The fresh target no longer contains this source. Retry worktree_merge to prepare its candidate review before any mutation.")));
                }
                Containment::NotContained => {}
            }
        }

        if target_fetched
            && premerge_approval.is_none()
            && let Some(local) = manager.git().resolve_commit(&worktree.parent_branch)
            && let Some(message) = unrelated_target_history(
                &cwd, manager.git(), &worktree.parent_branch, &local, &worktree.branch,
            )
        {
            return Ok(Self::tool_error(crate::gates::tag("G-110", message)));
        }

        // Validate the retry's immutable identity before authorizing a new
        // transaction. A moved delivery must not acquire MergeAuthorized.
        let parked_source_tip = manager.git().resolve_commit(&worktree.branch);
        if let Some(expected) = expected_delivery
            && (parked_source_tip.as_deref() != Some(expected.sha.as_str())
                || worktree.branch != expected.branch
                || worktree.parent_branch != expected.target
                || cwd != expected.repo)
        {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from("CI RETRY SOURCE MOVED: \
                    parked delivery changed after authorization; no merge was attempted."),
                data: None,
            });
        }
        // cas-a047: a branch red the same way twice takes only its fix.
        let red_hold_fix = match crate::deterministic_red::merge_admission(
            &cas_root, &cwd, &worktree.parent_branch, &worktree.branch,
            scoped_task.as_deref().map(|task| task.id.as_str()).or(task_id),
        ) {
            Ok(fix) => fix,
            Err(message) => return Ok(Self::tool_error(message)),
        };


        // cas-369f: force (dirty) ≠ cleanup (remove). System-B factory
        // workers default to preserving the worktree mid-session.
        let mut do_cleanup =
            resolve_worktree_merge_cleanup(cleanup, is_system_b, wt_config.cleanup_on_close);
        let publish_before_ref = manager.git().has_origin_remote() && !local_merge;
        // A default-branch publication may require a PR even without a task
        // verifier. Keep its source until publication, including cleanup=true.
        let defer_reviewed_cleanup = (premerge_approval.is_some() || publish_before_ref);

        // Inspect the delivery range before Git changes the target. Never poll
        // for unfinished CI or let a docs-only tip mask earlier code.
        let ci_source = remote_source.as_ref()
            .map(|source| source.anchor.as_str())
            .or(parked_source_tip.as_deref())
            .unwrap_or(worktree.branch.as_str());
        // cas-5ea7: an eligible hotfix merges on the lane's merge checks alone;
        // its deferred checks become the post-merge receipt at close.
        let fast_lane = scoped_task.as_deref()
            .and_then(|task| Some((task, crate::fast_lane::configured(&cas_root)?)))
            .and_then(|(task, lane)| {
                let head = crate::fast_lane::resolve(&cwd, ci_source)?;
                let eligibility = crate::fast_lane::evaluate_delivery(&lane, task, &cwd, &worktree.parent_branch, &head);
                let note = crate::fast_lane::eligibility_note(&lane, &head, &eligibility);
                // gate[G-109 merge-admission integrity]: Fast-lane eligibility at merge
                let note = if matches!(eligibility, crate::fast_lane::Eligibility::Refused(_)) {
                    crate::gates::tag("G-109", note)
                } else {
                    note
                };
                Some((lane, head, eligibility, note))
            });
        let fast_lane_lookup = fast_lane.as_ref()
            // No lane-specific CI or trusted receipt without its pre-merge PASS.
            .filter(|(_, _, eligibility, _)| premerge_approval.is_some()
                && matches!(eligibility, crate::fast_lane::Eligibility::Eligible { .. }))
            .and_then(|(lane, head, _, _)| fast_lane_ci(lane, head, &cwd));
        let fast_lane_head = fast_lane_lookup.as_ref()
            .and(fast_lane.as_ref())
            .map(|(_, head, _, _)| head.clone());
        let fast_lane_notice = fast_lane.as_ref()
            .map(|(_, _, _, note)| format!("{note}\n\n"))
            .unwrap_or_default();
        // The local target may not exist yet for an origin-only epic.
        // Inspect the same fetched commit as the landing receipt.
        let landing_target = fetched_target_tip.as_deref().unwrap_or(worktree.parent_branch.as_str());
        let branch_ci_lookup = fast_lane_lookup.unwrap_or_else(|| {
            let _phase = crate::tools::service::mutation_receipt::phase("branch_ci");
            lookup_branch_ci(ci_source, landing_target, &cwd)
        });
        let unparked_notice = scoped_task.as_deref()
            .filter(|task| task.status == cas_types::TaskStatus::InProgress
                && task.task_type != cas_types::TaskType::Epic)
            .map(|task| format!(
                "⚠️ UNPARKED TASK: {} was in_progress when this explicit merge was requested. The worker had not parked the delivery; green CI alone does not prove worker completion.\n\n",
                task.id,
            ))
            .unwrap_or_default();
        let mut ci_prefix = format!("{unparked_notice}{fast_lane_notice}{}",
            describe_branch_ci_lookup(&worktree.branch, &branch_ci_lookup));
        let mut branch_ci_state = branch_ci_lookup.state;
        // cas-46b9: on a receipt-policy target the landing receipt is the one
        // answer to "may this land"; it replaces every advisory CI reading,
        // including the verdict continuation's (cas-775e).
        let mut landing_refusal = None;
        // cas-8ac3: what the landing queue found, as the refusal's reason.
        let mut landing_code = None;
        // cas-8ac3: on a receipt target nothing is published without an admitted candidate.
        let mut receipt_owed = false;
        let proven_landing = if publish_before_ref {
            let _phase = crate::tools::service::mutation_receipt::phase("landing_receipt");
            // Reconcile fast-forwards the local target to this tip before the
            // merge, so it is the base publication will see.
            match landing_receipt::policy_for(&cwd, &worktree.parent_branch, landing_target) {
                Err(message) => {
                    landing_refusal = Some(crate::gates::tag("G-108", format!("LANDING POLICY REFUSED: {message}. No merge was attempted.")));
                    None
                }
                Ok(None) => None,
                // cas-8ac3: the receipt is the landing candidate's, the merge
                // of this delivery onto the fetched target, never its own tip's.
                Ok(Some(policy)) => {
                    receipt_owed = true;
                    match manager.git().resolve_commit(landing_target).zip(landing_member.clone()) {
                        None => {
                            landing_refusal = Some(crate::gates::tag("G-108", format!(
                                "LANDING SOURCE UNRESOLVED: {} or {} does not resolve to a commit. No merge was attempted.",
                                worktree.branch, worktree.parent_branch,
                            )));
                            None
                        }
                        Some((tip, member)) => match landing_candidate::admit(
                            &cas_root, &cwd, &worktree.parent_branch, policy, branch_ci_lookup.repo.as_deref(),
                            &tip, member,
                        ) {
                            // Origin already holds this delivery: nothing is
                            // left to prove, and nothing more may be published.
                            Ok(None) => None,
                            Ok(Some(landing)) => {
                                let receipt = &landing.proven.receipt;
                                ci_prefix.push_str(&receipt.describe());
                                branch_ci_state = BranchCiState::Green {
                                    sha: receipt.head.clone(), url: Some(receipt.run.clone()), test_checks: receipt.jobs.clone(),
                                };
                                Some(landing)
                            }
                            Err(hold) => {
                                ci_prefix.push_str(&hold.note);
                                landing_code = hold.code;
                                match hold.refusal {
                                    landing_receipt::Refusal::Ci(state) => branch_ci_state = state,
                                    landing_receipt::Refusal::Landing(message) => landing_refusal = Some(message),
                                }
                                None
                            }
                        },
                    }
                }
            }
        } else {
            None
        };
        // cas-fd0a: CI state alone admits the merge; the daemon's red-epic
        // integration gate (cas-6f48) is retired with the rolling sweep.
        let branch_ci_admission = admit_branch_ci(&branch_ci_state)
            .and_then(|()| landing_refusal.map_or(Ok(()), Err))
            .and_then(|()| {
            if let Some(approval) = premerge_approval.as_ref()
                .filter(|approval| approval.target_catch_up && proven_landing.is_none())
                && !matches!(&branch_ci_state, BranchCiState::Green { sha, .. } if sha == &approval.candidate.source_sha)
            {
                return Err(crate::gates::tag("G-108", format!(
                    "CODE CI REQUIRED: inherited approval needs green lane CI at {}. No merge was attempted.",
                    approval.candidate.source_sha,
                )));
            }
            Ok(())
        });
        if let Err(message) = branch_ci_admission {
            crate::quality_ledger::check_run(&cas_root, crate::quality_ledger::Check {
                natural_key: format!(
                    "merge_gate|{}|{}|refused",
                    worktree.branch,
                    branch_ci_state.sha()
                ),
                check_id: crate::quality_ledger::MERGE_GATE_CHECK,
                stage: cas_store::CheckStage::Lane,
                outcome: cas_store::CheckOutcome::Fail,
                task_id,
                sha: Some(branch_ci_state.sha()),
                minutes: None,
                link: None,
                actor: None,
            });
            // cas-d1eb: CI refuses before Git runs. Withdraw the durable
            // intent, including one stranded by an earlier attempt, while
            // retaining the approved receipt for a supervisor retry.
            // An already-merged reconciliation must never be downgraded.

            let mut retry_notice = String::new();
            let mut data = None;
            let refusal = ci_refusal_reason(&branch_ci_state);
            let pending = refusal == cas_store::DeliveryReason::CiPending;
            if expected_delivery.is_some() && pending {
                data = Some(serde_json::json!({ "reason": crate::factory_ci_retry::CI_PENDING_RETRY_ARMED }));
            } else if pending
                && let Some(request) = self.pending_ci_retry(
                    scoped_task.as_deref(), id, &worktree.branch, &worktree.parent_branch, &cwd,
                    parked_source_tip.as_deref(), branch_ci_state.sha(), force, allow_trunk, cleanup, fast_lane_head.is_some(),
                )
            {
                (retry_notice, data) = arm_pending_ci_retry(&cas_root, &request);
            }
            if let Some(task_id) = task_id {
                cas_store::note_delivery_reason(
                    &cas_root,
                    task_id,
                    &refusal,
                    Some(branch_ci_state.sha()),
                    &self.get_agent_id().unwrap_or_else(|_| "unregistered".to_string()),
                );
            }
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(format!("{ci_prefix}{message}{retry_notice}")),
                data: data.or_else(|| pending
                    .then(|| serde_json::json!({"reason": crate::factory_ci_retry::CI_PENDING})))
                    .or_else(|| landing_code.map(|code| serde_json::json!({"reason": code}))),
            });
        }
        if let (Some(task_id), BranchCiState::Green { sha, .. }) = (task_id, &branch_ci_state) {
            cas_store::note_delivery_reason(
                &cas_root,
                task_id,
                &cas_store::DeliveryReason::CiGreen,
                Some(sha.as_str()),
                &self.get_agent_id().unwrap_or_else(|_| "unregistered".to_string()),
            );
        }
        // GH #2833: a push into a branch cancels the gate run on its main-bound
        // PR. Queue the merge until that run (or a QA walk on its head) ends.
        // gate[G-178 merge-admission integrity]: Merge into a branch whose main-bound PR gate run or QA walk is in flight is queued
        if publish_before_ref
            && !gate_released
            && let Some(run) = super::super::gate_hold::in_flight(&cas_root, &cwd, &worktree.parent_branch)
        {
            let supervisor = self.resolve_live_supervisor_authority().ok()
                .filter(|supervisor| self.has_server_internal_identity(&supervisor.id));
            if let Some(reason) = override_reason.map(str::trim).filter(|reason| !reason.is_empty()) {
                if supervisor.is_none() {
                    return Err(McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from(crate::gates::tag("G-178", format!(
                            "{ci_prefix}GATE RUN IN FLIGHT: {} has an open PR into the default branch ({}) whose {} on head {} is still running. supervisor_override refused: caller {} is not a live registered supervisor, and only one may cancel that run. No merge was attempted.",
                            worktree.parent_branch, run.pr, run.cause, run.head,
                            self.get_agent_id().unwrap_or_else(|_| "(unregistered)".to_string()),
                        ))),
                        data: None,
                    });
                }
                accepted_override_codes.push("G-178");
                ci_prefix.push_str(&format!(
                    "Gate hold overridden: this merge cancels the {} on {} ({}). Reason: {reason}\n\n",
                    run.cause, run.head, run.pr,
                ));
            } else {
                let request = match expected_delivery {
                    Some(expected) => Some(crate::factory_ci_retry::Retry {
                        armed_at: Some(chrono::Utc::now()),
                        gate_hold: Some(run.head.clone()),
                        ..expected.clone()
                    }),
                    None => parked_source_tip.as_deref().zip(supervisor).and_then(|(source_sha, supervisor)| {
                        let session = supervisor.factory_session.clone()?;
                        let parked = scoped_task.as_deref()
                            .is_some_and(|task| task.status == cas_types::TaskStatus::AwaitingMerge);
                        Some(crate::factory_ci_retry::Retry {
                            task: task_id.map_or_else(|| format!("merge-{source_sha}"), str::to_string),
                            worktree: id.to_string(),
                            branch: worktree.branch.clone(), sha: source_sha.to_string(),
                            ci_sha: branch_ci_state.sha().to_string(),
                            target: worktree.parent_branch.clone(), repo: cwd.clone(),
                            supervisor: supervisor.id.clone(), session,
                            force, allow_trunk, cleanup,
                            armed_at: Some(chrono::Utc::now()),
                            delivery: None, ci_rerun: Vec::new(),
                            fast_lane: fast_lane_head.is_some(),
                            gate_hold: Some(run.head.clone()),
                            unparked: (!parked).then(|| crate::factory_ci_retry::Unparked {
                                task_id: task_id.map(str::to_string),
                            }),
                        })
                    }),
                };
                let (queued, data) = match request.map(|request| crate::factory_ci_retry::arm(&cas_root, &request).map(|()| request)) {
                    Some(Ok(request)) => (
                        format!("Queued {} at {}: when the run finishes, every merge queued for {} lands back-to-back, each through its own gates.",
                            request.branch, request.sha, request.target),
                        Some(serde_json::json!({"reason": super::super::gate_hold::GATE_HOLD_QUEUED})),
                    ),
                    Some(Err(error)) => (format!("The queued merge could not be saved ({error}); retry after the run finishes."), None),
                    None => ("Not queued: only a live supervisor's merge of a resolvable source queues; retry after the run finishes.".to_string(), None),
                };
                return Err(McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(crate::gates::tag("G-178", format!(
                        "{ci_prefix}GATE RUN IN FLIGHT: {} has an open PR into the default branch ({}) whose {} on head {} is still running; a push now would cancel it. No merge was attempted. {queued} To merge now, a supervisor passes supervisor_override=true with a reason.",
                        worktree.parent_branch, run.pr, run.cause, run.head,
                    ))),
                    data,
                });
            }
        }
        let ci_policy_notice = if matches!(branch_ci_state, BranchCiState::Green { .. }) {
            CI_VALIDATED_POLICY_NOTICE
        } else {
            CI_ADVISORY_POLICY_NOTICE
        };
        let dirty_override = force && source_worktree_live && manager.git().classify_dirty_status(&worktree.path)
            .is_ok_and(|dirty| dirty.is_blocked() || do_cleanup && !dirty.warnings.is_empty());
        let observed_source_tip = parked_source_tip.clone();
        let pending_observation = match (
            task_id,
            declared_repo_context.as_ref(),
            observed_source_tip.as_deref(),
            self.get_agent_id(),
        ) {
            (Some(task_id), Some(context), Some(source_tip), Ok(actor))
                if worktree.parent_branch == context.target_branch =>
            {
                Some((
                    task_id.to_string(),
                    worktree.branch.clone(),
                    context.target_branch.clone(),
                    source_tip.to_string(),
                    actor,
                ))
            }
            _ => None,
        };

        // Carries the target-sync line from inside the merge branch out to the
        // receipt; empty when nothing needed reconciling.
        let mut reconcile_note = String::new();
        let mut pushed_source_note = String::new();
        let mut unpublished_merge_base = None;
        let mut early_target_push = None;
        let mut production_batch_checked = false;
        let mut merge_commit = {
            reject_closed_epic_merge_target(
                self.open_task_store()?.as_ref(),
                &cas_root,
                &cwd,
                &worktree.parent_branch,
            )?;

            // cas-0a21: final compare-and-swap read of the target ref, taken
            // under the target lock immediately before Git runs. Any drift
            // that landed since preflight is refused here, so the common case
            // never reaches Git at all and needs no rollback.


            // cas-42e1 (GH #703): reconcile the local target with origin
            // BEFORE merging. Merging into a target whose origin has already
            // advanced produces a push that can only be rejected, and the
            // operator is then left holding a merge commit they did not ask
            // for on a branch they must now unpick. Refusing here costs
            // nothing; refusing after the merge costs a recovery.
            let reconcile = if local_merge {
                crate::worktree::git::TargetReconcile::NoRemote
            } else if target_fetched {
                manager.git().reconcile_target_with_fetched_origin(&worktree.parent_branch)
            } else {
                manager.git().reconcile_target_with_origin(&worktree.parent_branch)
            };
            if let crate::worktree::git::TargetReconcile::PreparationFailed { reason } = &reconcile
            {
                return Err(target_preparation_error(&worktree.parent_branch, reason));
            }
            if let crate::worktree::git::TargetReconcile::Diverged {
                local,
                remote,
                ahead,
                behind,
            } = &reconcile
            {
                return Ok(Self::tool_error(target_diverged_error(
                    &ci_prefix,
                    &worktree.parent_branch,
                    local,
                    remote,
                    *ahead,
                    *behind,
                )));
            }
            if premerge_approval.is_none()
                && let crate::worktree::git::TargetReconcile::AheadOfRemote { local, .. } = &reconcile
                && let Some(message) = unrelated_target_history(
                    &cwd, manager.git(), &worktree.parent_branch, local,
                    parked_source_tip.as_deref().unwrap_or(&worktree.branch),
                )
            {
                return Ok(Self::tool_error(crate::gates::tag("G-110", message)));
            }
            reconcile_note = describe_target_reconcile(&worktree.parent_branch, &reconcile);

            // Origin may have delivered this source while the local target
            // was behind. Re-check the reconciled ref before merge side effects.
            if !pending_observation_recovery
                && let Some(receipt) = contained_after_reconcile(
                    manager.git(), &worktree.branch, &worktree.parent_branch, &reconcile,
                )
            {
                return Ok(Self::success(format!("{receipt}{reconcile_note}")));
            }

            // CI lookup/reconciliation may take time while the worker keeps
            // working. A pre-lookup check alone must not authorize a new tip.
            if let Some(anchor) = parked_source_tip.as_deref()
                && manager.git().resolve_commit(&worktree.branch).as_deref() != Some(anchor)
            {
                return Err(McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(format!(
                        "PARKED DELIVERY SOURCE MOVED: {} no longer matches parked branch_tip {anchor}. Re-park the pushed, validated source before retrying. No merge was attempted.",
                        worktree.branch,
                    )),
                    data: None,
                });
            }

            // A parked pushed ref is independent of the worker's next task.
            // Only the preserving path may bypass the source checkout gate;
            // exact origin/anchor agreement is verified inside the manager.
            let parked_anchor = parked_source_tip.as_deref();
            let dirty_pushed_anchor = if !force && !do_cleanup && source_worktree_live
                && scoped_task.as_deref().is_some_and(|task| task.status == cas_types::TaskStatus::AwaitingMerge) {
                let dirty = manager.git().classify_dirty_status(&worktree.path)
                    .map_err(|error| worktree_merge_mcp_error(error.into(), &worktree.branch, &worktree.parent_branch))?;
                parked_anchor.filter(|_| dirty.is_blocked())
            } else {
                None
            };
            if let Some(approval) = premerge_approval.as_ref() {
                let current = self.open_task_store()?.get(&approval.candidate.task_id)
                    .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
                let catch_up = std::time::Instant::now();
                let base = proven_landing.as_ref().map(|landing| landing.proven.receipt.base.as_str());
                let validated = approval.recheck(&cas_root, &current, base, true);
                tracing::info!(task_id = %approval.candidate.task_id, lap = delivery_target_lock.lap(),
                    catch_up_ms = catch_up.elapsed().as_millis() as u64, ok = validated.is_ok(),
                    "approved candidate catch-up lap");
                validated.map_err(|error| {
                    // Only a measured change takes the one fresh attempt; an
                    // unmeasured re-check keeps the approval and holds the merge.
                    let reason = match &error {
                        super::super::premerge_verification::MergeRecheck::Changed(_) => APPROVAL_CHANGED_UNDER_LOCK,
                        super::super::premerge_verification::MergeRecheck::Unmeasured(_) => "review_recheck_failed",
                    };
                    let mut refusal = Self::error(ErrorCode::INVALID_PARAMS, error.to_string());
                    refusal.data = Some(serde_json::json!({"reason": reason, "dispatch_id": approval.dispatch_id}));
                    refusal
                })?;
            }
            // qa.visual_gate=release: one delivery's merge owes no walk; the release walk does.
            let release_walk_owns = scoped_task.as_deref().is_some_and(|task| task.task_type != cas_types::TaskType::Epic)
                && crate::qa_batch::production::release_owns_visual(&cas_root);
            let production_batch = if !release_walk_owns && crate::qa_batch::production::branch(&cas_root, &cwd).as_deref()
                == Some(worktree.parent_branch.as_str())
            {
                let target = &worktree.parent_branch;
                let source = parked_source_tip.as_deref().or(observed_source_tip.as_deref())
                    .and_then(|sha| manager.git().resolve_commit(sha))
                    .or_else(|| manager.git().resolve_commit(&worktree.branch));
                let base = manager.git().resolve_commit(target);
                if let (Some(source), Some(base)) = (source, base)
                {
                    let scope = crate::qa_batch::production::affected_deliveries(&cas_root, &cwd, target, &base, &source)
                        .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, format!("PRODUCTION_BATCH_QA_SCOPE_UNRESOLVED candidate_sha={source}: {error}")))?;
                    if scope.is_empty() {
                        None
                    } else {
                        let refusal = |head| Self::error(ErrorCode::INVALID_PARAMS, format!("PRODUCTION_BATCH_QA_REQUIRED candidate_sha={head}"));
                        let built;
                        let reviewed = match premerge_approval.as_ref().filter(|approval| {
                            approval.candidate.source_sha == source && approval.candidate.target_sha == base
                        }) {
                            Some(approval) => &approval.candidate,
                            None => {
                                let task = scoped_task.as_deref().ok_or_else(|| refusal(&source))?;
                                built = self.build_verification_candidate_for_batch(task, &cwd, &worktree.branch, target)?;
                                &built
                            }
                        };
                        let head = &reviewed.proof.head_commit;
                        if reviewed.source_sha != source || reviewed.target_sha != base {
                            return Err(refusal(head));
                        }
                        let candidate = cas_store::ProductionCandidate { source_sha: source, base_sha: base, tree: reviewed.tree.clone() };
                        crate::qa_batch::production::admit_scoped(&cas_root, &cwd, &candidate, Some(head), task_id, &scope)
                            .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error))?;
                        Some((candidate, head.clone()))
                    }
                } else {
                    None
                }
            } else {
                None
            };
            // A confirmed default-branch queue requires a PR. Route it before
            // target mutation, after the same review/CI/source admission as a merge.
            production_batch_checked = production_batch.is_some();
            // cas-662e: no slug is "not GitHub" only when origin says so. A
            // GitHub origin whose canonical lookup (or the CI walk before it)
            // failed never asked the queue; merging locally hit GH013.
            // gate[G-111 merge-admission integrity]: Protected default branch requires a PR
            if publish_before_ref && default_target
                && branch_ci_lookup.repo.is_none()
                && !matches!(crate::github_repo::origin_slug(&cwd, BRANCH_CI_LOOKUP_TIMEOUT), Ok(None))
            {
                tracing::warn!(target = %worktree.parent_branch, "GitHub repository unresolved; merge refused before any local merge");
                return Err(Self::error(ErrorCode::INVALID_PARAMS, crate::gates::tag("G-111", format!(
                    "{ci_prefix}PROTECTED_DEFAULT_BRANCH_REQUIRES_PR: merge queue state unknown for {} ({}); no merge was attempted, retry worktree_merge. Local target and source retained.",
                    worktree.parent_branch,
                    rate_limited_lookup(&branch_ci_state).unwrap_or("GitHub repository unresolved"),
                ))));
            }
            let protected_pr_refusal = |error: String| Self::error(ErrorCode::INVALID_PARAMS,
                crate::gates::tag("G-111", format!("PROTECTED_DEFAULT_BRANCH_REQUIRES_PR: {error}. Local target and source retained.")));
            let pr_route = protected_pr_route(publish_before_ref, default_target, proven_landing.as_ref(), receipt_owed, || {
                let Some(slug) = branch_ci_lookup.repo.as_deref() else { return Ok(None) };
                if !force && source_worktree_live {
                    let dirty = manager.git().classify_dirty_status(&worktree.path)
                        .map_err(|error| worktree_merge_mcp_error(error.into(), &worktree.branch, &worktree.parent_branch))?;
                    if (dirty.is_blocked() && dirty_pushed_anchor.is_none())
                        || (do_cleanup && !dirty.warnings.is_empty())
                    {
                        return Err(worktree_merge_mcp_error(
                            crate::worktree::WorktreeError::UncommittedChanges(dirty.describe_blocking()),
                            &worktree.branch, &worktree.parent_branch,
                        ));
                    }
                }
                let source = parked_source_tip.as_deref().or(observed_source_tip.as_deref())
                    .map(str::to_string).or_else(|| manager.git().resolve_commit(&worktree.branch))
                    .ok_or_else(|| Self::error(ErrorCode::INVALID_PARAMS, crate::gates::tag("G-111", "PR source tip is unresolved")))?;
                let queued = super::super::protected_pr::queued(&cwd, slug, &worktree.parent_branch).map_err(protected_pr_refusal)?;
                Ok(queued.then_some((slug, source)))
            })?;
            if let Some(landing) = proven_landing.as_ref() {
                let covers = if !landing.proven.batch() {
                    Ok(())
                } else if production_batch.is_some() {
                    Err("its production QA batch is bound to the target tip".to_string())
                } else {
                    premerge_approval.as_ref().map_or(Ok(()), |approval| {
                        approval.candidate.verify_landing(&landing.proven.commit)
                    })
                };
                let review = premerge_approval.as_ref().map(|approval| (approval.dispatch_id.clone(), approval.verdict_id.clone()));
                if let Err(hold) = landing.confirm(&cas_root, &cwd, &worktree.parent_branch, review, covers) {
                    let (state, message) = match hold.refusal {
                        landing_receipt::Refusal::Ci(state) => (Some(state), hold.note),
                        landing_receipt::Refusal::Landing(message) => (None, message),
                    };
                    let (mut retry_notice, mut data) = (String::new(), hold.code.map(|code| serde_json::json!({"reason": code})));
                    if let Some(state) = state.as_ref() {
                        data = Some(serde_json::json!({"reason": crate::factory_ci_retry::CI_PENDING}));
                        if expected_delivery.is_some() {
                            data = Some(serde_json::json!({"reason": crate::factory_ci_retry::CI_PENDING_RETRY_ARMED}));
                        } else if let Some(request) = self.pending_ci_retry(
                            scoped_task.as_deref(), id, &worktree.branch, &worktree.parent_branch, &cwd,
                            parked_source_tip.as_deref(), state.sha(), force, allow_trunk, cleanup, fast_lane_head.is_some(),
                        ) {
                            let armed = arm_pending_ci_retry(&cas_root, &request);
                            retry_notice = armed.0;
                            data = armed.1.or(data);
                        }
                    }
                    return Err(McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from(format!("{ci_prefix}{} No merge was attempted.{retry_notice}", message.trim_end())),
                        data,
                    });
                }
            }
            if let Some((slug, source)) = pr_route {
                let pr = super::super::protected_pr::prepare(
                    &cwd, slug, &worktree.branch, &worktree.parent_branch, &source, scoped_task.as_deref(),
                ).map_err(protected_pr_refusal)?;
                if let Some((candidate, head)) = &production_batch
                    && (source != candidate.source_sha || manager.git().fetch_merge_target(&worktree.parent_branch)
                        .ok().flatten().as_deref() != Some(candidate.base_sha.as_str()))
                {
                    return Err(Self::error(ErrorCode::INVALID_PARAMS, format!("PRODUCTION_BATCH_QA_REQUIRED candidate_sha={head}")));
                }
                if manager.git().resolve_commit(&worktree.branch).is_some_and(|head| head != source) {
                    return Err(Self::error(ErrorCode::INVALID_PARAMS, crate::gates::tag("G-111", "PR source moved before auto-merge; no auto-merge was enabled")));
                }
                if let Some(approval) = premerge_approval.as_ref() {
                    let current = self.open_task_store()?.get(&approval.candidate.task_id)
                        .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
                    approval.validate_for_merge(&cas_root, &current)
                        .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error.to_string()))?;
                }
                if let Some(task) = scoped_task.as_deref() {
                    let store = self.open_task_store()?;
                    let current = store.get(&task.id)
                        .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
                    if current.is_terminal() || current.assignee != task.assignee
                        || current.deliverables.work_target != task.deliverables.work_target
                        || crate::tools::core::task::lifecycle::close_ops::delivery_branch_tip(
                            &cwd, &current, &worktree.branch).as_deref() != Some(source.as_str())
                    {
                        return Err(Self::error(ErrorCode::INVALID_PARAMS, crate::gates::tag("G-111", "Delivery changed before PR auto-merge; no auto-merge was enabled")));
                    }
                    let mut next = current.clone();
                    next.status = cas_types::TaskStatus::AwaitingMerge;
                    next.pending_worktree_merge = true;
                    next.deliverables.mint_or_append(&source);
                    next.deliverables.parked_branch = Some(worktree.branch.clone());
                    next.deliverables.delivery_pr_number = Some(pr.number);
                    next.updated_at = chrono::Utc::now();
                    store.update_if_current(&next, &current)
                        .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error.to_string()))?;
                }
                super::super::protected_pr::arm(self, &cwd, &pr, task_id, accepted_override_codes)
                    .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error))?;
                let mut result = Self::success(format!(
                    "{ci_prefix}PR queued: {} (source {} at {source}, target {}). Auto-merge enabled for this exact head; no local merge or default-branch push was attempted. Source worktree retained. The merge queue owns landing; Cassy reconciles the task after publication.{crown_note}",
                    pr.url, worktree.branch, worktree.parent_branch,
                ));
                result.structured_content = Some(serde_json::json!({
                    "reason": crate::factory_ci_retry::PR_MERGE_QUEUED,
                    "crown_takeover": crown_takeover,
                }));
                return Ok(result);
            }
            if let Some((task_id, source_branch, target_branch, source_tip, actor)) =
                pending_observation.as_ref()
            {
                cas_store::record_pending_observed_delivery_merge(
                    &cas_root,
                    task_id,
                    source_branch,
                    target_branch,
                    source_tip,
                    actor,
                )
                .map_err(|error| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(delivery_observation_intent_failure_message(
                        &worktree.id,
                        task_id,
                        error,
                    )),
                    data: None,
                })?;
            }
            if let (Some(landing), Ok(actor)) = (proven_landing.as_ref(), self.get_agent_id()) {
                landing.intend_others(&cas_root, &worktree.parent_branch, &actor)
                    .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, format!(
                        "Merge of {} was not attempted: {error}.", worktree.branch,
                    )))?;
            }

            let pushed_anchor = remote_source.as_ref().map(|source| source.anchor.as_str())
                .or(dirty_pushed_anchor);
            // GH #2151: a local_merge delivery integrates its exact local
            // anchor; only a pushed delivery owes origin source-ref proof.
            let source_proof = if local_merge {
                crate::worktree::SourceProof::LocalAnchor
            } else {
                crate::worktree::SourceProof::PushedRef
            };
            let source_label = match source_proof {
                crate::worktree::SourceProof::PushedRef => "pushed ref origin/",
                crate::worktree::SourceProof::LocalAnchor => "local ref ",
            };
            let attempted_target_tip = manager.git().resolve_commit(&worktree.parent_branch);
            unpublished_merge_base = attempted_target_tip.clone();
            let merge_result = if publish_before_ref || production_batch.is_some() {
                let branch = worktree.parent_branch.clone();
                let publication_source = parked_source_tip.as_deref().unwrap_or(&worktree.branch).to_string();
                // cas-8a0b: a live delivery checkout lends the installed
                // dependencies its pre-push hook runs. A remote-only delivery
                // has none, so a leftover directory there lends nothing.
                let delivery_checkout = source_worktree_live.then(|| worktree.path.clone());
                let mut publish = |head: &str, base: &str| {
                    // cas-46b9: publish only the exact tree the receipt proved, on its base.
                    match proven_landing.as_ref().map(|landing| &landing.proven.receipt) {
                        Some(receipt) => receipt.admit_landing(&cwd, head, base)
                            .map_err(|mismatch| crate::worktree::GitError::CommandFailed(receipt.explain(&mismatch)))?,
                        None if receipt_owed => return Err(crate::worktree::GitError::CommandFailed(crate::gates::tag("G-108", format!(
                            "LANDING RECEIPT REQUIRED: {head} has no admitted landing candidate on {branch}. Nothing was published.",
                        )))),
                        None => {}
                    }
                    if let Some((candidate, reviewed)) = &production_batch {
                        crate::qa_batch::production::validate_landing(&cwd, candidate, reviewed, head, base)
                            .map_err(crate::worktree::GitError::CommandFailed)?;
                        if !publish_before_ref {
                            return Ok(head.to_string());
                        }
                    }

                    if let Some(approval) = premerge_approval.as_ref() {
                        // cas-8ac3: in a candidate the reviewed landing is this
                        // delivery's own commit, which a batch keeps below the head.
                        let landed = proven_landing.as_ref().map_or(head, |landing| landing.proven.commit.as_str());
                        approval.verify_landing(landed).map_err(crate::worktree::GitError::CommandFailed)?;
                    }
                    // Run detached landing validation first: it must preserve
                    // concurrent writers even when the local target is ahead.
                    if let Some(message) = unrelated_target_history(
                        &cwd, manager.git(), &branch, base, &publication_source,
                    ) {
                        return Err(crate::worktree::GitError::CommandFailed(crate::gates::tag("G-110", message)));
                    }
                    // A peer reconciliation merge would publish a tree no receipt proved.
                    let outcome = manager.git().publish_merge_candidate(
                        &branch, head, premerge_approval.is_none() && production_batch.is_none() && proven_landing.is_none(),
                        delivery_checkout.as_deref(),
                    );
                    let published = match &outcome {
                        crate::worktree::git::TargetPushOutcome::Pushed { sha }
                        | crate::worktree::git::TargetPushOutcome::AlreadyCurrent { sha } => {
                            record_published_merge(manager.git(), Some(sha), &branch, &outcome);
                            sha.clone()
                        }
                        _ => head.to_string(),
                    };
                    let confirmed = outcome.is_published();
                    let push_state = outcome.push_state_label();
                    early_target_push = Some((branch.clone(), outcome));
                    if confirmed {
                        Ok(published)
                    } else {
                        // The early return below reports the recovery.
                        Err(crate::worktree::GitError::CommandFailed(push_state.into()))
                    }
                };
                // cas-8ac3: a proven candidate takes the same path as a merge,
                // with every check of it; the target fast-forwards to it.
                let proven = proven_landing.as_ref().map(|landing| landing.proven.receipt.head.as_str());
                if let Some(anchor) = pushed_anchor {
                    let result = manager.merge_parked_delivery_preserving_worktree(&mut worktree, anchor, source_proof, Some(&mut publish), proven);
                    if result.is_ok() {
                        pushed_source_note = format!(
                            "\nSource: {source_label}{} @ {anchor}; worker worktree left untouched (isolated merge, cleanup=false).",
                            worktree.branch,
                        );
                    }
                    result
                } else {
                    let source = parked_source_tip.as_deref().unwrap_or(&worktree.branch).to_string();
                    manager.merge_preserving_worktree_at_with_publication(
                        &mut worktree, force, do_cleanup, &source, Some(&mut publish), proven,
                    )
                }
            } else if let Some(anchor) = pushed_anchor {
                let result = manager.merge_parked_delivery_preserving_worktree(&mut worktree, anchor, source_proof, None, None);
                if result.is_ok() {
                    pushed_source_note = format!(
                        "\nSource: {source_label}{} @ {anchor}; worker worktree left untouched (isolated merge, cleanup=false).",
                        worktree.branch,
                    );
                }
                result
            } else if let Some(source_sha) = parked_source_tip.as_deref() {
                // The receipt names what CI reviewed. Keep branch identity
                // intact while every Git merge operation consumes that SHA.
                manager.merge_preserving_worktree_at(&mut worktree, force, do_cleanup, source_sha)
                    .and_then(|commit| {
                        if do_cleanup && !defer_reviewed_cleanup {
                            if manager.git().resolve_commit(&worktree.branch).as_deref() != Some(source_sha) {
                                do_cleanup = false;
                                pushed_source_note.push_str("\nCleanup deferred: source branch advanced after validation; worker worktree and branch retained.");
                            } else {
                                manager.cleanup_merged_worktree(&mut worktree)?;
                            }
                        }
                        Ok(commit)
                    })
            } else if defer_reviewed_cleanup {
                manager.merge_preserving_worktree(&mut worktree, force, do_cleanup)
            } else {
                manager.merge_and_cleanup(&mut worktree, force, do_cleanup)
            };
            // cas-0f04: fold the stale-checkout notes into the same receipt
            // text. This is a single call rather than an inline loop so the
            // seam is testable: append_stale_checkout_notes is what the
            // operator's receipt is built from.
            append_stale_checkout_notes(&mut reconcile_note, &manager);
            // gate[G-112 merge-admission integrity]: Publication confirmation (not pushed, push not confirmed)
            if let Some((branch, outcome)) = early_target_push.as_ref()
                && !outcome.is_published()
            {
                let (text, receipt) = describe_unpublished_candidate(
                    branch, manager.git().resolve_commit(branch).as_deref(), outcome,
                );
                let mut refused = Self::tool_error(crate::gates::tag("G-112", format!("{ci_prefix}{text}")));
                refused.structured_content = receipt;
                return Ok(refused);
            }
            match merge_result {
                Ok(commit) => commit,
                // cas-4702: the ephemeral-worktree merge lost its
                // compare-and-swap because the target ref moved while Git was
                // running. That is target drift, not a content conflict — it
                // must reach the supervisor as the recoverable TipChanged
                // state, exactly like drift caught before the merge.
                Err(crate::worktree::WorktreeError::Git(
                    crate::worktree::GitError::TargetTipChanged { .. },
                )) => {

                    // gate[G-106 merge-admission integrity]: Concurrent target update preserved during merge
                    return Ok(Self::tool_error(crate::gates::tag("G-106",
                        "TRANSACTIONAL DELIVERY tip_changed: the target ref moved while the \
                         merge was running.\n\nThe merge was computed in an ephemeral worktree \
                         and discarded rather than published over the concurrent update, so no \
                         delivery was recorded and the target still carries the other writer's \
                         commit. Re-review the worker commit against the new target tip, then \
                         retry.",
                    )));
                }
                Err(error) => {

                    let recovery = self.return_conflicted_parked_delivery(
                        scoped_task.as_deref(), &error, &worktree, attempted_target_tip.as_deref(),
                    )?;
                    let mut error = worktree_merge_mcp_error(
                        error,
                        &worktree.branch,
                        &worktree.parent_branch,
                    );
                    error.message = Cow::Owned(format!("{}{recovery}", error.message));
                    return Err(error);
                }
            }
        };

        // Update store — System B worktrees were never registered there, so
        // there's no row to update (and nothing worth persisting: the
        // git-level merge + optional cleanup above already happened).
        if !is_system_b {
            worktree_store.update(&worktree).map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to update worktree: {e}")),
                data: None,
            })?;
        }

        // Always surface the resolved target for System-B merges — the
        // wrong-target-to-trunk defect (cas-0938) was invisible precisely
        // because the tool didn't say which branch it actually used.
        let target_suffix = if is_system_b {
            format!(" [resolved via: {target_reason}]")
        } else {
            String::new()
        };

        reconcile_note.push_str(&pushed_source_note);

        let reviewed_attempt = if let Some(approval) = premerge_approval.as_ref() {
            let landed = manager.git().resolve_commit(&worktree.parent_branch)
                .ok_or_else(|| Self::error(ErrorCode::INVALID_PARAMS, "Reviewed target no longer resolves"))?;
            if early_target_push.is_none() {
                approval.verify_landing(&landed)
                    .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, restore_refused_landing(
                        manager.git(), &worktree.parent_branch, unpublished_merge_base.as_deref(), merge_commit.as_deref(), error,
                    )))?;
                if !local_merge
                    && let Some(message) = unrelated_target_history(
                        &cwd, manager.git(), &worktree.parent_branch, &landed, &approval.candidate.source_sha,
                    )
                {
                    return Err(Self::error(ErrorCode::INVALID_PARAMS, restore_refused_landing(
                        manager.git(), &worktree.parent_branch, unpublished_merge_base.as_deref(),
                        merge_commit.as_deref(), crate::gates::tag("G-110", message),
                    )));
                }
            }
            Some(landed)
        } else { None };
        let (push_branch, push_outcome) = early_target_push.unwrap_or_else(|| {
            let branch = worktree.parent_branch.clone();
            // cas-80a2: LocalMerge lands on its local target ref without
            // pushing to or reconciling against origin. Peer reconciliation
            // would change the reviewed tree; a reviewed PushBranch candidate
            // publishes exactly once and holds its lane on race.
            let outcome = if local_merge {
                crate::worktree::git::TargetPushOutcome::NoRemote
            } else if premerge_approval.is_some() || production_batch_checked {
                manager.git().publish_branch_to_origin(&branch)
            } else {
                manager.git().publish_merge_target_with_retry(&branch)
            };
            (branch, outcome)
        });
        {
            if let crate::worktree::git::TargetPushOutcome::Pushed { sha }
                | crate::worktree::git::TargetPushOutcome::AlreadyCurrent { sha } = &push_outcome {
                // A publication retry may have added a peer reconciliation
                // merge. Every subsequent receipt must name the landed tip.
                merge_commit = Some(sha.clone());
            }
            append_stale_checkout_notes(&mut reconcile_note, &manager);
        }
        let protected_error = protected_default_branch_pr_error(
            &worktree.branch, &push_branch, &push_outcome, task_id,
        );
        record_published_merge(manager.git(), merge_commit.as_deref(), &push_branch, &push_outcome);
        if let crate::worktree::git::TargetPushOutcome::Pushed { sha: landed }
            | crate::worktree::git::TargetPushOutcome::AlreadyCurrent { sha: landed } = &push_outcome
        {
            crate::factory_ci_retry::clean_landed_candidate_ci(&cwd, &worktree.branch, landed);
        }
        if let (Some(approval), Some(landing)) = (premerge_approval.as_ref(), proven_landing.as_ref())
            && landing.proven.batch() && push_outcome.is_published()
        {
            // cas-8ac3: a batch keeps this delivery's reviewed landing below the published head.
            approval.promote_batch_landing(&landing.proven.commit)
                .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error))?;
        }
        if let (Some(approval), Some(attempted)) = (premerge_approval.as_ref(), reviewed_attempt.as_deref()) {
            if let Some(held) = approval.finish_publication(manager.git(), &push_outcome, attempted)
                .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error))?
            {
                let push = protected_error.unwrap_or_else(|| describe_target_push_state(&push_branch, &push_outcome));
                return Ok(Self::tool_error(crate::gates::tag("G-112", format!("{ci_prefix}{push}\n{held}\nSource cleanup was deferred."))));
            }
        }
        if defer_reviewed_cleanup && do_cleanup && source_worktree_live && push_outcome.is_published() {
                let source = crate::worktree::GitOperations::new(worktree.path.clone());
                let expected = premerge_approval.as_ref().map(|approval| approval.candidate.source_sha.as_str())
                    .or(observed_source_tip.as_deref());
                let unchanged = source.current_branch().ok().as_deref() == Some(worktree.branch.as_str())
                    && source.resolve_commit("HEAD").as_deref() == expected
                    && source.classify_dirty_status(&worktree.path).is_ok_and(|dirty| !dirty.is_blocked());
                if unchanged {
                    manager.cleanup_merged_worktree(&mut worktree)
                        .map_err(|error| worktree_merge_mcp_error(error, &worktree.branch, &worktree.parent_branch))?;
                    if !is_system_b { worktree_store.update(&worktree)
                        .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?; }
                } else {
                    do_cleanup = false;
                    reconcile_note.push_str("\nCleanup deferred: source checkout changed or has uncommitted work; worktree and branch retained.");
                }
        }
        if let Some(error) = protected_error {
            let restored = restore_unreviewed_protected_merge(
                manager.git(), &push_branch, unpublished_merge_base.as_deref(),
                merge_commit.as_deref(), observed_source_tip.as_deref(), &push_outcome,
            );
            return Ok(Self::tool_error(crate::gates::tag("G-111", format!("{ci_prefix}{error}\n{restored}"))));
        }
        if defer_reviewed_cleanup && !push_outcome.is_published() {
            do_cleanup = false;
            reconcile_note.push_str("\nCleanup deferred until publication; source worktree and branch retained.");
        }
        if push_outcome.is_published()
            && let Some(fix) = red_hold_fix.as_deref()
        {
            crate::deterministic_red::release_fix(&cas_root, fix);
        }
        let focus_note = if push_outcome.is_published() {
            self.get_agent_id().map(|actor|
                crate::host::host().auto_focus_target(&cas_root, &actor, &worktree.parent_branch)
            ).unwrap_or_default()
        } else {
            String::new()
        };
        if push_outcome.is_published()
            && let Some(tip) = merge_commit.as_deref()
        {
            let actor = self.get_agent_id().unwrap_or_else(|_| "cassy".into());
            if let Err(error) = crate::tools::core::task::lifecycle::parked_conflicts::recheck_target(
                &cas_root, &cwd, &push_branch, tip, &actor,
            ) {
                tracing::warn!(%error, "parked sibling conflict check deferred to daemon scan");
            }
        }
        let push_note = if local_merge {
            format!(
                "\nPush state: local_merge — local {} is authoritative (origin untouched).",
                crate::worktree::GitOperations::visible_git_label(&push_branch),
            )
        } else {
            describe_target_push_state(&push_branch, &push_outcome)
        };
        let trunk_notice = if trunk_fallback {
            // cas-7305: without allow_trunk, a pinned task retarget authorized it.
            let authorization = if allow_trunk { "allow_trunk=true" } else { "the task's explicit retarget to trunk" };
            if push_outcome.is_published() {
                format!(
                    "⚠️ TRUNK PUSH COMPLETE — {authorization} authorized and published this \
                     merge to {push_branch}. This may trigger a production deployment.\n\n"
                )
            } else {
                format!(
                    "⚠️ TRUNK FALLBACK MERGED LOCALLY — {authorization} authorized this merge \
                     to {push_branch}, but it was not published. Inspect Push state before \
                     retrying.\n\n"
                )
            }
        } else {
            String::new()
        };

        // A supervisor can merge a task before its worker submitted a
        // completion receipt. Record the verified Git merge separately from
        // worker proof, so a later scope correction has an immutable delivery
        // fact without inventing a worker receipt or verifier verdict.
        if let Some((task_id, source_branch, target_branch, source_tip, actor)) =
            pending_observation.as_ref()
            && let Some(target_tip) = merge_commit.as_deref()
            && worktree.parent_branch.as_str() == target_branch
            && crate::tools::core::task::lifecycle::close_ops::git_commit_is_ancestor(
                &cwd, source_tip, target_tip,
            )
        {
            cas_store::record_observed_delivery_merge(
                &cas_root,
                task_id,
                source_branch,
                target_branch,
                source_tip,
                target_tip,
                actor,
            )
            .map_err(|error| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(delivery_observation_failure_message(
                    &worktree.id,
                    task_id,
                    error,
                )),
                data: None,
            })?;
        }
        if let (Some(landing), Some(target_tip), Ok(actor)) =
            (proven_landing.as_ref(), merge_commit.as_deref(), self.get_agent_id())
        {
            landing.observe_others(&cas_root, &cwd, &worktree.parent_branch, target_tip, &actor)
                .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, format!("The merge completed, but {error}.")))?;
        }

        let epic_id = worktree.epic_id.clone().or_else(|| {
            let task_store = self.open_task_store().ok()?;
            if let Some(task_id) = task_id {
                let task = task_store.get(task_id).ok()?;
                if task.task_type == cas_types::TaskType::Epic {
                    return Some(task.id);
                }
                return task_store
                    .get_parent_epic(task_id)
                    .ok()?
                    .map(|epic| epic.id);
            }
            task_store
                .list(None)
                .ok()?
                .into_iter()
                .find(|task| {
                    task.task_type == cas_types::TaskType::Epic
                        && task.branch.as_deref() == Some(worktree.parent_branch.as_str())
                })
                .map(|task| task.id)
        });
        let epic_id = epic_id.as_deref().unwrap_or("none");
        let event_task_id = task_id.unwrap_or("none");
        let target_tip = merge_commit.as_deref().unwrap_or("none");
        let _ = crate::config::operator_policy::append_factory_session_event(
            &self.cas_root,
            "worktree_merged",
            &[
                ("worktree_id", &worktree.id),
                ("epic_id", epic_id),
                ("task_id", event_task_id),
                ("branch", &worktree.branch),
                ("target_branch", &worktree.parent_branch),
                ("commit", merge_commit.as_deref().unwrap_or("none")),
                ("target_tip", target_tip),
                ("cleanup", if do_cleanup { "true" } else { "false" }),
            ],
        );

        // Before the close below, which reads this row to tell a tool merge from
        // a hand merge.
        if let Some(merge_sha) = merge_commit.as_deref() {
            crate::quality_ledger::check_run(&self.cas_root, crate::quality_ledger::Check {
                natural_key: format!("merge_gate|{}|{merge_sha}|merged", worktree.branch),
                check_id: crate::quality_ledger::MERGE_GATE_CHECK,
                stage: cas_store::CheckStage::Lane,
                outcome: cas_store::CheckOutcome::Pass,
                task_id,
                sha: Some(merge_sha),
                minutes: None,
                link: None,
                actor: None,
            });
            if let Some(task) = scoped_task.as_deref() {
                crate::quality_ledger::rendered_merged(&self.cas_root, &cwd, task, &worktree.parent_branch, merge_sha);
            }
        }

        // Publication, target reconciliation and landing evidence are complete.
        // Keep the delivery owner and recovery intent through the ordinary close.
        drop(delivery_target_lock);
        post_merge_test_delay().await;

        // Cassy closes a parked delivery after publication, including when
        // CI was advisory. The ordinary close
        // keeps every gate and dispatches a verdict still owed.
        let auto_close_expected = push_outcome.is_published();
        let ci_admission = if matches!(branch_ci_state, BranchCiState::Green { .. }) {
            cas_types::MergeCiAdmission::Green
        } else {
            cas_types::MergeCiAdmission::Advisory
        };
        let mut close_gate_held = false;
        let push_note = match (task_id, merge_commit.as_deref()) {
            (Some(task_id), Some(merge_sha))
                if push_outcome.is_published() => {
                // Close the published delivery using its existing park receipt.
                if let Some(head) = fast_lane_head.as_deref()
                    && ci_admission == cas_types::MergeCiAdmission::Green
                {
                    let now = chrono::Utc::now();
                    let note = format!("[{}] {}", now.format("%Y-%m-%d %H:%M"),
                        crate::fast_lane::merge_note(head, merge_sha, now));
                    if let Err(error) = self.open_task_store()
                        .map_err(|error| format!("{error:?}"))
                        .and_then(|store| store.append_trusted_note(task_id, &note).map_err(|error| error.to_string()))
                    {
                        tracing::warn!(%task_id, %error, "fast-lane merge record not saved; the close takes the normal QA path");
                    }
                }
                let lane = observed_source_tip.as_deref().map(|tip| {
                    crate::tools::core::task::lifecycle::merge_close::MergedLane {
                        repo: &cwd,
                        branch: &worktree.branch,
                        tip,
                    }
                });
                let outcome = crate::async_runtime::heap_future(|| {
                    self.close_after_published_merge(task_id, merge_sha, ci_admission, lane)
                })
                .await;
                crate::tools::service::mutation_receipt::merge_followup(&outcome.followup(task_id));
                close_gate_held = matches!(outcome,
                    crate::tools::core::task::lifecycle::merge_close::CassyMergeClose::Held(_));
                format!("{push_note}\nCI admission: {}\n{}", ci_admission.label(), outcome.receipt(task_id))
            }
            _ => push_note,
        };

        if let Some((task_id, source_branch, target_branch, source_tip, _)) =
            pending_observation.as_ref()
        {
            // Published merges retain recovery intent until close or dispatch.
            let followup_complete = if auto_close_expected {
                let task_closed = self
                    .open_task_store()
                    .ok()
                    .and_then(|store| store.get(task_id).ok())
                    .is_some_and(|task| task.status == cas_types::TaskStatus::Closed);
                let dispatch_pending = cas_store::get_latest_verification_dispatch(&cas_root, task_id)
                    .ok()
                    .flatten()
                    .is_some_and(|dispatch| {
                        matches!(
                            dispatch.state,
                            cas_types::VerificationDispatchState::Pending
                                | cas_types::VerificationDispatchState::Claimed
                        )
                    });
                task_closed || dispatch_pending
            } else {
                true
            };
            if followup_complete {
                cas_store::clear_pending_observed_delivery_merge(
                    &cas_root,
                    task_id,
                    source_branch,
                    target_branch,
                    source_tip,
                )
                .map_err(|error| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(delivery_observation_failure_message(
                        &worktree.id,
                        task_id,
                        error,
                    )),
                    data: None,
                })?;
            }
        }


        // Promote entries if configured.
        let promoted = if wt_config.promote_entries_on_merge {
            self.promote_branch_entries(&worktree.branch).unwrap_or(0)
        } else {
            0
        };
        let cleanup_note = worktree_merge_cleanup_note(do_cleanup);
        let mut detail = format!(
            "{ci_prefix}{trunk_notice}{ci_policy_notice}Merged worktree {} to {}.{} Commit: {}{}{}{}",
            worktree.id,
            worktree.parent_branch,
            target_suffix,
            merge_commit.as_deref().unwrap_or("none"),
            cleanup_note,
            reconcile_note,
            push_note
        );
        if promoted > 0 {
            detail.push_str(&format!("\nPromoted {promoted} entries from branch scope."));
        }
        detail.push_str(&crown_note);
        let status = task_id.and_then(|id| {
            self.open_task_store()
                .ok()?
                .get(id)
                .ok()
                .map(|task| task.status)
        });
        let next = match (task_id, status) {
            (_, Some(cas_types::TaskStatus::Closed)) | (None, _) => "none".to_string(),
            (Some(id), Some(status)) => format!("review task {id} (status {status})"),
            (Some(id), None) => format!("inspect task {id}"),
        };
        let ci_sha = match &branch_ci_state {
            BranchCiState::Green { sha, .. } | BranchCiState::Red { sha, .. }
            | BranchCiState::Pending { sha, .. } | BranchCiState::CodePending { sha, .. }
            | BranchCiState::NoChecks { sha, .. } | BranchCiState::GhFailure { sha, .. }
            | BranchCiState::Unknown { sha, .. } | BranchCiState::UnvalidatedCode { sha, .. }
            | BranchCiState::CodeValidationUnconfirmed { sha, .. }
            | BranchCiState::MissingCommit { sha, .. } => sha,
        };
        let summary = format!(
            "Merged worktree {} to {}{}; commit {}; CI {}; push {}; next: {next}.\n{}\nCI SHA: {ci_sha}{crown_note}",
            worktree.id,
            worktree.parent_branch,
            target_suffix,
            merge_commit.as_deref().unwrap_or("none"),
            ci_admission.label(),
            if push_outcome.is_published() { "published" } else { "not published" },
            ci_policy_notice.trim(),
        );
        // Policy and the bound CI SHA belong in routine receipts. Overrides,
        // unfinished worker deliveries and publication/close failures retain
        // their complete actionable diagnostics.
        if let Some(task_id) = task_id
            && trunk_notice.is_empty()
            && unparked_notice.is_empty()
            && push_outcome.is_published()
            && !close_gate_held
            && let Ok(compact) = crate::tools::core::task::lifecycle::close_ops::gate_text::compact_receipt(
                &cas_root,
                config.factory().artifacts_root.as_deref(),
                task_id,
                "merge",
                &summary,
                &detail,
            )
        {
            detail = compact;
        }
        if let Some(notice) = crate::ci_waste::merge_batching_notice(
            &cwd,
            &worktree.parent_branch,
            branch_ci_lookup.repo.as_deref(),
        ) {
            detail.push('\n');
            detail.push_str(&notice);
        }
        if dirty_override { detail = crate::gates::override_tag("G-138", detail); }
        if trunk_fallback { detail = crate::gates::override_tag("G-140", detail); }
        detail.push_str(&focus_note);
        let mut result = Self::success(detail);
        if let Some(takeover) = crown_takeover {
            result.structured_content = Some(serde_json::json!({ "crown_takeover": takeover }));
        }
        Ok(result)
    }

    /// The queued delivery conflicts with `target_tip`: return it to its
    /// worker and refuse the merge with the conflicting paths.
    fn queued_delivery_conflict(
        &self,
        task: Option<&cas_types::Task>,
        worktree: &cas_types::Worktree,
        target_tip: &str,
        paths: Vec<String>,
    ) -> Result<McpError, McpError> {
        let error = crate::worktree::WorktreeError::Git(
            crate::worktree::GitError::MergeConflictPaths(paths),
        );
        let recovery = self.return_conflicted_parked_delivery(
            task,
            &error,
            worktree,
            Some(target_tip),
        )?;
        if let Some(task) = task
            && let Ok(Some(dispatch)) =
                cas_store::get_latest_verification_dispatch(&self.cas_root, &task.id)
        {
            super::super::premerge_verification::notify_if_retired(self, &dispatch.id);
        }
        let mut error = worktree_merge_mcp_error(error, &worktree.branch, &worktree.parent_branch);
        // gate[G-103 merge-admission integrity]: Queued delivery conflict preflight
        error.message = Cow::Owned(crate::gates::tag(
            "G-103",
            format!("{}{recovery}", error.message),
        ));
        Ok(error)
    }
}

/// The paths `source` conflicts on when merged into `target_tip`; `None` when
/// it merges cleanly or the preflight could not tell.
fn delivery_conflicts(
    git: &crate::worktree::GitOperations,
    target_tip: &str,
    source: &str,
) -> Option<Vec<String>> {
    git.preflight_merge_conflicts(target_tip, source)
        .ok()
        .filter(|paths| !paths.is_empty())
}
