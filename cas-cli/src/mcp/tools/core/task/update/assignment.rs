use super::super::{lifecycle, repo_context, resolve_agent_identity};
use super::{assignment_agent, normalize_assignee_update_value, resolve_assignment_freshness_branch};
use crate::mcp::tools::core::imports::*;

/// QA assignment reserves an immutable delivery, not an implementation base.
/// An idle checkout may still belong to a previous review; preserve it and
/// identify the bound candidate instead of syncing it against a moving epic.
fn immutable_qa_assignment_note(
    cas_dir: &std::path::Path,
    task: &Task,
    worker: &cas_types::Agent,
) -> Result<Option<String>, String> {
    if !task.labels.iter().any(|label| label == crate::qa_pass::QA_PASS_LABEL) {
        return Ok(None);
    }
    let reject = |error| format!("Cannot assign independent QA task {}: {error}", task.id);
    // Both producer identity spellings are used by existing QA rounds.
    cas_store::assert_may_review_qa_task(cas_dir, &task.id, &worker.id).map_err(reject)?;
    let Some(pass) = cas_store::assert_may_review_qa_task(cas_dir, &task.id, &worker.name)
        .map_err(reject)? else {
        return Ok(None); // A label alone cannot bypass implementation policy.
    };
    let mut note = format!(
        "Independent QA assignment is bound to immutable producer HEAD {} (round {}). ",
        pass.bound_head, pass.id,
    );
    if let Some(clone_path) = worker.metadata.get("clone_path") {
        let path = std::path::Path::new(clone_path);
        let status = crate::bounded_process::Command::new("git")
            .args(["status", "--porcelain", "--untracked-files=no"])
            .current_dir(path).output()
            .map_err(|_| format!("Cannot assign QA task {}: cannot inspect reviewer checkout", task.id))?;
        if !status.status.success() {
            return Err(format!("Cannot assign QA task {}: cannot inspect reviewer checkout", task.id));
        }
        if !status.stdout.is_empty() {
            return Err(format!(
                "Cannot assign QA task {}: reviewer has tracked checkout changes; preserve them before reviewing immutable HEAD {}",
                task.id, pass.bound_head,
            ));
        }
        let head = crate::mcp::tools::worktree_head(path)
            .ok_or_else(|| format!("Cannot assign QA task {}: reviewer checkout HEAD is unavailable", task.id))?;
        if head == pass.bound_head {
            note.push_str("Reviewer checkout matches the bound HEAD.");
        } else {
            note.push_str(&format!(
                "Reviewer checkout is still at {head}; inspect the bound producer HEAD when starting this review."
            ));
        }
    }
    note.push_str(" Assignment leaves the checkout unchanged.");
    Ok(Some(note))
}

/// GH #1006 item 3: a worker whose checkout sits on a delivery parked for
/// merge reads as far behind any other epic, but rebasing it would destroy
/// the tip under review. Assignment proceeds with this note instead; `task
/// start` can move the reusable base lane while preserving its old tip. An
/// unmerged per-task delivery branch itself stays frozen.
fn parked_assignment_note(
    task_store: &dyn cas_store::TaskStore,
    worker: &cas_types::Agent,
) -> Option<String> {
    let clone_path = worker.metadata.get("clone_path")?;
    let head = crate::mcp::tools::worktree_head(std::path::Path::new(clone_path))?;
    let parked = crate::mcp::tools::parked_delivery_at_tip(task_store, &worker.name, &head)?;
    if let Some(branch) = crate::factory_isolation::branch_at(std::path::Path::new(clone_path))
        .filter(|branch| {
            crate::factory_isolation::own_task_branch_task_id(&worker.name, branch).is_some()
        })
    {
        return Some(format!(
            "ℹ️ Worker '{name}' is parked at {tip8} for {task} (awaiting merge) on {branch}, so it is not checked for staleness. While its tip remains unmerged, `task start` preserves that delivery branch and refuses starting another task there. Switch to the new task's own branch from its target before starting.",
            name = worker.name,
            tip8 = &parked.tip[..parked.tip.len().min(8)],
            task = parked.task_id,
        ));
    }
    Some(format!(
        "ℹ️ Worker '{name}' is parked at {tip8} for {task} (awaiting merge), so it is not \
         checked for staleness. `task start` keeps that tip on origin and as local branch \
         parked/{task}, then moves {branch} onto this task's target.",
        name = worker.name,
        tip8 = &parked.tip[..parked.tip.len().min(8)],
        task = parked.task_id,
        branch = crate::factory_isolation::expected_worker_branch(&worker.name),
    ))
}

