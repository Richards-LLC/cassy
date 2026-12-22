//! `worktree_merge` entry points and merge-source resolution: which branch a
//! merge request names and whether its delivery may merge now.

use super::*;

impl CasCore {
    /// Resolve worker ownership synchronously so candidate Task values do not
    /// enlarge the async merge future or its transactional callers' stacks.
    pub fn parked_delivery_for_worker(&self, id: &str) -> Result<(Box<cas_types::Task>, String), McpError> {
        let agents = self.open_agent_store()?;
        let token = id.strip_prefix("factory/").unwrap_or(id);
        let worker = agents.get(token).ok().map(|agent| agent.name)
            .unwrap_or_else(|| token.to_string());
        let mut parked = Vec::new();
        for task in self.open_task_store()?.list(Some(cas_types::TaskStatus::AwaitingMerge))
            .map_err(|error| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Cannot resolve parked merge tasks: {error}")),
                data: None,
            })?
        {
            match authorize_explicit_task_for_system_b_worker(&task, &worker, agents.as_ref()) {
                Ok(()) => parked.push(task),
                Err(error) if error.code == ErrorCode::INTERNAL_ERROR => return Err(error),
                Err(_) => {}
            }
        }
        if parked.len() != 1 {
            let mut ids = parked.iter().map(|task| task.id.as_str()).collect::<Vec<_>>();
            ids.sort_unstable();
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(format!(
                    "AMBIGUOUS PARKED DELIVERY: worker {worker} has {} parked tasks ({}). Supply task_id=<task> and its recorded delivery branch. No merge was attempted.",
                    parked.len(), if ids.is_empty() { "none".into() } else { ids.join(", ") },
                )),
                data: None,
            });
        }
        let task = parked.pop().expect("one parked task");
        if task.deliverables.parked_branch.as_deref().is_none_or(|branch| branch.trim().is_empty())
        {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(format!(
                    "PARKED DELIVERY INCOMPLETE: task {} needs its recorded branch and branch_tip. Re-park the delivery or supply task_id explicitly. No merge was attempted.", task.id,
                )),
                data: None,
            });
        }
        Ok((Box::new(task), worker))
    }

    fn recorded_task_merge_source(task: &cas_types::Task, branch: &str) -> bool {
        task.deliverables.factory_branch_start.as_ref().is_some_and(|start| start.branch == branch)
    }



    pub fn started_task_merge_source(
        &self,
        repo: &Path,
        task: Option<&cas_types::Task>,
        id: &str,
    ) -> Result<Option<StartedMergeSource>, McpError> {
        let Some(task) = task.filter(|task| {
            task.task_type != cas_types::TaskType::Epic
                && matches!(
                    task.status,
                    cas_types::TaskStatus::Open
                        | cas_types::TaskStatus::InProgress
                        | cas_types::TaskStatus::Blocked
                )
        }) else {
            return Ok(None);
        };
        let Some(target) = task.deliverables.work_target.as_ref() else {
            return Ok(None);
        };
        let Some(source) = crate::tools::core::task::lifecycle::close_ops::task_delivery_branch(repo, task) else {
            return Ok(None);
        };
        let branch = source.strip_prefix("origin/").unwrap_or(&source);
        let refuse = |reason: String| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!(
                "DELIVERY BRANCH UNRESOLVED: task {} source {branch} cannot be validated: {reason}. No merge was attempted.",
                task.id,
            )),
            data: None,
        };
        let Some(identity) = task.assignee.as_deref() else { return Ok(None); };
        let agents = self.open_agent_store()?;
        let worker =
            crate::tools::core::task::resolve_agent_identity(agents.as_ref(), identity);
        let peer_machine = worker.as_ref().and_then(|agent| agent.machine_id.clone()).filter(|machine| {
            !machine.trim().is_empty() && *machine != cas_types::Agent::get_or_generate_machine_id()
        });
        let worker_known = worker.is_some();
        let assignee = worker
            .map(|agent| agent.name)
            .unwrap_or_else(|| identity.strip_prefix("factory/").unwrap_or(identity).to_string());
        authorize_explicit_task_for_system_b_worker(task, &assignee, agents.as_ref())?;
        let requested = id.strip_prefix("origin/").unwrap_or(id);
        if requested != branch && !worker_name_token_matches(requested, &assignee) {
            return Err(refuse(format!(
                "requested source {id} conflicts with the approved branch"
            )));
        }
        // cas-6b42: this store still shows the task active, so a delivery the
        // worker parked on another machine has not synced here. Never merge
        // it; name the next action instead.
        let not_parked_here = |next: String| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!(
                "DELIVERY NOT PARKED HERE: task {} is {:?} in this store; {next}. If it is already parked there, run `cas cloud sync`, then retry; if the task is still {:?} after the sync, `cas cloud conflicts` lists the peer row this store refused. No merge was attempted.",
                task.id, task.status, task.status,
            )),
            data: None,
        };
        if let Some(machine) = peer_machine {
            return Err(not_parked_here(format!("merge on {machine} (peer {assignee})")));
        }
        let git = crate::worktree::GitOperations::new(repo.to_path_buf());
        let Some(mut tip) = git.resolve_commit(&format!("refs/heads/{branch}")) else {
            return Err(if !worker_known {
                not_parked_here("no branch for it here yet".into())
            } else {
                refuse("the approved local branch is missing".into())
            });
        };
        // One ls-remote answers both the containment and the conflict check.
        let origin_tip = if task.delivery_mode != cas_types::DeliveryMode::LocalMerge
            && git.has_origin_remote()
        {
            Some(requested_merge_source_tip(repo, branch, true)?)
        } else {
            None
        };
        // GH #2103: a local ref left by an earlier merge attempt that is an
        // ancestor of the live origin tip is stale, not a conflicting approved
        // tip. Follow origin; a local ref with its own commits still refuses.
        // Fetch only for a commit this checkout lacks, so a refusal over
        // already-known objects leaves every ref untouched.
        if let Some(Some(live)) = origin_tip.as_ref()
            && *live != tip
            && (git.resolve_commit(live).is_some() || git.fetch_branch(branch).is_ok())
            && git.is_ancestor(&tip, live)
            && git.advance_local_branch(branch, &tip, live).is_ok()
        {
            tip = live.clone();
        }
        // cas-06f53: the pre-merge path merged the delivery and moved the local
        // branch to the target. Local and origin tips then differ, but nothing
        // is unresolved: both are already in a target tip. The branches decide
        // this; the request-changes path may have declined the task's anchor.
        let pushed = origin_tip.as_ref().and_then(|tip| tip.as_deref());
        let mut delivered = vec![tip.as_str()];
        delivered.extend(pushed);
        // A branch still at its start base delivered nothing: never "merged".
        // A reused lane's earlier merged work is another task's delivery, so
        // the delivered tip must also carry this task's own commit.
        let delivered_tip = delivered.iter().copied().find(|delivered| {
            task.deliverables.factory_branch_start.as_ref()
                .is_none_or(|start| *delivered != start.base_sha)
        });
        let task_claims = crate::tools::core::task::lifecycle::close_ops::task_attribution::branch_task_claims;
        let identity = crate::tools::core::task::lifecycle::close_ops::task_commit_identity(task, None);
        if let Some(delivered_tip) = delivered_tip
            && task_claims(repo, delivered_tip, &identity).is_some_and(|(own, _)| own.is_some())
            && let Some(target_tip) =
                git.target_tip_containing(&target.target_branch, &delivered)
        {
            return Ok(Some(StartedMergeSource::AlreadyMerged {
                branch: branch.to_string(),
                tip: delivered_tip.to_string(),
                target: target.target_branch.clone(),
                target_tip,
            }));
        }
        if origin_tip.is_some_and(|origin| origin.as_deref() != Some(tip.as_str())) {
            return Err(refuse(
                "the approved local and live origin tips conflict or the pushed ref is missing"
                    .into(),
            ));
        }
        Ok(Some(StartedMergeSource::Merge(RemoteMergeSource {
            assignee,
            branch: branch.to_string(),
            anchor: tip,
            parked_recovery: false,
        })))
    }

    pub fn task_merge_source(
        &self,
        manager: &crate::worktree::WorktreeManager,
        task: Option<&cas_types::Task>,
        id: &str,
    ) -> Result<Option<RemoteMergeSource>, McpError> {
        let Some(task) = task.filter(|task| task.status == cas_types::TaskStatus::AwaitingMerge) else {
            return Ok(None);
        };
        let git = manager.git();
        let repo = manager.repo_root();
        let requested = id.strip_prefix("origin/").unwrap_or(id);
        let agents = self.open_agent_store()?;
        let identity = task.assignee.clone().or_else(|| {
            agents.get_lease(&task.id).ok().flatten()
                .filter(|lease| lease.is_valid()).map(|lease| lease.agent_id)
        });
        let assignee = identity.map(|identity| {
            agents.get(&identity).ok().map(|agent| agent.name)
                .unwrap_or_else(|| identity.strip_prefix("factory/").unwrap_or(&identity).to_string())
        });
        if let Some((branch, anchor)) = recorded_pushed_source(task)
            && (requested == branch || id == anchor)
            && parked_recovery_allowed(task, agents.as_ref())?
        {
            let worker = assignee.clone()
                .unwrap_or_else(|| system_b_merge_source(branch, Some(&task.id)).0);
            if !is_git_worktree(&manager.worktree_path_for_worker(&worker)) {
                return Ok(Some(RemoteMergeSource {
                    assignee: worker,
                    branch: branch.into(),
                    anchor: anchor.into(),
                    parked_recovery: true,
                }));
            }
        }
        let Some(assignee) = assignee else { return Ok(None); };
        authorize_explicit_task_for_system_b_worker(task, &assignee, agents.as_ref())?;
        // A failed origin read is unknown, not a missing tip (G-59 would misreport it).
        let anchor = task.deliverables.parked_branch.as_deref()
            .map(|branch| requested_merge_source_tip(repo, branch, task.delivery_mode != cas_types::DeliveryMode::LocalMerge))
            .transpose()?.flatten();
        let anchor = anchor.as_deref().unwrap_or_default();
        if requested != anchor && !identity_belongs_to_worker(requested, &assignee, agents.as_ref())
            && !task_delivery_branch_matches(requested, &assignee, &task.id)
            && !Self::recorded_task_merge_source(task, requested)
        {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(format!(
                    "worktree_merge authorization failed: source {id} does not belong to worker {assignee} and task {}. No merge was attempted. For a recorded legacy name, use task action=request_changes, restore its anchor on the assigned worker's owned task branch, then task action=rebind_branch with supervisor approval.", task.id,
                )),
                data: None,
            });
        }
        let local_merge = task.delivery_mode == cas_types::DeliveryMode::LocalMerge;
        let recorded = task.deliverables.parked_branch.as_deref().filter(|b| !b.trim().is_empty());
        if let Some(branch) = recorded {
            if !task_delivery_branch_matches(branch, &assignee, &task.id)
                && !Self::recorded_task_merge_source(task, branch)
            {
                return Err(McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(format!(
                        "worktree_merge authorization failed: recorded source {branch} does not belong to worker {assignee} and task {}. Use task action=request_changes, restore its anchor on the assigned worker's owned task branch, then task action=rebind_branch with supervisor approval.", task.id,
                    )),
                    data: None,
                });
            }
            if git.resolve_commit(&format!("refs/heads/{branch}")).is_some()
                || (!local_merge && !anchor.is_empty())
            {
                return Ok(Some(RemoteMergeSource {
                    assignee, branch: branch.into(),
                    anchor: if local_merge {
                        git.resolve_commit(&format!("refs/heads/{branch}")).unwrap_or_default()
                    } else { anchor.to_string() },
                    parked_recovery: false,
                }));
            }
        }
        let mut branches = merge_source_refs(repo, &["for-each-ref", "--format=%(refname)", "refs/heads/factory/"])?;
        if !local_merge && git.has_origin_remote() {
            branches.extend(merge_source_refs(repo, &[
                "ls-remote", "--heads", "origin", &format!("refs/heads/factory/{assignee}*"),
            ])?);
        }
        branches.retain(|branch| task_delivery_branch_matches(branch, &assignee, &task.id));
        branches.sort();
        branches.dedup();
        let bare = format!("factory/{assignee}");
        if recorded.is_some() {
            branches.retain(|branch| branch != &bare);
            if branches.is_empty() {
                return Err(Self::error(ErrorCode::INVALID_PARAMS, crate::gates::tag("G-59",
                    format!("Delivery branch {} is absent locally and on origin; no task branch was found. No merge was attempted.", recorded.unwrap()))));
            }
        }
        if branches.iter().any(|branch| branch != &bare) {
            branches.retain(|branch| branch != &bare);
        }
        if branches.len() != 1 {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(format!(
                    "AMBIGUOUS DELIVERY SOURCE: task {} has {} candidates: {}. Record the intended branch and anchor, then retry. No merge was attempted.",
                    task.id, branches.len(), if branches.is_empty() { "none".into() } else { branches.join(", ") },
                )),
                data: None,
            });
        }
        let branch = branches.pop().expect("one source");
        let anchor = requested_merge_source_tip(repo, &branch, !local_merge)?.unwrap_or_default();
        Ok(Some(RemoteMergeSource { assignee, branch, anchor, parked_recovery: false }))
    }

    /// Recover a retired delivery through task and supervisor authority.
    /// Local deliveries use their local ref; pushed branches are materialized
    /// for the existing CI gates without overwriting divergent local refs.
    pub fn prepare_remote_merge_source(
        &self,
        manager: &crate::worktree::WorktreeManager,
        task: Option<&cas_types::Task>,
        id: &str,
        cleanup: Option<bool>,
        selected: Option<&RemoteMergeSource>,
    ) -> Result<Option<RemoteMergeSource>, McpError> {
        let Some(task) = task.filter(|task| task.status == cas_types::TaskStatus::AwaitingMerge) else {
            return Ok(None);
        };
        let Some(selected) = selected else { return Ok(None); };
        let branch = selected.branch.as_str();
        let recorded_anchor = selected.anchor.as_str();
        let assignee = selected.assignee.clone();
        // Live local workers retain their existing merge/dirty-tree policy.
        let source_worktree_live = is_git_worktree(&manager.worktree_path_for_worker(&assignee));
        if (selected.parked_recovery || id != recorded_anchor) && source_worktree_live {
            return Ok(None);
        }
        let pushed_without_checkout = task.delivery_mode == cas_types::DeliveryMode::PushBranch
            && !source_worktree_live
            && !recorded_anchor.is_empty();
        if task.deliverables.work_target.is_none() && !pushed_without_checkout {
            return Ok(None);
        }
        let refuse = |detail: String| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!(
                "REMOTE DELIVERY REFUSED: {detail}. No merge was attempted."
            )),
            data: None,
        };
        if cleanup == Some(true) {
            return Err(refuse(
                "a remote-only delivery has no local worker checkout to clean; use cleanup=false"
                    .into(),
            ));
        }
        let agents = self.open_agent_store()?;
        let caller = self
            .get_agent_id()
            .ok()
            .and_then(|id| agents.get(&id).ok())
            .ok_or_else(|| refuse("an authenticated registered supervisor is required".into()))?;
        derive_delivery_supervisor_authority(&caller).map_err(|reason| {
            refuse(format!(
                "registered supervisor authority required: {reason}"
            ))
        })?;
        let parked_anchor = if let Some((parked_branch, anchor)) = recorded_pushed_source(task)
            && !source_worktree_live
            && parked_recovery_allowed(task, agents.as_ref())?
        {
            if branch != parked_branch {
                return Err(refuse(crate::gates::tag("G-59", format!(
                    "task {} parked {parked_branch} rather than {branch}", task.id,
                ))));
            }
            Some(anchor)
        } else if selected.parked_recovery {
            return Err(refuse(crate::gates::tag("G-59", format!(
                "the parked delivery for task {} changed during merge preparation", task.id,
            ))));
        } else {
            authorize_explicit_task_for_system_b_worker(task, &assignee, agents.as_ref())?;
            None
        };
        let git = manager.git();
        if task.delivery_mode == cas_types::DeliveryMode::LocalMerge {
            if git.resolve_commit(&format!("refs/heads/{branch}")).is_none() {
                return Err(refuse(format!("local delivery branch {branch} is missing")));
            }
            // The ordinary parked-source guard validates this local ref and
            // anchor before the merge; recovery grants no merge verdict.
            return Ok(Some(RemoteMergeSource {
                assignee,
                branch: branch.into(),
                anchor: recorded_anchor.into(),
                parked_recovery: false,
            }));
        }
        let pushed_ref = format!("refs/remotes/origin/{branch}");
        git.fetch_branch(&format!("+refs/heads/{branch}:{pushed_ref}"))
            .map_err(|error| refuse(format!("cannot fetch recorded origin/{branch}: {error}")))?;
        let anchor = git.resolve_commit(&pushed_ref)
            .ok_or_else(|| refuse(format!("origin/{branch} did not resolve after fetch")))?;
        if let Some(parked_anchor) = parked_anchor && anchor != parked_anchor {
            return Err(refuse(crate::gates::tag("G-59", format!(
                "origin/{branch} is at {anchor}, but task {} parked at {parked_anchor}", task.id,
            ))));
        }
        let local_ref = format!("refs/heads/{branch}");
        let mut worker_moved_on = false;
        match git.resolve_commit(&local_ref) {
            Some(local) if local != anchor && git.is_ancestor(&local, &anchor) => {
                git.advance_local_branch(branch, &local, &anchor)
                    .map_err(|error| refuse(format!("cannot update local {branch}: {error}")))?;
            }
            Some(local) if local != anchor && source_worktree_live => worker_moved_on = true,
            Some(local) if local != anchor => {
                return Err(refuse(format!(
                    "local {branch} disagrees with origin and the recorded anchor; reconcile the refs explicitly"
                )));
            }
            None => {
                git.create_branch_from(branch, &anchor).map_err(|error| {
                    refuse(format!(
                        "cannot bind local {branch} to its pushed anchor: {error}"
                    ))
                })?;
            }
            _ => {}
        }
        if !worker_moved_on && git.resolve_commit(&local_ref).as_deref() != Some(anchor.as_str()) {
            return Err(refuse(format!(
                "local {branch} moved while resolving the pushed delivery"
            )));
        }
        Ok(Some(RemoteMergeSource {
            assignee,
            branch: branch.into(),
            anchor,
            parked_recovery: parked_anchor.is_some(),
        }))
    }
    /// Return a genuinely conflicted parked delivery through the same proof
    /// invalidation and assignee-preserving transition as request_changes.
    pub(super) fn return_conflicted_parked_delivery(
        &self,
        task: Option<&cas_types::Task>,
        error: &crate::worktree::WorktreeError,
        worktree: &cas_types::Worktree,
        target_tip: Option<&str>,
    ) -> Result<String, McpError> {
        use crate::worktree::{GitError, WorktreeError};
        let paths = match error {
            WorktreeError::Git(GitError::MergeConflictPaths(paths)) => paths.clone(),
            WorktreeError::Git(GitError::MergeConflict) => vec!["not reported by Git".into()],
            _ => return Ok(String::new()),
        };
        let Some(task) = task.filter(|task| task.status == cas_types::TaskStatus::AwaitingMerge)
        else { return Ok(String::new()); };
        let Some(target_tip) = target_tip else { return Ok(String::new()); };
        let actor = self.get_agent_id().unwrap_or_else(|_| "cassy".into());
        match crate::tools::core::task::lifecycle::parked_conflicts::return_to_worker(
            &self.cas_root, task, &worktree.parent_branch, target_tip, &paths, &actor,
        ) {
            Ok(detail) => Ok(format!("\n{detail}")),
            Err(error) => {
                if let Some(hold) = error.downcast_ref::<McpError>()
                    .filter(|hold| crate::tools::core::task::repeat_review::is_repair_hold(hold))
                {
                    return Err(hold.clone());
                }
                Ok(format!("\nCassy could not return task {} to its worker ({error}); run task action=request_changes id={}.", task.id, task.id))
            }
        }
    }

    // gate[G-95 merge-admission as-of]: Unanswered peer ask
    pub(in crate::tools::core::workflow) fn peer_ask_merge_refusal(&self, task_id: Option<&str>, pr: Option<u64>, accepted_override_codes: &mut Vec<&'static str>) -> Option<String> {
        let caller = self.get_agent_id().ok()?;
        let agent = self.open_agent_store().ok().and_then(|store| store.get(&caller).ok());
        crate::peer_ask_gate::merge_refusal_with_overrides(
            &self.cas_root,
            &caller,
            agent.as_ref().map(|agent| agent.name.as_str()).unwrap_or(caller.as_str()),
            agent.as_ref().and_then(|agent| agent.factory_session.as_deref()),
            &crate::peer_ask_gate::MergeSubject {
                task_id: task_id.map(str::to_string), pr, ..Default::default()
            },
            accepted_override_codes,
        )
        .map(|refusal| crate::gates::tag("G-95", refusal))
    }

    /// Merge worktree back to parent
    ///
    /// Resolves `id` against System A first (the `WorktreeStore`-tracked,
    /// `worktrees.enabled`-gated worktrees created by `worktree_create`).
    /// When that lookup misses, falls back to System B — the
    /// `spawn_workers isolate=true` convention (branch `factory/<assignee>`,
    /// path resolved via `WorktreeManager::worktree_path_for_worker` so a
    /// customized `worktrees.base_path` still resolves correctly), which is
    /// never registered in the store and doesn't check `worktrees.enabled`
    /// at all (cas-1d11). Without this fallback, spawn happily created
    /// isolated worktrees while the only supervisor-callable merge action
    /// refused every one of them — forcing a manual `git worktree add` +
    /// merge + push that bypassed factory tracking/lease/cleanup entirely.
    ///
    /// A System-B merge target is resolved via `task_id`, then the assignee's
    /// current task binding (cas-0938 + cas-0b32 + cas-b86e). Session epic
    /// focus is never merge authority. Never silently defaults a factory
    /// worker merge to trunk — trunk requires explicit `allow_trunk=true`
    /// (independent of `force`, which only bypasses dirty worktree protection).
    /// The resolved task/target is always surfaced.
    /// Remote-only deliveries require an explicit task with a parked branch
    /// and exact anchor; a task with no WorkTarget still needs `allow_trunk`
    /// for its trunk destination. A registered supervisor may name that
    /// pushed branch or its full SHA; the normal CI and receipt path remains
    /// in force, without registering the peer worker or cleaning its checkout.
    ///
    /// `cleanup` (cas-369f) is independent of `force`:
    /// - `force` only allows merging a dirty worktree
    /// - `cleanup=true` removes the worktree + deletes the branch after merge
    /// - System-B default is **preserve** (mid-session merges leave the
    ///   worker cwd intact); System-A uses `worktrees.cleanup_on_close`
    pub async fn worktree_merge(
        &self,
        id: &str,
        force: bool,
        task_id: Option<&str>,
        allow_trunk: bool,
        cleanup: Option<bool>,
        supervisor_override: bool,
        reason: Option<&str>,
    ) -> Result<CallToolResult, McpError> {
        let override_reason = reason.filter(|_| supervisor_override);
        crate::async_runtime::heap_future(|| {
            self.worktree_merge_checked(id, force, task_id, allow_trunk, cleanup, None, override_reason, false)
        })
        .await
    }

    /// `gate_released`: the daemon saw the run that queued this target's
    /// merges finish, so its whole batch lands in this pass.
    pub async fn worktree_merge_checked(
        &self,
        id: &str,
        force: bool,
        task_id: Option<&str>,
        allow_trunk: bool,
        cleanup: Option<bool>,
        expected_delivery: Option<&crate::factory_ci_retry::Retry>,
        override_reason: Option<&str>,
        gate_released: bool,
    ) -> Result<CallToolResult, McpError> {
        crate::async_runtime::heap_future(|| self.worktree_merge_admitted(
            id, force, task_id, allow_trunk, cleanup, expected_delivery, override_reason, gate_released,
        )).await
    }

    // gate-audit[force]: bypass G-138 Consents to dirty source worktree handling; shared-target residue is still refused.
    async fn worktree_merge_admitted(
        &self,
        id: &str,
        force: bool,
        task_id: Option<&str>,
        allow_trunk: bool,
        cleanup: Option<bool>,
        expected_delivery: Option<&crate::factory_ci_retry::Retry>,
        override_reason: Option<&str>,
        gate_released: bool,
    ) -> Result<CallToolResult, McpError> {
        let mut accepted_override_codes = Vec::new();
        let mut refresh_task = None;
        let mut result = crate::async_runtime::heap_future(|| self.worktree_merge_attempt(
            id, force, task_id, allow_trunk, cleanup, expected_delivery,
            override_reason, gate_released, &mut accepted_override_codes, &mut refresh_task,
        )).await;
        // cas-e4d3: the approval failed its re-check under the target lock,
        // typically because the target moved while this merge waited. The
        // attempt released the lock; exactly one more decides afresh.
        if result.as_ref().err().and_then(|refusal| refusal.data.as_ref())
            .is_some_and(|data| data["reason"] == super::merge_attempt::APPROVAL_CHANGED_UNDER_LOCK)
        {
            accepted_override_codes.clear();
            refresh_task = None;
            result = crate::async_runtime::heap_future(|| self.worktree_merge_attempt(
                id, force, task_id, allow_trunk, cleanup, expected_delivery,
                override_reason, gate_released, &mut accepted_override_codes, &mut refresh_task,
            )).await;
        }
        let mut result = match (result, refresh_task) {
            (Ok(result), _) => result,
            (Err(refusal), Some(task_id)) if self.peer_merge_task(&task_id) => {
                let pulled = self.pull_peer_merge_task(&task_id);
                let local_status = self.open_task_store().ok()
                    .and_then(|tasks| tasks.get(&task_id).ok())
                    .map(|task| task.status);
                let rechecked = if local_status == Some(cas_types::TaskStatus::AwaitingMerge) {
                    accepted_override_codes.clear();
                    let mut unused_refresh = None;
                    crate::async_runtime::heap_future(|| self.worktree_merge_attempt(
                        id, force, Some(&task_id), allow_trunk, cleanup, expected_delivery,
                        override_reason, gate_released, &mut accepted_override_codes, &mut unused_refresh,
                    )).await
                } else {
                    Err(refusal)
                };
                rechecked.map_err(|mut refusal| {
                    if crate::gates::codes_in(&refusal.message).contains(&"G-102") {
                        let detail = match &pulled {
                            Ok(Some(status)) => format!("Cloud reports {status}"),
                            Ok(None) => "Cloud has no task in this project scope".into(),
                            Err(error) => format!("Cloud task pull failed ({error})"),
                        };
                        let local = local_status.map_or_else(|| "unavailable".into(), |status| status.to_string());
                        refusal.message.to_mut().push_str(&format!(". {detail}. Local task state is {local}."));
                        refusal.data = Some(serde_json::json!({
                            "cloud_task_status": pulled.ok().flatten(),
                            "local_task_status": local_status,
                        }));
                    }
                    refusal
                })?
            }
            (Err(refusal), _) => return Err(refusal),
        };
        crate::gates::append_override_tags(&mut result, &accepted_override_codes);
        Ok(result)
    }

    fn peer_merge_task(&self, task_id: &str) -> bool {
        let Some(task) = self.open_task_store().ok().and_then(|tasks| tasks.get(task_id).ok()) else {
            return false;
        };
        let agents = self.open_agent_store().ok();
        let machine = task.assignee.as_deref().and_then(|assignee| {
            crate::tools::core::task::resolve_agent_identity(agents.as_deref()?, assignee)
        }).and_then(|agent| agent.machine_id);
        let origin = machine.as_deref().filter(|machine| !machine.is_empty()).or_else(|| {
            task.notes.rsplit("\n\n").find_map(|block| {
                use crate::tools::core::task::audit;
                let (_, event) = crate::cloud::syncer::pull::lifecycle_audit_note(block)?;
                let event = event.strip_prefix(audit::PARKED)?;
                if !event.contains(audit::PARKED_STATE) { return None; }
                let (_, park) = event.split_once("[CAS_PARK origin_machine=")?;
                park.split_once(' ').map(|(machine, _)| machine)
            })
        });
        origin.is_some_and(|machine| {
            !machine.trim().is_empty() && machine != cas_types::Agent::get_or_generate_machine_id()
        })
    }

    fn pull_peer_merge_task(&self, task_id: &str) -> Result<Option<cas_types::TaskStatus>, crate::error::CasError> {
        use crate::cloud::{CloudConfig, CloudSyncer, CloudSyncerConfig, SyncQueue};

        let root = &self.cas_root;
        let config = CloudConfig::load_from_cas_dir(root)?;
        let queue = std::sync::Arc::new(SyncQueue::open(root)?);
        let syncer = CloudSyncer::new(queue, config, CloudSyncerConfig {
            timeout: Duration::from_secs(2),
            ..Default::default()
        });
        let tasks = crate::store::open_task_store_local(root)?;
        syncer.pull_task_park(tasks.as_ref(), task_id)
    }
}