/// `task start` can reset an idle worker's clean, ancestor factory branch to
/// the declared target. Apply the same preconditions before waiving assignment
/// staleness; start checks them again before it changes the branch.
fn clean_idle_assignment_note(
    task_store: &dyn cas_store::TaskStore,
    worker: &cas_types::Agent,
    task: &Task,
    status: TaskStatus,
) -> Option<String> {
    let target = lifecycle::initial_factory_branch_reset_target(task, status)?;
    let target_branch = target.target_branch.trim();
    if worker.role != cas_types::AgentRole::Worker
        || !matches!(
            worker.status,
            cas_types::AgentStatus::Active | cas_types::AgentStatus::Idle
        )
    {
        return None;
    }
    // cas-8aa1: only a started task holds the worktree. A queued Open task
    // gets its own branch from its target at start, like this one.
    let active = task_store
        .ids_by_assignees_and_statuses(
            &[&worker.name, &worker.id],
            &[TaskStatus::InProgress, TaskStatus::Blocked],
        )
        .ok()?;
    if !active.is_empty() {
        return None;
    }

    let clone_path = worker.metadata.get("clone_path")?;
    let path = std::path::Path::new(clone_path);
    let (repo_root, _) = repo_context::git_layout(path).ok()?;
    if !repo_context::repo_answers_to(&repo_root, &target.repo_selector) {
        return None;
    }
    let branch = crate::factory_isolation::branch_at(path)?;
    if crate::factory_isolation::classify_worker_binding(&worker.name, Some(&branch))
        != crate::factory_isolation::WorkerBinding::Own
    {
        return None;
    }
    let status = crate::bounded_process::Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=no"])
        .current_dir(path)
        .output()
        .ok()?;
    if !status.status.success() || !status.stdout.is_empty() {
        return None;
    }
    let git = crate::worktree::GitOperations::new(path.to_path_buf());
    let tip = git.ref_sha("HEAD").ok()?;
    let target = git.ref_sha(target_branch).ok()?;
    if !git.is_ancestor(&tip, &target) {
        // cas-dd0e: the branch still holds an earlier PR (open, or squash-
        // merged so its commits never reach the target). This fresh task
        // starts on its own branch beside it, so staleness is not a reason
        // to make it wait.
        return Some(format!(
            "ℹ️ Worker '{name}' has no active task; {branch} has tracked files unchanged and holds work \
             outside {target_branch}. `task start` will leave it unchanged and cut \
             factory/{name}-{task_id} from the target.",
            name = worker.name,
            task_id = task.id,
        ));
    }
    // cas-ff6c/cas-dd0e: start never resets another task's per-task branch;
    // a fresh task gets its own branch beside it.
    if let Some(owner_task) =
        crate::factory_isolation::own_task_branch_task_id(&worker.name, &branch).filter(|owner_task| {
            *owner_task != task.id && !owner_task.starts_with(&format!("{}-", task.id))
        })
    {
        return Some(format!(
            "ℹ️ Worker '{name}' has no active task; {branch} has tracked files unchanged and is behind \
             {target_branch}. That branch belongs to {owner_task}, so `task start` will leave it \
             unchanged and cut factory/{name}-{task_id} from the target.",
            name = worker.name,
            task_id = task.id,
        ));
    }
    Some(format!(
        "ℹ️ Worker '{}' has no active task; {} has tracked files unchanged and is behind {}. \
         `task start` will reset that branch to the target before work begins.",
        worker.name, branch, target_branch
    ))
}

impl CasCore {
    /// Validate a typed review reference without granting any authority.
    pub(crate) fn normalize_review_dispatch_id(&self, value: Option<&str>) -> Result<Option<String>, McpError> {
        let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
            return Ok(None);
        };
        cas_store::get_verification_dispatch(&self.cas_root, value)
            .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS,
                format!("Review dispatch {value} is unavailable: {error}")))?;
        Ok(Some(value.to_string()))
    }

    pub(crate) fn ensure_review_assignee(&self, dispatch: Option<&str>, assignee: Option<&str>) -> Result<(), McpError> {
        let Some(assignee) = assignee.and_then(normalize_assignee_update_value) else { return Ok(()) };
        if dispatch.is_none() { return Ok(()) }
        let agents = self.open_agent_store()?;
        let role = resolve_agent_identity(agents.as_ref(), &assignee)
            .filter(|agent| agent.is_alive()).map(|agent| agent.role);
        crate::task_assignment::ensure_review_assignment(dispatch, role)
            .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))
    }

    /// Shared pre-persistence assignment policy for create and update. Keep
    /// identity normalization and freshness together so dispatch cannot accept
    /// an assignment that the supervisor's update path would refuse.
    // gate-audit[supervisor_override]: bypass G-132 Reasoned supervisor stale-assignment waiver.
    pub(crate) fn validate_task_assignee(
        &self,
        task_store: &dyn cas_store::TaskStore,
        task: &Task,
        assignee: &str,
        assignment_status: TaskStatus,
        supervisor_override: bool,
        supervisor_override_reason: Option<&str>,
        override_audit: &mut Option<String>,
        warnings: &mut Vec<String>,
    ) -> Result<String, String> {
        self.ensure_review_assignee(task.review_dispatch_id.as_deref(), Some(assignee))
            .map_err(|error| error.message.to_string())?;
        let Ok(agent_store) = self.open_agent_store() else {
            return Ok(assignee.to_string());
        };
        let Ok(agents) = agent_store.list(None) else {
            return Ok(assignee.to_string());
        };
        // Prefer display names, then normalize session IDs just as task mine
        // resolves worker identity. Unknown names remain valid for pre-spawn use.
        let Some((worker, by_name)) = assignment_agent(&agents, assignee) else {
            warnings.push(format!(
                "⚠️ No registered factory agent found for assignee \
                 '{assignee}'. Verify the worker name with \
                 `{tool_prefix}factory action=worker_status`. Use the \
                 worker's display name (e.g. 'codex-jester'), not \
                 their session UUID, for reliable `task mine` dispatch.",
                tool_prefix = crate::mcp::tools::core::guidance::caller_prefix(),
            ));
            return Ok(assignee.to_string());
        };
        crate::worker_lifecycle::ensure_assignment(task_store, worker, task)?;
        if std::env::var("CAS_FACTORY_MODE").is_err() { return Ok(assignee.to_string()); }
        let worker_name = &worker.name;
        if !by_name {
            warnings.push(format!(
                "⚠️ Assignee '{assignee}' is a session ID. \
                 Normalized to display name '{worker_name}' so \
                 `task mine` can find this task. \
                 Use '{worker_name}' directly to avoid this warning."
            ));
        }
        if let Some(note) = immutable_qa_assignment_note(&self.cas_root, task, worker)? {
            warnings.push(note);
            return Ok(worker_name.clone());
        }
        if let Some(note) = parked_assignment_note(task_store, worker) {
            warnings.push(note);
        } else {
            let factory_config = self.load_config().factory();
            let preferred_sync = resolve_assignment_freshness_branch(task_store, task);
            // Supervisors own integration checkouts, not worker delivery lanes.
            if worker.role != cas_types::AgentRole::Supervisor
                && (factory_config.warn_stale_assignment || factory_config.block_stale_assignment)
                && let Some(clone_path) = worker.metadata.get("clone_path")
                && let Some((behind_count, branch)) =
                    check_worktree_staleness(clone_path, preferred_sync.as_deref())
                && behind_count > 0
            {
                if let Some(note) =
                    clean_idle_assignment_note(task_store, worker, task, assignment_status)
                {
                    warnings.push(note);
                } else {
                    // gate[G-132 assign]: Stale worker assignment blocked
                    let mut assignment_override_applied = false;
                    if factory_config.block_stale_assignment
                        && behind_count >= factory_config.stale_threshold_commits
                    {
                        if supervisor_override {
                            let supervisor = self.resolve_live_supervisor_authority().map_err(
                                |error| format!(
                                    "SUPERVISOR OVERRIDE REJECTED: supervisor_override=true requires a live registered supervisor ({error:?})."
                                ),
                            )?;
                            let reason = supervisor_override_reason
                                .map(str::trim)
                                .filter(|reason| !reason.is_empty())
                                .ok_or_else(|| {
                                    "SUPERVISOR OVERRIDE REJECTED: supervisor_override=true requires a non-empty reason.".to_string()
                                })?;
                            if worker.role != cas_types::AgentRole::Worker
                                || !matches!(
                                    worker.status,
                                    cas_types::AgentStatus::Active | cas_types::AgentStatus::Idle
                                )
                            {
                                return Err(format!(
                                    "SUPERVISOR OVERRIDE REJECTED: assignee '{}' is not an active worker.",
                                    worker.name
                                ));
                            }
                            let active = task_store
                                .ids_by_assignees_and_statuses(
                                    &[&worker.name, &worker.id],
                                    &[
                                        TaskStatus::InProgress,
                                        TaskStatus::Blocked,
                                    ],
                                )
                                .map_err(|error| {
                                    format!(
                                        "SUPERVISOR OVERRIDE REJECTED: cannot verify active tasks for '{}': {error}",
                                        worker.name
                                    )
                                })?;
                            if active.iter().any(|id| id != &task.id) {
                                return Err(format!(
                                    "SUPERVISOR OVERRIDE REJECTED: worker '{}' already has active task(s): {}.",
                                    worker.name,
                                    active
                                        .iter()
                                        .filter(|id| *id != &task.id)
                                        .cloned()
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                ));
                            }
                            let reason = reason.replace(['\n', '\r'], " ");
                            let visible_branch =
                                crate::worktree::GitOperations::visible_git_label(&branch);
                            warnings.push(format!(
                                "⚠️ SUPERVISOR OVERRIDE: {} accepted assignment to worker '{}' despite {behind_count} commits behind {visible_branch} (threshold: {}). The worktree was not changed. Inspect dirty or unpushed work before starting. For an Open task with a declared work target, `task start` runs reuse checks only on another owned factory branch. Other starts do not provide that check. Reason: {reason}",
                                supervisor.name,
                                worker.name,
                                factory_config.stale_threshold_commits,
                            ));
                            *override_audit = Some(format!(
                                "[{}] DECISION: supervisor_override=true accepted stale assignment task={} worker={} supervisor={} behind={} target={} reason={}",
                                chrono::Utc::now().format("%Y-%m-%d %H:%M"),
                                task.id,
                                worker.name,
                                supervisor.id,
                                behind_count,
                                visible_branch,
                                reason,
                            ));
                            warnings.push(crate::gates::override_tag("G-132", ""));
                            assignment_override_applied = true;
                        } else {
                            let [rebase] = crate::worktree::GitOperations::git_remedies([
                                &["rebase", &branch],
                            ])?;
                            let branch =
                                crate::worktree::GitOperations::visible_git_label(&branch);
                            let worker_name =
                                crate::worktree::GitOperations::visible_git_label(worker_name);
                            return Err(crate::gates::tag("G-132", format!(
                                "Cannot assign to worker '{worker_name}': {behind_count} commits behind {branch} (threshold: {}). Ask the worker to rebase: `{rebase}`",
                                factory_config.stale_threshold_commits,
                            )));
                        }
                    }
                    if !assignment_override_applied {
                        warnings.push(format!(
                            "⚠️ Worker '{worker_name}' is {behind_count} commit(s) behind {branch}. Consider syncing first."
                        ));
                    }
                }
            }
        }
        Ok(worker_name.clone())
    }
}
