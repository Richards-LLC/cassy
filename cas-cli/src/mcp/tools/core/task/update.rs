use super::audit;
use crate::mcp::tools::core::imports::*;

use crate::cloud::{CloudConfig, TeamRegistration};

/// Heartbeat staleness window for epic_verification_owner transfer targets
/// (cas-cc74). Aligned with claim/close assignee liveness (~5 min).
const EPIC_OWNER_TARGET_STALE_SECS: i64 = 300;

fn update_result(task: &Task, message: String) -> CallToolResult {
    let mut result = CasCore::success(format!("{message}\nPriority: P{}", task.priority.0));
    result.structured_content = Some(serde_json::json!({"id": task.id, "priority": task.priority.0}));
    result
}

// Branch-only retargeting preserves a declared repository, but legacy
// targetless tasks default to the project exactly as public creation does.
// gate-audit[input]: Validates the requested branch target exists and matches the repository input contract.
fn branch_update_work_target(
    cas_root: &std::path::Path,
    existing: Option<&cas_types::WorkTarget>,
    branch: &str,
) -> Result<cas_types::WorkTarget, String> {
    if let Some(existing) = existing {
        let mut target = existing.clone();
        // Resolve the corrected branch, so a deleted old epic cannot prevent
        // repairing the target in its otherwise valid repository.
        target.target_branch = branch.trim().to_string();
        let context = super::repo_context::resolve_repo_context(cas_root, &target)?;
        target.target_branch = context.target_branch;
        Ok(target)
    } else {
        super::repo_context::declare_work_target(cas_root, None, Some(branch))?
            .ok_or_else(|| "WORK TARGET REJECTED: project resolved to no work target".into())
    }
}

/// A plain target edit cannot authorize replacing an untouched divergent base.
/// Keep the old lane until the supervisor explicitly binds its replacement.
fn divergent_unparked_target(
    cas_root: &std::path::Path,
    task: &Task,
    target: &cas_types::WorkTarget,
) -> Option<String> {
    let start = task.deliverables.factory_branch_start.as_ref()?;
    if !matches!(task.status, TaskStatus::Open | TaskStatus::InProgress | TaskStatus::Blocked)
        || crate::qa_pass::is_no_code(task)
        || start.work_target == *target
        || start.work_target.repo_selector != target.repo_selector
        || task.deliverables.parked_branch.is_some()
        || task.deliverables.factory_branch_anchor.is_some()
    { return None; }
    let context = super::repo_context::resolve_repo_context(cas_root, target).ok()?;
    // Nonempty or rewritten deliveries retain their start and use the existing
    // explicit rebind checks. Only a known untouched source needs this refusal.
    let source_tips: Vec<_> = ["refs/heads", "refs/remotes/origin"].into_iter()
        .filter_map(|namespace| crate::git_evidence::resolve_branch_sha(
            &context.repo_root, &format!("{namespace}/{}", start.branch),
        ))
        .collect();
    if source_tips.is_empty() || source_tips.iter().any(|tip| tip != &start.base_sha) {
        return None;
    }
    let reference = super::lifecycle::close_ops::preferred_diff_target_ref_for_delivery(
        &context.repo_root, &target.target_branch, task.delivery_mode,
    );
    let tip = crate::git_evidence::resolve_branch_sha(&context.repo_root, &reference)?;
    (!crate::git_evidence::git_commit_is_ancestor(&context.repo_root, &start.base_sha, &tip))
        .then_some(reference)
}


fn refresh_epic_lane_binding(task: &mut Task) {
    if task.task_type == TaskType::Epic
        && task
            .branch
            .as_deref()
            .is_some_and(|branch| !branch.trim().is_empty())
    {
        let branch = super::repo_context::effective_epic_branch(task).map(str::to_string);
        if branch.is_some() {
            task.branch = branch;
        }
    }
}

pub(super) struct RetargetedSourceRebind {
    actor: String,
    target_tip: String,
    previous_start: cas_types::FactoryBranchStart,
}

const EMPTY_SOURCE_REBIND_REASON: &str =
    "Automatic retarget of an unchanged source lane whose start is contained in the new target";

/// Move the validated empty source to `target`, with its audit note.
pub(super) fn rebind_empty_source(task: &mut Task, target: &cas_types::WorkTarget, audit: &RetargetedSourceRebind) {
    let mut rebound_start = audit.previous_start.clone();
    rebound_start.work_target = target.clone();
    super::rebind::rebind_start(
        task, rebound_start.clone(), &audit.actor, EMPTY_SOURCE_REBIND_REASON,
        super::rebind::StartAudit::Recorded,
    );
    let audit_row = serde_json::json!({
        "actor": &audit.actor,
        "reason": EMPTY_SOURCE_REBIND_REASON,
        "previous_start": &audit.previous_start,
        "previous_tip": &audit.previous_start.base_sha,
        "previous_anchor": task.deliverables.factory_branch_anchor,
        "start": &rebound_start,
        "tip": &audit.previous_start.base_sha,
        "target_tip": &audit.target_tip,
    });
    if !task.notes.is_empty() { task.notes.push('\n'); }
    task.notes.push_str(&format!(
        "[{}] DELIVERY BRANCH REBOUND: {audit_row}",
        chrono::Utc::now().format("%Y-%m-%d %H:%M")
    ));
}

pub(super) fn record_source_rebind(cas_root: &std::path::Path, task_id: &str, audit: &RetargetedSourceRebind) {
    crate::quality_ledger::intervention(
        cas_root,
        cas_store::InterventionKind::Rebind,
        crate::quality_ledger::rebind_key(task_id, &audit.previous_start.branch, &audit.previous_start.base_sha),
        Some(task_id),
        Some(&audit.actor),
        Some(EMPTY_SOURCE_REBIND_REASON),
    );
}

/// Rebind an unchanged, empty source snapshot when an unparked task follows
/// its parent to a later train. Other source states retain the existing epic
/// move behavior and keep their recorded start for attribution and close.
/// Both retarget paths use it: `task update epic=` and `dep_add` parent links
/// (cas-f45f, GH #1939).
pub(super) fn validate_empty_source_retarget(
    cas_root: &std::path::Path,
    task: &Task,
    target: &cas_types::WorkTarget,
    actor: Result<String, String>,
) -> Result<Option<RetargetedSourceRebind>, String> {
    let Some(start) = task.deliverables.factory_branch_start.as_ref() else {
        return Ok(None);
    };
    if start.work_target == *target {
        return Ok(None);
    }
    if super::lifecycle::close_ops::has_recorded_no_delivery_state(task, None) {
        return Ok(None);
    }
    let (Ok(old_repo), Ok(new_repo)) = (
        super::repo_context::resolve_repo_context(cas_root, &start.work_target),
        super::repo_context::resolve_repo_context(cas_root, target),
    ) else {
        return Ok(None);
    };
    if old_repo.git_common_dir != new_repo.git_common_dir {
        return Ok(None);
    }
    let repo = &new_repo.repo_root;
    let mut source_tips = Vec::new();
    for namespace in ["refs/heads", "refs/remotes/origin"] {
        let reference = format!("{namespace}/{}", start.branch);
        if let Some(tip) = crate::git_evidence::resolve_branch_sha(repo, &reference) {
            source_tips.push(tip);
        }
    }
    if source_tips.is_empty() || source_tips.iter().any(|tip| tip != &start.base_sha) {
        return Ok(None);
    }
    let Some(assignee) = task.assignee.as_deref() else {
        return Ok(None);
    };
    if assignee != start.assignee {
        return Err(
            "recorded task source assignee differs; ask the supervisor to use rebind_branch".into(),
        );
    }
    let target_ref = super::lifecycle::close_ops::preferred_diff_target_ref_for_delivery(
        repo, &target.target_branch, task.delivery_mode,
    );
    let Some(target_tip) = crate::git_evidence::resolve_branch_sha(repo, &target_ref) else {
        return Ok(None);
    };
    if !crate::git_evidence::git_commit_is_ancestor(repo, &start.base_sha, &target_tip) {
        return Ok(None);
    }
    Ok(Some(RetargetedSourceRebind {
        actor: actor.map_err(|error| {
            format!("Cannot audit source retarget without a registered actor: {error}")
        })?,
        target_tip,
        previous_start: start.clone(),
    }))
}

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

fn requested_update_fields(
    request: &TaskUpdateRequest,
    target_repo_supplied: bool,
    target_branch_supplied: bool,
) -> Vec<&'static str> {
    let mut fields = Vec::new();
    macro_rules! supplied {
        ($field:ident) => {
            if request.$field.is_some() {
                fields.push(stringify!($field));
            }
        };
    }
    supplied!(title);
    supplied!(notes);
    supplied!(priority);
    supplied!(labels);
    supplied!(blocked_by);
    supplied!(description);
    supplied!(design);
    supplied!(acceptance_criteria);
    supplied!(demo_statement);
    supplied!(execution_note);
    supplied!(review_dispatch_id);
    supplied!(risk);
    supplied!(proof_targets);
    supplied!(door);
    supplied!(external_ref);
    supplied!(assignee);
    supplied!(origin_project);
    supplied!(status);
    supplied!(epic);
    supplied!(epic_verification_owner);
    supplied!(depth);
    if target_repo_supplied {
        fields.push("target_repo");
    }
    if target_branch_supplied {
        fields.push("target_branch");
    }
    fields
}

fn assignee_batch_abort(fields: &[&str], rejection: impl std::fmt::Display) -> String {
    format!(
        "TASK UPDATE BATCH ABORTED: assignee validation rejected the request; no requested task fields were applied. Fields not applied: [{}]. Rejection: {rejection}",
        fields.join(", ")
    )
}

// gate-audit[input]: Validates origin project identity and registration, not an otherwise valid factory request.
fn verify_origin_project_registered(
    cas_root: &std::path::Path,
    origin_project: &str,
) -> Result<(), McpError> {
    let cloud_config = CloudConfig::load_from_cas_dir_inheriting_user_credentials(cas_root)
        .map_err(|error| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!(
                "TASK UPDATE REJECTED: origin_project reassignment requires an active cloud team configuration: {error}"
            )),
            data: None,
        })?;
    let team_id = cloud_config.active_team_id().ok_or_else(|| McpError {
        code: ErrorCode::INVALID_PARAMS,
        message: Cow::from(
            "TASK UPDATE REJECTED: origin_project reassignment requires an active registered team project; configure a team before moving the task.",
        ),
        data: None,
    })?;
    let token = cloud_config
        .token
        .as_deref()
        .filter(|token| !token.trim().is_empty())
        .ok_or_else(|| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(
                "TASK UPDATE REJECTED: origin_project reassignment requires an authenticated cloud session.",
            ),
            data: None,
        })?;

    TeamRegistration::new(
        &cloud_config.endpoint,
        token,
        &team_id,
        origin_project,
    )
    .verify_registered()
    .map_err(|error| McpError {
        code: ErrorCode::INVALID_PARAMS,
        message: Cow::from(format!(
            "TASK UPDATE REJECTED: destination origin_project '{}' must already be registered with team {}: {}",
            origin_project, team_id, error
        )),
        data: None,
    })
}

/// Normalize `epic_verification_owner` at write boundaries (cas-cc74 discovery).
/// Trims whitespace; empty/whitespace-only becomes `None` (unset / invalid).
pub(crate) fn normalize_epic_verification_owner(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Normalize `assignee` on task update (cas-bf98).
///
/// - Empty / whitespace-only → `None` (explicit **clear / unassign**).
/// - Non-empty → trimmed string for storage and factory session-id normalization.
///
/// Must run **before** session-id → display-name remapping: `Some("")` is still
/// `Some`, so without this guard factory mode can treat empty as a session id
/// and rewrite it to a live worker name (observed: remapped to `hv-scope`).
pub(crate) fn normalize_assignee_update_value(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn assignment_agent<'a>(agents: &'a [cas_types::Agent], assignee: &str) -> Option<(&'a cas_types::Agent, bool)> {
    agents.iter().find(|agent| agent.name.eq_ignore_ascii_case(assignee)).map(|agent| (agent, true))
        .or_else(|| agents.iter().find(|agent| agent.id.eq_ignore_ascii_case(assignee)).map(|agent| (agent, false)))
}

/// True when any caller identity facet matches the stored owner (after trim).
pub(crate) fn caller_matches_epic_owner(
    owner: &str,
    caller_id: Option<&str>,
    caller_name: Option<&str>,
    caller_session: Option<&str>,
) -> bool {
    let owner = owner.trim();
    if owner.is_empty() {
        return false;
    }
    [caller_id, caller_name, caller_session]
        .into_iter()
        .flatten()
        .any(|id| id.trim() == owner)
}

/// Authorize the *caller* for an `epic_verification_owner` mutation (cas-cc74).
///
/// - Unknown / absent caller identity → fail closed.
/// - Current owner (id/name/session match) may transfer.
/// - Supervisor (`caller_is_supervisor`) may transfer or set when unset.
/// - Non-owner non-supervisor cannot rewrite or claim ownership.
pub(crate) fn authorize_epic_owner_transfer_caller(
    current_owner: Option<&str>,
    caller_id: Option<&str>,
    caller_name: Option<&str>,
    caller_session: Option<&str>,
    caller_is_supervisor: bool,
) -> Result<(), String> {
    let has_identity = [caller_id, caller_name, caller_session]
        .into_iter()
        .flatten()
        .any(|s| !s.trim().is_empty());
    if !has_identity {
        return Err(
            "epic_verification_owner transfer refused: caller identity is unknown \
             (fail closed, cas-cc74). Present Cassy agent id / CAS_AGENT_NAME / \
             CAS_SESSION_ID, or act as the current owner / a supervisor."
                .to_string(),
        );
    }

    let current = current_owner.map(str::trim).filter(|s| !s.is_empty());

    if let Some(owner) = current {
        if caller_matches_epic_owner(owner, caller_id, caller_name, caller_session) {
            return Ok(());
        }
        if caller_is_supervisor {
            return Ok(());
        }
        return Err(format!(
            "epic_verification_owner transfer refused: epic is owned by '{owner}'; \
             this session is not the owner and is not a supervisor (cas-cc74). \
             Only the current owner or a supervisor may reassign ownership."
        ));
    }

    // Unset owner: only a supervisor may claim/set (no silent worker takeover).
    if caller_is_supervisor {
        return Ok(());
    }
    Err(
        "epic_verification_owner transfer refused: no current owner is set and \
         the caller is not a supervisor — refusing silent claim (cas-cc74)."
            .to_string(),
    )
}

/// Role eligible as `epic_verification_owner` transfer target (cas-cc74).
pub(crate) fn is_valid_epic_owner_role(role: cas_types::AgentRole) -> bool {
    matches!(
        role,
        cas_types::AgentRole::Supervisor | cas_types::AgentRole::Director
    )
}

/// Validate a resolved agent as a live epic-verification owner target (cas-cc74).
///
/// Fail closed: wrong role, dead/stale status, or expired heartbeat.
pub(crate) fn validate_epic_owner_target_agent(
    agent: &cas_types::Agent,
    stale_secs: i64,
) -> Result<(), String> {
    if !is_valid_epic_owner_role(agent.role) {
        return Err(format!(
            "epic_verification_owner transfer refused: target '{}' (role={}) is \
             not a supervisor/director identity (cas-cc74).",
            agent.name, agent.role
        ));
    }
    if !agent.is_alive() {
        return Err(format!(
            "epic_verification_owner transfer refused: target '{}' is not live \
             (status={}, cas-cc74).",
            agent.name, agent.status
        ));
    }
    if agent.is_heartbeat_expired(stale_secs) {
        return Err(format!(
            "epic_verification_owner transfer refused: target '{}' heartbeat is \
             stale (>{stale_secs}s, cas-cc74).",
            agent.name
        ));
    }
    Ok(())
}

/// Find a registered agent by id (exact, case-insensitive) or display name
/// (case-insensitive). Used to resolve transfer targets.
pub(crate) fn find_agent_for_epic_owner<'a>(
    agents: &'a [cas_types::Agent],
    requested: &str,
) -> Option<&'a cas_types::Agent> {
    let requested = requested.trim();
    if requested.is_empty() {
        return None;
    }
    agents
        .iter()
        .find(|a| a.id.eq_ignore_ascii_case(requested))
        .or_else(|| {
            agents
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case(requested))
        })
}

/// Build the DECISION audit note for a successful ownership transfer.
pub(crate) fn epic_owner_transfer_audit_note(
    previous: Option<&str>,
    new_owner: &str,
    by_caller: &str,
) -> String {
    let prev = previous
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("<unset>");
    format!(
        "[{}] DECISION: epic_verification_owner transferred {} → {} by {} (cas-cc74)",
        chrono::Utc::now().format("%Y-%m-%d %H:%M"),
        prev,
        new_owner,
        by_caller
    )
}

/// Non-empty branch string from a task, if present.
fn task_branch_if_set(task: &Task) -> Option<String> {
    task.branch
        .as_ref()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Resolve the branch the assignment freshness gate should compare against (cas-44e9).
///
/// Order:
/// 1. Task's declared WorkTarget → `target_branch`
/// 2. If the task itself is an epic with `branch` set → that branch
/// 3. Parent epic (ParentChild) → `epic.branch`
/// 4. `None` → caller falls through to base/main inside `check_worktree_staleness`
///
/// A session focus pin is intentionally not a source here: it belongs to the
/// current factory session, not necessarily to this task's delivery contract.
/// Never returns a branch derived from "most recent / last listed `epic/*`".
pub(crate) fn resolve_assignment_freshness_branch(
    task_store: &dyn cas_store::TaskStore,
    task: &Task,
) -> Option<String> {
    let parent_epic = task_store.get_parent_epic(&task.id).ok().flatten();
    if let Some(target) = super::repo_context::effective_task_work_target(task, parent_epic.as_ref())
        && !target.target_branch.trim().is_empty()
    {
        return Some(target.target_branch);
    }

    if task.task_type == TaskType::Epic {
        if let Some(branch) = task_branch_if_set(task) {
            return Some(branch);
        }
    }

    match task_store.get_parent_epic(&task.id) {
        Ok(Some(epic)) => {
            if let Some(branch) = task_branch_if_set(&epic) {
                return Some(branch);
            }
        }
        Ok(None) => {}
        Err(_) => {}
    }

    None
}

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
    let target = super::lifecycle::initial_factory_branch_reset_target(task, status)?;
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
    let (repo_root, _) = super::repo_context::git_layout(path).ok()?;
    if !super::repo_context::repo_answers_to(&repo_root, &target.repo_selector) {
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

fn set_execution_state_patch_field(
    patch: &mut Option<serde_json::Value>,
    field: &str,
    value: serde_json::Value,
) {
    patch
        .get_or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .expect("execution state patches are validated as objects")
        .insert(field.to_string(), value);
}

/// The longest a parked delivery may be held before the watchdog chases it again.
const MERGE_HOLD_MAX_DAYS: i64 = 7;

impl CasCore {
    /// GH #2278: validate a supervisor's `merge_hold` request (owner, reason,
    /// until) and return the stored hold, with an audit note on the task.
    fn stamp_merge_hold(&self, task: &mut Task, requested: &serde_json::Value) -> Result<serde_json::Value, McpError> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Requested { owner: String, reason: String, until: chrono::DateTime<chrono::Utc> }
        let reject = |detail: String| Self::error(ErrorCode::INVALID_PARAMS, format!("MERGE HOLD REJECTED: {detail}"));
        let supervisor = self.resolve_live_supervisor_authority()
            .map_err(|_| reject("only a live registered supervisor may hold a parked delivery.".into()))?;
        let anchor = task.deliverables.factory_branch_anchor.clone()
            .filter(|anchor| task.status == TaskStatus::AwaitingMerge && crate::factory_delivery_wake::full_sha(anchor))
            .ok_or_else(|| reject(format!("task {} is {}, not a parked delivery with a recorded anchor.", task.id, task.status)))?;
        let Requested { owner, reason, until } = serde_json::from_value(requested.clone())
            .map_err(|error| reject(format!("merge_hold takes owner, reason and until (RFC3339): {error}.")))?;
        let now = chrono::Utc::now();
        if until <= now || until > now + chrono::Duration::days(MERGE_HOLD_MAX_DAYS) {
            return Err(reject(format!("until must be later than now and within {MERGE_HOLD_MAX_DAYS} days.")));
        }
        let hold = cas_types::TaskMergeHold {
            owner: owner.trim().to_string(), reason: reason.trim().to_string(), until,
            supervisor: supervisor.name.clone(), anchor,
        };
        let note = format!(
            "[{}] ✅ DECISION merge hold for external review: owner {}; until {}; recorded by {}. Reason: {}",
            now.format("%Y-%m-%d %H:%M"), hold.owner, until.to_rfc3339(), hold.supervisor, hold.reason,
        );
        task.notes = if task.notes.is_empty() { note } else { format!("{}\n\n{note}", task.notes) };
        serde_json::to_value(hold).map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))
    }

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
        let role = super::resolve_agent_identity(agents.as_ref(), &assignee)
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

    pub async fn cas_task_update(
        &self,
        Parameters(req): Parameters<TaskUpdateRequest>,
    ) -> Result<CallToolResult, McpError> {
        self.cas_task_update_with_target(req, None, None, false, None, None)
            .await
    }

    pub(crate) async fn cas_task_update_with_target(
        &self,
        req: TaskUpdateRequest,
        target_repo: Option<&str>,
        target_branch: Option<&str>,
        proof_scope_fix: bool,
        proof_scope_fix_reason: Option<&str>,
        state_patch: Option<serde_json::Value>,
    ) -> Result<CallToolResult, McpError> {
        self.cas_task_update_with_delivery_mode(
            req,
            target_repo,
            target_branch,
            proof_scope_fix,
            proof_scope_fix_reason,
            state_patch,
            None,
            None,
            false,
        )
        .await
    }

    // gate-audit[supervisor_override]: bypass G-07,G-132,G-133 Split assignment, stale assignment and peer-source ownership waivers are explicitly tagged.
    // gate-audit[proof_scope_fix]: bypass G-151 Authorized frozen-binding correction invalidates old proof; mandatory per-crate proof still runs.
    // gate-audit[binding_override]: selector Derived authorized frozen-binding waiver recorded as G-151 on success.
    // gate-audit[override_grant]: selector Newly issued source-claim approval carried through final G-133 response.
    pub(crate) async fn cas_task_update_with_delivery_mode(
        &self,
        req: TaskUpdateRequest,
        target_repo: Option<&str>,
        target_branch: Option<&str>,
        proof_scope_fix: bool,
        proof_scope_fix_reason: Option<&str>,
        state_patch: Option<serde_json::Value>,
        delivery_mode: Option<&str>,
        merged_into: Option<&str>,
        supervisor_override: bool,
    ) -> Result<CallToolResult, McpError> {
        if let Some(message) = [req.notes.as_deref(), proof_scope_fix_reason]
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
        let mut requested_fields =
            requested_update_fields(&req, target_repo.is_some(), target_branch.is_some());
        if merged_into.is_some() { requested_fields.push("merged_into"); }

        let mut task = task_store.get(&req.id).map_err(|e| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!("Task not found: {e}")),
            data: None,
        })?;
        let assignment_changes = req.assignee.as_deref().is_some_and(|raw| {
                let Some(assignee) = normalize_assignee_update_value(raw) else { return task.assignee.is_some() };
                if let Some((agents, next)) = self.open_agent_store().ok().and_then(|store| {
                    let agents = store.list(None).ok()?;
                    let next = assignment_agent(&agents, &assignee)?.0.clone();
                    Some((store, next))
                }) {
                    return !super::task_assignee_matches_agent(agents.as_ref(), task.assignee.as_deref(), &next);
                }
                task.assignee.as_deref() != Some(assignee.as_str())
            });
        let status_reentry = req.status.as_deref().and_then(|value| value.parse::<TaskStatus>().ok())
            .is_some_and(|status| status != task.status && (status == TaskStatus::InProgress
                || status == TaskStatus::Open && task.assignee.is_some()));
        let repair_review = if assignment_changes || status_reentry || proof_scope_fix {
            super::repeat_review::admit_repair(&self.cas_root, &task.id)?
        } else { super::repeat_review::RepairAdmission::default() };
        let review_dispatch_update = req.review_dispatch_id.as_deref()
            .map(|value| self.normalize_review_dispatch_id(Some(value))).transpose()?;
        self.ensure_review_assignee(
            review_dispatch_update.as_ref().unwrap_or(&task.review_dispatch_id).as_deref(),
            req.assignee.as_deref().or(task.assignee.as_deref()),
        )?;
        // An older target clear reopened the task but left its source bound.
        // Only that reviewed no-code state may repeat the clear to repair it.
        let artifact_scope_repair = target_repo.is_some_and(|repo| repo.trim().is_empty())
            && task.execution_note.as_deref() == Some("no-code")
            && task.deliverables.work_target.is_none()
            && task.deliverables.work_target_cleared
            && super::lifecycle::close_ops::has_recorded_code_delivery(&task);
        let binding_override = proof_scope_fix && task.status == TaskStatus::AwaitingMerge
            && (target_repo.is_some() || target_branch.is_some() || req.epic.is_some());
        // Check before any ordinary fields or side effects: a rejected batch
        // must not change a peer's child. Only this authenticated assignment
        // path can mint the one-start, worker-bound takeover receipt.
        let split_takeover = if let Some(assignee) = req.assignee.as_deref()
            .and_then(normalize_assignee_update_value)
        {
            if let Some(hold) = crate::cloud::epic_split::split_hold_for(&self.cas_root, &req.id) {
                if !supervisor_override {
                    return Err(Self::error(
                        ErrorCode::INVALID_PARAMS,
                        hold.refusal(&req.id, &crate::mcp::tools::core::guidance::caller_prefix()),
                    ));
                }
                let supervisor = self.resolve_live_supervisor_authority().map_err(|_| {
                    Self::error(
                        ErrorCode::INVALID_PARAMS,
                        "SPLIT OVERRIDE REJECTED: requires a live registered supervisor",
                    )
                })?;
                let reason = proof_scope_fix_reason
                    .map(str::trim)
                    .filter(|reason| !reason.is_empty())
                    .ok_or_else(|| Self::error(
                        ErrorCode::INVALID_PARAMS,
                        "SPLIT OVERRIDE REJECTED: supervisor_override=true requires a non-empty reason",
                    ))?;
                let agents = self.open_agent_store()?;
                let worker = super::resolve_agent_identity(agents.as_ref(), &assignee)
                    .filter(|agent| agent.role == cas_types::AgentRole::Worker && agent.is_alive())
                    .ok_or_else(|| Self::error(
                        ErrorCode::INVALID_PARAMS,
                        "SPLIT OVERRIDE REJECTED: assignee must resolve to a live registered worker",
                    ))?;
                Some(cas_types::SplitTakeoverAuthorization {
                    split_id: hold.split_id,
                    worker_id: worker.id,
                    supervisor_id: supervisor.id,
                    reason: reason.to_string(),
                })
            } else {
                None
            }
        } else {
            None
        };
        let explicit_block_status = req
            .status
            .as_deref()
            .is_some_and(|status| status.eq_ignore_ascii_case("blocked"));
        let explicit_open_status = req
            .status
            .as_deref()
            .is_some_and(|status| status.eq_ignore_ascii_case("open"));
        let explicit_block_reason = req
            .notes
            .as_deref()
            .map(str::trim)
            .filter(|reason| !reason.is_empty())
            .map(ToOwned::to_owned);
        // GH #2278: only a live supervisor holds a parked delivery for an
        // external review; Cassy stamps who recorded it and for which anchor.
        let state_patch = match state_patch {
            Some(mut patch) if patch.get("merge_hold").is_some_and(|hold| !hold.is_null()) => {
                patch["merge_hold"] = self.stamp_merge_hold(&mut task, &patch["merge_hold"])?;
                Some(patch)
            }
            other => other,
        };
        let mut execution_state_patch = state_patch.clone();
        if merged_into.is_some() && (target_repo.is_some() || target_branch.is_some() || req.epic.is_some() || req.status.is_some()) {
            return Err(McpError { code: ErrorCode::INVALID_PARAMS,
                message: Cow::from("INTEGRATION BATCH REJECTED: record merged_into separately from work-target, epic or status changes"), data: None });
        }
        let staged_batch = merged_into.map(|selector| self.prepare_integration_batch(&task, selector))
            .transpose().map_err(|message| McpError {
                code: ErrorCode::INVALID_PARAMS, message: Cow::from(message), data: None,
            })?;
        let door_update = req.door.as_deref().map(|value| {
            if value.trim().is_empty() { Ok(None) } else { value.parse::<cas_types::TaskDoor>().map(Some) }
        }).transpose().map_err(|error| McpError {
            code: ErrorCode::INVALID_PARAMS, message: Cow::from(error.to_string()), data: None,
        })?;
        let requested_risk = req.risk.as_deref().map(str::trim);
        let effective_risk = match requested_risk {
            Some(value) if !value.is_empty() => cas_types::TaskRisk::parse_csv(value).map_err(|error| {
                McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(format!(
                        "TASK UPDATE REJECTED: invalid risk declaration: {error}. Expected blast-radius, platform, concurrency, or none."
                    )),
                    data: None,
                }
            })?,
            Some(_) => Vec::new(),
            None => task.risk.clone(),
        };
        let effective_proof_targets = req
            .proof_targets
            .as_deref()
            .map(|targets| crate::mcp::tools::types::parse_proof_targets(Some(targets)))
            .unwrap_or_else(|| cas_types::normalize_proof_targets(&task.proof_targets));
        let origin_project = req
            .origin_project
            .as_deref()
            .map(|raw| {
                crate::cloud::normalize_project_canonical_id(raw).ok_or_else(|| {
                    McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from(
                            "TASK UPDATE REJECTED: origin_project must be a non-empty canonical project identity.",
                        ),
                        data: None,
                    }
                })
            })
            .transpose()?;
        let origin_project_supervisor = if req.origin_project.is_some() {
            Some(self.resolve_live_supervisor_authority().map_err(|error| {
                McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(format!(
                        "TASK UPDATE REJECTED: origin_project reassignment requires a live registered supervisor: {error:?}"
                    )),
                    data: None,
                }
            })?)
        } else {
            None
        };
        if let Some(origin_project) = origin_project.as_deref()
            && task.origin_project.as_deref() != Some(origin_project)
        {
            verify_origin_project_registered(&self.cas_root, origin_project)?;
        }
        // Validate before applying any ordinary task fields. The store repeats
        // this validation while holding its write lock, so a malformed patch
        // cannot corrupt an existing state even if another writer races us.
        if let Some(patch) = state_patch.as_ref() {
            if patch.as_object().is_some_and(|object| ["answered_blocker", "blocker_ask"].iter()
                .any(|key| object.get(*key).is_some_and(|value| !value.is_null())))
            {
                return Err(Self::error(ErrorCode::INVALID_PARAMS,
                    "TASK EXECUTION STATE REJECTED: blocker answers and asks are managed by authenticated coordination messages."));
            }
            if patch.as_object().is_some_and(|object| object.contains_key("qa_impact")) {
                return Err(McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from("TASK EXECUTION STATE REJECTED: qa_impact is managed by delivery park and QA dispatch; record journey dispositions in the QA ledger."),
                    data: None,
                });
            }
            if patch
                .as_object()
                .and_then(|object| object.get("blocked_hold"))
                .is_some_and(|hold| !hold.is_null())
            {
                return Err(McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(
                        "TASK EXECUTION STATE REJECTED: blocked_hold is managed by status transitions; supply null only to clear it.",
                    ),
                    data: None,
                });
            }
            let current = task_store
                .get_execution_state(&req.id)
                .map_err(|error| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!(
                        "Failed to read structured execution state: {error}"
                    )),
                    data: None,
                })?
                .unwrap_or_else(|| serde_json::json!({}));
            cas_types::merge_task_execution_state_patch(&current, patch).map_err(|error| {
                McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(format!(
                        "TASK EXECUTION STATE REJECTED: {error}. No state was changed."
                    )),
                    data: None,
                }
            })?;
        }
        let original_updated_at = task.updated_at;
        if proof_scope_fix {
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
                .map(|raw| crate::mcp::tools::types::validate_execution_note(Some(raw)))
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
                if let Some(reason) = super::lifecycle::close_ops::delivery_audit_text_rejection(reference) {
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
                ("state_patch", state_patch.is_some()),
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
                    .and_then(|target| super::repo_context::resolve_repo_context(&self.cas_root, target).ok())
            {
                let existing = cas_types::normalize_proof_targets(&task.proof_targets);
                let added: Vec<String> = effective_proof_targets.iter()
                    .filter(|target| !existing.contains(target)).cloned().collect();
                let repo = self.resolve_worker_worktree_path(&task, Some(&context)).ok().flatten()
                    .unwrap_or_else(|| context.repo_root.clone());
                if let Some(packages) = super::lifecycle::close_ops::receipts_cover_targets(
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
                    super::repo_context::declare_work_target(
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
            if !proof_targets_fix && !risk_fix && !methodology_fix
                && task.deliverables.work_target.as_ref() == corrected_target.as_ref()
                // A legacy unpinned base can resolve to its epic's lane.
                // Pinning that same raw branch repairs the effective target.
                && super::repo_context::effective_task_work_target(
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
                && super::lifecycle::close_ops::has_recorded_code_delivery(&task)
            {
                let context = task.deliverables.work_target.as_ref()
                    .or_else(|| task.deliverables.factory_branch_start.as_ref().map(|start| &start.work_target))
                    .ok_or_else(|| McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from("PROOF-SCOPE FIX REJECTED: no recorded work target to reconcile"), data: None,
                    })
                    .and_then(|target| super::repo_context::resolve_repo_context(&self.cas_root, target)
                        .map_err(|message| McpError { code: ErrorCode::INVALID_PARAMS, message: Cow::from(message), data: None }))?;
                Some(super::lifecycle::close_ops::retire_no_code_delivery_scope(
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
                    &mut execution_state_patch,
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
                && let Ok(context) = super::repo_context::resolve_repo_context(&self.cas_root, target)
                && let Some(merged_tip) = super::lifecycle::close_ops::observed_merged_delivery_tip(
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
            return Ok(update_result(&task, format!(
                "Corrected proof scope for task {}. Status: {}. Assignee: {}. {}",
                task.id,
                correction.status,
                task.assignee.as_deref().unwrap_or("unassigned"),
                format!("{result_target}{}", corrected_target.as_ref().map(|target|
                    crate::ops::fleet::auto_focus_target(&self.cas_root, &supervisor.id, &target.target_branch)
                ).unwrap_or_default()),
            )));
        }
        if req.status.as_deref().is_some_and(|status| {
            status.eq_ignore_ascii_case("cancelled") || status.eq_ignore_ascii_case("canceled")
        }) {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(
                    "TASK UPDATE REJECTED: status=cancelled cannot be set directly. Use task \
                     action=cancel with a non-empty reason so supervisor authority and the \
                     no-delivery audit outcome are recorded."
                        .to_string(),
                ),
                data: None,
            });
        }
        if task.status == TaskStatus::Cancelled && req.status.is_some() {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(format!(
                    "TASK UPDATE REJECTED: cancelled task {} may change status only through task \
                     action=reopen so supervisor authority is checked and terminal outcome state \
                     is cleared atomically.",
                    task.id
                )),
                data: None,
            });
        }
        if task.is_terminal() && req.status.is_some() {
            if task.status == TaskStatus::Closed
                && req
                    .blocked_by
                    .as_deref()
                    .is_some_and(|blocked_by| !blocked_by.trim().is_empty())
            {
                return Err(McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(format!(
                        "TASK UPDATE REJECTED: reopening a closed task {} cannot be combined \
                         with blocked_by. Use task action=reopen with a non-empty reason so \
                         supervisor authority and the attributed audit trail are recorded, then \
                         add blockers with a separate update call.",
                        task.id
                    )),
                    data: None,
                });
            }
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(format!(
                    "TASK UPDATE REJECTED: terminal task {} may change status only through task \
                     action=reopen with a non-empty reason so supervisor authority and the \
                     attributed audit trail are recorded atomically.",
                    task.id
                )),
                data: None,
            });
        }
        if req
            .status
            .as_deref()
            .is_some_and(|status| status.eq_ignore_ascii_case("closed"))
            && task.status != TaskStatus::Closed
            && task.task_type == TaskType::Gate
        {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(format!(
                    "GATE UPDATE REJECTED: task {} may close only through task action=close so live supervisor authority and a non-empty recorded DECISION note are checked atomically.",
                    task.id
                )),
                data: None,
            });
        }
        if req
            .status
            .as_deref()
            .is_some_and(|status| status.eq_ignore_ascii_case("closed"))
            && task.status != TaskStatus::Closed
            && let Err(message) = self.guard_direct_update_close_delivery_state(&task)
        {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(crate::gates::tag("G-86", message.to_string())),
                data: None,
            });
        }
        let stored_task = matches!(req.status.as_deref().map(str::parse::<TaskStatus>), Some(Ok(TaskStatus::Closed)))
            .then(|| task.clone());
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
            let remediation = match super::repo_context::inherited_work_target_from_epic(&epic) {
                Some(target) => format!(
                    "To repair the recorded delivery target, ask a live registered supervisor to run `{}task {}`. This invalidates the old proof; only after that recovery, re-link with `{}task action=dep_add id={} to_id={} dep_type=parent`.",
                    crate::mcp::tools::core::guidance::supervisor_prefix(),
                    serde_json::json!({
                        "action": "update", "id": task.id,
                        "target_branch": target.target_branch, "proof_scope_fix": true,
                        "reason": format!("retarget recorded delivery to epic {epic_id}")
                    }),
                    crate::mcp::tools::core::guidance::supervisor_prefix(),
                    task.id,
                    epic_id,
                ),
                None => format!(
                    "Ask a registered supervisor to run `{}task action=request_changes id={} reason=\"re-link recorded delivery to epic {}\"` and declare the epic work target before re-linking.",
                    crate::mcp::tools::core::guidance::supervisor_prefix(),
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
        if let Err(message) = super::lifecycle::proof_scope::guard_task_proof_scope(
            &self.cas_root,
            &task,
            super::lifecycle::proof_scope::ProofScopeOperation::TaskUpdate {
                request: &req,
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
        // Immutable proof-scope refusals above do not depend on caller
        // authority. For ordinary updates, only a normalized priority change
        // needs the worker restriction; notes and idempotent priority values
        // must not require a registered session or readable agent store.
        let mut triaged_labels = task.labels.clone();
        if let Some(labels) = req.labels.as_deref() {
            if labels.trim().is_empty() {
                // Clearing user labels cannot erase finding provenance or
                // promote a theoretical finding through the legacy default.
                let finding = triaged_labels.iter().any(|label| label == "from-finding");
                triaged_labels.clear();
                if finding {
                    triaged_labels.extend(["from-finding".into(), "reach:theoretical".into()]);
                }
            } else {
                let replacement: Vec<_> = labels.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
                // Replace user labels without erasing finding provenance or
                // omitted triage axes used to derive the finding's priority.
                triaged_labels.retain(|label| label == "from-finding"
                    || ["severity:", "reach:", "journey:"].iter().any(|axis| label.starts_with(axis)));
                for axis in ["severity:", "reach:", "journey:"] {
                    if replacement.iter().any(|label| label.starts_with(axis)) {
                        triaged_labels.retain(|label| !label.starts_with(axis));
                    }
                }
                for label in replacement {
                    if !triaged_labels.iter().any(|existing| existing == label) {
                        triaged_labels.push(label.to_owned());
                    }
                }
            }
        }
        let main_journeys = (req.labels.is_some() || req.priority.is_some())
            .then(|| crate::finding_triage::main_journeys_for_task(&self.cas_root, &task))
            .unwrap_or_default();
        if req.labels.is_some()
            && crate::finding_triage::has_undeclared_main_reach(&main_journeys, &triaged_labels)
        {
            // gate[G-161 update]: Finding main reach requires a declared live main journey
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(crate::gates::tag("G-161", format!(
                    "FINDING UPDATE REJECTED: reach:main requires journey:<id> naming a declared live main journey in the project's QA registry. Add the journey axis before retrying; no task fields were changed. Priority remains P{}.",
                    task.priority.0,
                ))),
                data: Some(serde_json::json!({
                    "rule_id": "finding_main_journey_required", "axis": "journey", "priority": task.priority.0,
                })),
            });
        }
        let derived_priority = if req.priority.is_some() || req.labels.is_some() {
            crate::finding_triage::normalize_labels(&main_journeys, &mut triaged_labels,
                &format!("{}\n{}", task.notes, req.notes.as_deref().unwrap_or_default()))
        } else { None };
        if let Some((requested, derived)) = req.priority.zip(derived_priority)
            && let Some(notice) = crate::finding_triage::priority_not_applied(
                &triaged_labels, Priority(requested.min(4) as i32), derived, task.priority)
        {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(format!(
                    "TASK PRIORITY UPDATE REJECTED: {notice}. No task fields were changed. Omit priority to apply the other fields, or update severity:, reach: and journey: labels to change the derived priority."
                )),
                data: Some(serde_json::json!({
                    "rule_id": "finding_priority_derived",
                    "requested_priority": requested,
                    "derived_priority": derived.0,
                    "priority": task.priority.0,
                    "labels": triaged_labels,
                    "applied_fields": [],
                })),
            });
        }
        let requested_priority = derived_priority.or_else(|| req.priority.map(|priority| Priority(priority.min(4) as i32)));
        let priority_changes = requested_priority.is_some_and(|priority| priority != task.priority);
        let mut retarget_rebind_event: Option<RetargetedSourceRebind> = None;
        let requested_status_is_nonterminal = req
            .status
            .as_deref()
            .and_then(|status| status.parse::<TaskStatus>().ok())
            .is_some_and(|status| !matches!(status, TaskStatus::Closed | TaskStatus::Cancelled));
        if priority_changes && (!task.is_terminal() || requested_status_is_nonterminal) {
            // Priority controls shared build admission. A worker cannot evade
            // this guard by reopening its task, and unavailable authority must
            // refuse the entire update before ordinary fields are changed.
            let caller_id = self.get_registered_agent_id_read_only().map_err(|error| {
                let reason = if error.code == ErrorCode::INVALID_REQUEST {
                    "priority changes require an already registered authenticated Cassy session"
                        .to_string()
                } else {
                    format!(
                        "could not verify an already registered authenticated Cassy session: {}",
                        error.message
                    )
                };
                Self::error(
                    error.code,
                    format!("TASK PRIORITY UPDATE REJECTED: {reason}"),
                )
            })?;
            let caller = self.open_agent_store()?.get(&caller_id).map_err(|error| {
                Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    format!("TASK PRIORITY UPDATE REJECTED: cannot read caller authority: {error}"),
                )
            })?;
            if caller.role == cas_types::AgentRole::Worker {
                return Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    crate::gates::tag("H-45", "TASK PRIORITY UPDATE REJECTED: workers cannot change priority on non-terminal tasks; a live registered supervisor must change it."),
                ));
            }
        }
        // Resolving an existing work target is necessary only when this call
        // changes its branch. Unrelated task fields (notably the first
        // external_ref proof on a parked no-code task) must not be rejected
        // merely because a stale code anchor is no longer resolvable.
        // cas-c85e: an explicit target in this same call outranks the
        // WorkTarget an epic move would otherwise inherit.
        let work_target_supplied = target_repo.is_some() || target_branch.is_some();
        let branch_only_target = if target_repo.is_none() {
            target_branch.map(|branch| branch_update_work_target(
                &self.cas_root, task.deliverables.work_target.as_ref(), branch,
            )).transpose().map_err(|message| McpError {
                code: ErrorCode::INVALID_PARAMS, message: Cow::from(message), data: None,
            })?
        } else { None };
        let prior_assignee = task.assignee.clone();
        let mut changes = Vec::new();
        if let Some(review_dispatch_id) = review_dispatch_update {
            task.review_dispatch_id = review_dispatch_id;
            changes.push("review_dispatch_id");
        }

        if let Some(origin_project) = origin_project {
            if task.origin_project.as_deref() != Some(origin_project.as_str()) {
                let previous = task
                    .origin_project
                    .as_deref()
                    .unwrap_or("unassigned legacy row");
                let audit = format!(
                    "[{}] DECISION: moved from {} to {} by {} (origin_project reassignment, cas-e0c5)",
                    chrono::Utc::now().format("%Y-%m-%d %H:%M"),
                    previous,
                    origin_project,
                    origin_project_supervisor
                        .as_ref()
                        .map(|supervisor| supervisor.name.as_str())
                        .unwrap_or("live supervisor"),
                );
                task.notes = if task.notes.is_empty() {
                    audit
                } else {
                    format!("{}\n\n{}", task.notes, audit)
                };
                task.origin_project = Some(origin_project);
                changes.push("origin_project");
            }
        }
        if let Some(title) = req.title {
            task.title = title;
            changes.push("title");
        }

        if let Some(notes) = req.notes {
            let timestamp = chrono::Utc::now().format("%Y-%m-%d %H:%M");
            let note_with_timestamp = format!("[{timestamp}] {notes}");
            if task.notes.is_empty() {
                task.notes = note_with_timestamp;
            } else {
                task.notes = format!("{}\n\n{}", task.notes, note_with_timestamp);
            }
            changes.push("notes");
        }

        if let Some(priority) = requested_priority {
            if priority != task.priority { changes.push("priority"); }
            task.priority = priority;
        }

        let previous_labels = if triaged_labels != task.labels {
            changes.push("labels");
            Some(std::mem::replace(&mut task.labels, triaged_labels))
        } else {
            None
        };

        if let Some(description) = req.description {
            task.description = description;
            changes.push("description");
        }

        if let Some(design) = req.design {
            task.design = design;
            changes.push("design");
        }

        if let Some(acceptance_criteria) = req.acceptance_criteria {
            task.acceptance_criteria = acceptance_criteria;
            changes.push("acceptance_criteria");
        }

        // cas-5c38 (GH #999): a demo_statement is what made many deliveries
        // user-facing. Clearing it (or declaring the task no-code) must not
        // leave a pending independent QA round that still gates the close.
        let demo_statement_cleared = req
            .demo_statement
            .as_deref()
            .is_some_and(|demo| demo.trim().is_empty())
            && !task.demo_statement.trim().is_empty();
        if let Some(demo_statement) = req.demo_statement {
            task.demo_statement = demo_statement;
            changes.push("demo_statement");
        }
        let was_no_code = crate::qa_pass::is_no_code(&task);

        if let Some(raw) = req.execution_note.as_deref() {
            let validated =
                crate::mcp::tools::types::validate_execution_note(Some(raw)).map_err(|msg| {
                    McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from(msg),
                        data: None,
                    }
                })?;
            task.execution_note = validated;
            changes.push("execution_note");
        }

        if let Some(door) = door_update {
            task.door = door;
            changes.push("door");
        }
        if req.risk.is_some() {
            task.risk = effective_risk;
            changes.push("risk");
        }
        if req.proof_targets.is_some() {
            task.proof_targets = effective_proof_targets;
            changes.push("proof_targets");
        }

        if let Some(external_ref) = req.external_ref {
            task.external_ref = Some(external_ref);
            changes.push("external_ref");
        }

        // Empty/absent depth is a no-op; an invalid value is rejected.
        if let Some(depth) = crate::mcp::tools::types::validate_depth(req.depth.as_deref())
            .map_err(|msg| McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(msg),
                data: None,
            })?
        {
            task.depth = depth;
            changes.push("depth");
        }

        if let Some(delivery_mode) = crate::mcp::tools::types::validate_delivery_mode(delivery_mode)
            .map_err(|msg| McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(msg),
                data: None,
            })?
        {
            task.delivery_mode = delivery_mode;
            changes.push("delivery_mode");
        }

        if target_repo.is_some() || target_branch.is_some() {
            let previous_target = task.deliverables.work_target.clone();
            if let Some(repo) = target_repo {
                task.deliverables.work_target = super::repo_context::declare_work_target(
                    &self.cas_root,
                    Some(repo),
                    target_branch,
                )
                .map_err(|message| McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(message),
                    data: None,
                })?;
            } else {
                task.deliverables.work_target = branch_only_target;
            }
            if task.deliverables.work_target != previous_target
                && let Some(target) = task.deliverables.work_target.as_ref()
                && let Some(base) = divergent_unparked_target(&self.cas_root, &task, target)
            {
                let agents = self.open_agent_store()?;
                let assignee = task.assignee.as_deref().unwrap_or_else(||
                    &task.deliverables.factory_branch_start.as_ref().expect("validated start").assignee);
                let worker = super::resolve_agent_identity(agents.as_ref(), assignee);
                let name = worker.as_ref().map_or(assignee, |worker| worker.name.as_str());
                let branch = format!("{}-retarget", crate::factory_isolation::worker_task_branch(name, &task.id));
                let reason = "Approve divergent unparked target migration while preserving the old lane";
                let target_update = serde_json::json!({
                    "action":"update", "id":task.id, "proof_scope_fix":true,
                    "target_branch":target.target_branch, "reason":reason,
                });
                let rebind = serde_json::json!({
                    "action":"rebind_branch", "id":task.id, "branch":branch, "reason":reason,
                });
                let prefix = self.guidance_prefix();
                let mut recovery = serde_json::json!({
                    "target_update":target_update, "branch":branch, "base":base, "rebind":rebind,
                });
                let prepare = if task.status == TaskStatus::Open {
                    recovery["start"] = serde_json::json!({"action":"start", "id":task.id});
                    format!("The assigned worker first runs `{prefix}task action=start id={}` on the unchanged old lane. ", task.id)
                } else { String::new() };
                return Err(McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(crate::gates::tag("G-151", format!(
                        "WORK TARGET MIGRATION REQUIRED: task {} has a recorded start outside {base}. No task fields were changed. Preserve its old branch and any dirty or foreign work; do not reset it. {prepare}A live supervisor runs `{prefix}task action=update id={} proof_scope_fix=true target_branch={} reason=\"<approval>\"`. Create a clean replacement branch `{branch}` from `{base}`, then the supervisor runs `{prefix}task action=rebind_branch id={} branch={branch} reason=\"<approval>\"` before the worker starts again. Rebind refuses dirty work or an old lane with unpreserved delivery.",
                        task.id, task.id, target.target_branch, task.id,
                    ))),
                    data: Some(serde_json::json!({
                        "rule_id":"unparked_target_base_migration",
                        "recovery":recovery,
                    })),
                });
            }
            // cas-7305: an explicit retarget off the parent epic's lane, such
            // as to trunk, is the task's own delivery authority, and
            // worktree_merge accepts it without allow_trunk. A target on the
            // epic's lane stays inherited, so it follows a lane rename (cas-1cc7).
            if let Some(target) = task.deliverables.work_target.as_ref()
                && let Some(epic) = task_store.get_parent_epic(&task.id).ok().flatten()
                && epic.effective_epic_branch().is_some_and(|lane| lane != target.target_branch)
                && epic.branch.as_deref() != Some(target.target_branch.as_str())
                && !(target.target_branch.starts_with("epic/")
                    && target.target_branch.ends_with(&format!("-{}", epic.id)))
            {
                task.deliverables.work_target_pinned = true;
            }
            refresh_epic_lane_binding(&mut task);
            changes.push("work_target");
        }

        // Track warnings to include in response
        let mut warnings: Vec<String> = Vec::new();
        if changes.contains(&"risk") || changes.contains(&"title") {
            warnings.extend(crate::factory_build_routing::platform_prefix_warning(&task.title, &task.risk));
        }
        let _source_admission = if req.assignee.as_deref().is_some_and(|assignee| !assignee.trim().is_empty())
            || changes.contains(&"external_ref")
            || (supervisor_override && task.external_ref.as_deref().and_then(crate::cloud::peer_claims::github_source_key).is_some())
        {
            let admission = self.task_source_admission_for(&task,
                supervisor_override.then_some(proof_scope_fix_reason.unwrap_or(""))).await?;
            if !admission.notice.is_empty() { warnings.push(admission.notice.clone()); }
            if let Some(grant) = &admission.override_grant {
                task.deliverables.source_claim_override = Some(grant.clone());
                task.notes.push_str(&admission.notice);
                changes.push("source_claim_override");
            }
            Some(admission)
        } else { None };
        let mut assignee_override_audit = None;

        if let Some(ref assignee_raw) = req.assignee {
            // cas-bf98: empty/whitespace = explicit clear (unassign). Must run
            // before factory session-id normalization — `Some("")` is still Some
            // and was previously stored as empty or remapped to a live worker.
            match normalize_assignee_update_value(assignee_raw) {
                None => {
                    task.assignee = None;
                    task.deliverables.split_takeover = None;
                    changes.push("assignee");
                }
                Some(assignee) => {
                    let assignment_status = req.status.as_deref()
                        .and_then(|status| status.parse::<TaskStatus>().ok())
                        .unwrap_or(task.status);
                    let canonical_assignee = self
                        .validate_task_assignee(
                            task_store.as_ref(),
                            &task,
                            &assignee,
                            assignment_status,
                            supervisor_override,
                            proof_scope_fix_reason,
                            &mut assignee_override_audit,
                            &mut warnings,
                        )
                        .map_err(|message| McpError {
                            code: ErrorCode::INVALID_PARAMS,
                            message: Cow::from(assignee_batch_abort(&requested_fields, message)),
                            data: None,
                        })?;

                    if assignment_changes {
                        crate::epic_design_review::ensure_staffing_allowed(&self.cas_root, &task.id)
                            .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error.to_string()))?;
                    }

                    // cas-e33f (GH #1004): a reassignment leaves the prior
                    // assignee's commits on their factory branch.
                    if let Some(prior) = task
                        .assignee
                        .clone()
                        .filter(|_| assignment_changes)
                    {
                        task.deliverables
                            .record_handoff_branch(&format!("factory/{prior}"));
                    }
                    task.assignee = Some(canonical_assignee);
                    if repair_review.artifact_id.is_some() {
                        task.notes.push_str(&repair_review.brief());
                        changes.push("notes");
                    }
                    task.deliverables.split_takeover = split_takeover.clone();
                    if let Some(audit) = assignee_override_audit.take() {
                        if !task.notes.is_empty() {
                            task.notes.push_str("\n\n");
                        }
                        task.notes.push_str(&audit);
                        changes.push("notes");
                    }
                    if let Some(authorization) = &split_takeover {
                        task.notes.push_str(&format!(
                            "\n[{}] DECISION: SPLIT OVERRIDE split={} worker={} supervisor={} reason={}",
                            chrono::Utc::now().format("%Y-%m-%d %H:%M"), authorization.split_id,
                            authorization.worker_id, authorization.supervisor_id,
                            authorization.reason.replace(['\n', '\r'], " "),
                        ));
                    }
                    changes.push("assignee");

                    // Gates are supervisor-owned decisions. Keep assignment
                    // available for coordination/audit, but warn when a
                    // registered worker receives one because that worker is
                    // intentionally barred from starting or closing it.
                    if task.task_type == TaskType::Gate
                        && self
                            .open_agent_store()
                            .ok()
                            .and_then(|store| store.list(None).ok())
                            .is_some_and(|agents| {
                                agents.iter().any(|agent| {
                                    agent.role == cas_types::AgentRole::Worker
                                        && task
                                            .assignee
                                            .as_deref()
                                            .is_some_and(|assignee| {
                                                agent.name.eq_ignore_ascii_case(assignee)
                                                    || agent.id.eq_ignore_ascii_case(assignee)
                                            })
                                })
                            })
                    {
                        warnings.push(format!(
                            "⚠️ Gate task assigned to worker '{}': Gates are supervisor-owned decisions; this worker cannot start or close it. Assign a supervisor or leave the Gate unassigned.",
                            task.assignee.as_deref().unwrap_or("unknown")
                        ));
                    }
                }
            }
        }

        // cas-cc74: epic_verification_owner is an authorized transfer, not a
        // free-form field. Unauthorized callers must not silently take over
        // owner-routed notifications / epic-close authorization.
        if let Some(owner_raw) = req.epic_verification_owner {
            let new_owner = match normalize_epic_verification_owner(&owner_raw) {
                Some(o) => o,
                None => {
                    return Err(McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from(
                            "epic_verification_owner transfer refused: target identity \
                             is empty/unknown after normalize (fail closed, cas-cc74). \
                             Pass a registered supervisor agent id or display name.",
                        ),
                        data: None,
                    });
                }
            };

            let current_norm = task
                .epic_verification_owner
                .as_deref()
                .and_then(normalize_epic_verification_owner);

            // Idempotent re-set of the same owner (after trim) is a no-op.
            if current_norm.as_deref() != Some(new_owner.as_str()) {
                let caller_id = self.get_agent_id().ok();
                let caller_name = std::env::var("CAS_AGENT_NAME").ok();
                let caller_session = std::env::var("CAS_SESSION_ID").ok();
                let caller_is_supervisor = crate::harness_policy::is_supervisor_from_env();

                if let Err(msg) = authorize_epic_owner_transfer_caller(
                    current_norm.as_deref(),
                    caller_id.as_deref(),
                    caller_name.as_deref(),
                    caller_session.as_deref(),
                    caller_is_supervisor,
                ) {
                    return Err(McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from(msg),
                        data: None,
                    });
                }
                if let Some(refusal) = crate::cloud::crown::lead_only_refusal(
                    &self.cas_root,
                    caller_id.as_deref(),
                    "epic_verification_owner transfer",
                ) {
                    return Err(Self::error(ErrorCode::INVALID_PARAMS, refusal));
                }

                // Target must resolve to a live supervisor/director identity.
                let agent_store = self.open_agent_store().map_err(|e| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!(
                        "epic_verification_owner transfer refused: cannot open agent \
                         store to validate target (fail closed, cas-cc74): {e}"
                    )),
                    data: None,
                })?;
                let agents = agent_store.list(None).map_err(|e| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!(
                        "epic_verification_owner transfer refused: cannot list agents \
                         to validate target (fail closed, cas-cc74): {e}"
                    )),
                    data: None,
                })?;
                let canonical_owner = if let Some(target) = find_agent_for_epic_owner(&agents, &new_owner) {
                    validate_epic_owner_target_agent(target, EPIC_OWNER_TARGET_STALE_SECS)
                        .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
                    target.id.clone()
                } else {
                    use crate::cloud::peers::{PeerDiscovery, discover_peers};
                    let discovery = discover_peers(&self.cas_root, caller_id.as_deref())
                        .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
                    let peer = match &discovery {
                        PeerDiscovery::Found { peers, .. } =>
                            crate::cloud::peer_mailbox::resolve_peer_target(peers, &new_owner)
                                .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?,
                        _ => None,
                    }.filter(|peer| peer.live && peer.own == Some(true))
                        .ok_or_else(|| Self::error(ErrorCode::INVALID_PARAMS, format!(
                            "epic_verification_owner transfer refused: target '{new_owner}' is not a live registered local supervisor or authenticated same-account supervisor of this project."
                        )))?;
                    peer.agent_id.clone()
                };
                let by_caller = caller_id
                    .as_deref()
                    .or(caller_name.as_deref())
                    .or(caller_session.as_deref())
                    .unwrap_or("<unknown>");
                let audit = epic_owner_transfer_audit_note(
                    current_norm.as_deref(),
                    &canonical_owner,
                    by_caller,
                );
                if task.notes.is_empty() {
                    task.notes = audit;
                } else {
                    task.notes = format!("{}\n\n{}", task.notes, audit);
                }

                task.epic_verification_owner = Some(canonical_owner);
                changes.push("epic_verification_owner");
            }
        }

        // cas-062d: track status transition for supervisor lifecycle push.
        let mut lifecycle_status_change: Option<(TaskStatus, TaskStatus)> = None;
        let mut direct_close_hook_evidence = None;
        let mut closing_report = super::lifecycle::report_proof::ReportGate::Exempt;
        if let Some(status_str) = req.status {
            use std::str::FromStr;
            let new_status =
                cas_types::TaskStatus::from_str(&status_str).map_err(|_| McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(format!(
                        "Invalid status: {status_str}. Valid: open, in_progress, closed, blocked, awaiting_merge"
                    )),
                    data: None,
                })?;
            if new_status == TaskStatus::InProgress && task.status != TaskStatus::InProgress {
                crate::epic_design_review::ensure_staffing_allowed(&self.cas_root, &task.id)
                    .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error.to_string()))?;
                if let Some(epic) = req.epic.as_deref().filter(|epic| !epic.trim().is_empty()) {
                    crate::epic_design_review::ensure_staffing_allowed(&self.cas_root, epic)
                        .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error.to_string()))?;
                }
            }
            if matches!(new_status, TaskStatus::InProgress | TaskStatus::Closed | TaskStatus::AwaitingMerge)
                && new_status != task.status
            {
                crate::phase_outcome::check(&self.cas_root, task_store.as_ref(), &task.id,
                    new_status != TaskStatus::InProgress)
                    .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
            }
            if new_status != task.status {
                lifecycle_status_change = Some((task.status, new_status));
            }
            let closing = new_status == TaskStatus::Closed && task.status != TaskStatus::Closed;
            let verification_on = closing && self.load_config().verification_enabled();
            if closing {
                use super::lifecycle::report_proof::{ReportGate, require_report_verdict};
                closing_report = match require_report_verdict(
                    &self.cas_root, verification_on, stored_task.as_ref().unwrap_or(&task), &task,
                ) {
                    Ok(gate @ (ReportGate::Exempt | ReportGate::Bound(_))) => gate,
                    Ok(_) => return Ok(Self::tool_error(crate::gates::tag("G-68", format!(
                        "VERIFICATION REQUIRED: task {} is a no-code report without an approved independent verdict for its current report, so update status=closed cannot close it. \
                         Use task action=close to request that review.",
                        task.id
                    )))),
                    Err(message) => return Ok(Self::tool_error(crate::gates::tag("G-68", message))),
                };
            }
            if closing
                && !closing_report.covered()
                && verification_on
                && task.depth != cas_types::TaskDepth::Light
                && crate::harness_policy::verification_required_for_task_type(task.task_type)
            {
                let dispatch =
                    cas_store::get_latest_verification_dispatch(&self.cas_root, &task.id).map_err(
                        |error| McpError {
                            code: ErrorCode::INTERNAL_ERROR,
                            message: Cow::from(format!(
                                "Failed to read exact verification dispatch: {error}"
                            )),
                            data: None,
                        },
                    )?;
                let verification = match dispatch.as_ref() {
                    Some(dispatch)
                        if dispatch.state == cas_types::VerificationDispatchState::Resolved =>
                    {
                        cas_store::get_verification_for_dispatch(&self.cas_root, &dispatch.id)
                            .map_err(|error| McpError {
                                code: ErrorCode::INTERNAL_ERROR,
                                message: Cow::from(format!(
                                    "Failed to read exact dispatch verdict: {error}"
                                )),
                                data: None,
                            })?
                    }
                    None => self
                        .open_verification_store()?
                        .get_latest_for_task(&task.id)
                        .map_err(|error| McpError {
                            code: ErrorCode::INTERNAL_ERROR,
                            message: Cow::from(format!(
                                "Failed to read legacy task verification: {error}"
                            )),
                            data: None,
                        })?
                        .filter(|row| row.dispatch_id.is_none()),
                    _ => None,
                };
                let required_verification_type =
                    super::lifecycle::close_ops::required_verification_type(task.task_type);
                let authorized = verification.as_ref().is_some_and(|row| {
                    matches!(
                        row.status,
                        cas_types::VerificationStatus::Approved
                            | cas_types::VerificationStatus::Skipped
                    ) && row.verification_type == required_verification_type
                        && match dispatch.as_ref() {
                            Some(dispatch) => {
                                !matches!(row.provenance, cas_types::VerificationProvenance::Legacy)
                                    && row.dispatch_id.as_deref() == Some(dispatch.id.as_str())
                            }
                            None => row.dispatch_id.is_none(),
                        }
                });
                if !authorized {
                    return Err(McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from(format!(
                            "VERIFICATION REQUIRED: update status=closed is gated only for task {} \
                             and requires a legitimate capability-bound verifier or registered \
                             supervisor verdict. Use task action=close to create or recover its \
                             explicit verification dispatch. Other tasks and mutations remain available.",
                            task.id
                        )),
                        data: None,
                    });
                }
            }
            if new_status == TaskStatus::Closed && task.status != TaskStatus::Closed {
                if let Err(message) = crate::qa_batch::ensure_deferred_close(&self.cas_root, &task, None, None) {
                    return Ok(Self::tool_error(crate::gates::tag("G-83", message)));
                }
                let parent_epic = task_store.get_parent_epic(&task.id).map_err(|error| {
                    Self::error(ErrorCode::INTERNAL_ERROR, format!("Failed to resolve effective task target: {error}"))
                })?;
                let effective_target = super::repo_context::effective_task_work_target(&task, parent_epic.as_ref());
                let close_repo_context = match effective_target.as_ref() {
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
                if let Some(context) = close_repo_context.as_ref() {
                    let worker_worktree = self
                        .resolve_worker_worktree_path(&task, Some(context))
                        .map_err(|message| McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from(message),
                        data: None,
                    })?;
                    direct_close_hook_evidence = Some(
                        super::lifecycle::close_ops::run_declared_pre_close_hook(
                            &task,
                            context,
                            worker_worktree.as_deref(),
                            None,
                            false,
                        )
                        .map_err(|message| McpError {
                            code: ErrorCode::INVALID_PARAMS,
                            message: Cow::from(crate::gates::tag("G-41", format!(
                                "PRE-CLOSE HOOK FAILED for task update status=closed: {message}"
                            ))),
                            data: None,
                        })?,
                    );
                }
                if let Err(message) = self.guard_direct_update_close_merge_state(
                    task_store.as_ref(),
                    &task,
                    close_repo_context.as_ref(),
                ) {
                    return Ok(Self::tool_error(crate::gates::tag("G-86", message.to_string())));
                }
            }
            if new_status != task.status {
                task.status = new_status;
                changes.push("status");
            }
        }

        // Captured before `req.epic` is consumed below — the blocked_by guard
        // (cas-d45f) needs to know the epic this same call is establishing.
        let epic_update_supplied = req.epic.is_some();
        let req_epic_for_blocker_guard: Option<String> = req
            .epic
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        // Handle epic association change
        if let Some(epic_id) = req.epic {
            let epic_id = epic_id.trim();
            let existing_parent_deps: Vec<Dependency> = task_store
                .get_dependencies(&req.id)
                .map_err(|e| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!("Failed to read dependencies: {e}")),
                    data: None,
                })?
                .into_iter()
                .filter(|dep| dep.dep_type == DependencyType::ParentChild)
                .collect();
            let previous_parent_ids: Vec<String> = existing_parent_deps
                .iter()
                .map(|dep| dep.to_id.clone())
                .collect();

            // Validate requested epic first so we don't drop existing relationships on failure.
            if !epic_id.is_empty() {
                match task_store.get(epic_id) {
                    Ok(epic_task) => {
                        if epic_task.task_type != TaskType::Epic {
                            return Err(McpError {
                                code: ErrorCode::INVALID_PARAMS,
                                message: Cow::from(format!(
                                    "Task {} is not an epic (type: {})",
                                    epic_id, epic_task.task_type
                                )),
                                data: None,
                            });
                        }
                    }
                    Err(_) => {
                        return Err(McpError {
                            code: ErrorCode::INVALID_PARAMS,
                            message: Cow::from(format!("Epic not found: {epic_id}")),
                            data: None,
                        });
                    }
                }
            }

            let replacement = if epic_id.is_empty() {
                None
            } else {
                Some(Dependency {
                    from_id: req.id.clone(),
                    to_id: epic_id.to_string(),
                    dep_type: DependencyType::ParentChild,
                    created_at: chrono::Utc::now(),
                    created_by: self.get_agent_id().ok(),
                })
            };
            // cas-c85e / cas-6fb6: the delivery target a move into this
            // epic implies, decided before any edge changes so a refusal
            // leaves the task graph untouched.
            let retarget = if !epic_id.is_empty() && !work_target_supplied {
                let epic_task = task_store.get(epic_id).map_err(|e| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!("Failed to reload epic {epic_id}: {e}")),
                    data: None,
                })?;
                let previous_parents: Vec<Task> = previous_parent_ids
                    .iter()
                    .filter(|id| id.as_str() != epic_id)
                    .filter_map(|id| task_store.get(id).ok())
                    .collect();
                super::repo_context::work_target_for_task_moved_into_epic(
                    &self.cas_root,
                    &task,
                    &epic_task,
                    &previous_parents,
                    || known_epics(task_store.as_ref()),
                )
                .filter(|target| task.deliverables.work_target.as_ref() != Some(target))
            } else {
                None
            };
            let source_rebind = if let Some(target) = retarget.as_ref() {
                validate_empty_source_retarget(
                    &self.cas_root,
                    &task,
                    target,
                    self.get_agent_id().map_err(|error| error.to_string()),
                )
                .map_err(|message| McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from(message),
                        data: None,
                    })?
            } else {
                None
            };
            // A parked or recorded delivery never reaches here: the guard
            // above refuses `epic=` for it with the proof_scope_fix route.
            let already_matches = match replacement.as_ref() {
                Some(dep) => {
                    existing_parent_deps.len() == 1 && existing_parent_deps[0].to_id == dep.to_id
                }
                None => existing_parent_deps.is_empty(),
            };
            if !already_matches {
                for dep in existing_parent_deps {
                    task_store
                        .remove_dependency(&req.id, &dep.to_id)
                        .map_err(|e| McpError {
                            code: ErrorCode::INTERNAL_ERROR,
                            message: Cow::from(format!(
                                "Failed to remove existing epic dependency: {e}"
                            )),
                            data: None,
                        })?;
                }
                if let Some(dep) = replacement.as_ref() {
                    task_store.add_dependency(dep).map_err(|e| McpError {
                        code: ErrorCode::INTERNAL_ERROR,
                        message: Cow::from(format!("Failed to add epic dependency: {e}")),
                        data: None,
                    })?;
                }
                changes.push("epic");
            }

            // cas-c85e (GH #997): moving a task into an epic must move its
            // delivery target too, exactly as dep_add parent-linking and
            // create under an epic do. Otherwise a task created on trunk keeps
            // its trunk WorkTarget and worktree_merge publishes straight to
            // trunk, bypassing the epic's PR/CI gate. Runs even when the edge
            // already exists so a task moved before this fix can be repaired
            // by repeating `epic=`. A distinct explicit target is kept.
            if let Some(target) = retarget {
                if let Some(audit) = source_rebind {
                    rebind_empty_source(&mut task, &target, &audit);
                    retarget_rebind_event = Some(audit);
                    changes.push("factory_branch_start");
                }
                task.deliverables.work_target = Some(target);
                changes.push("work_target");
            } else if !already_matches && !epic_id.is_empty() && !work_target_supplied
                && let Some(target) = task.deliverables.work_target.as_ref()
            {
                warnings.push(format!(
                    "Work target kept: {} @ {}.", target.repo_selector, target.target_branch,
                ));
            }
        }

        // cas-d45f (GH #98): honour `blocked_by` on update instead of silently
        // dropping it. Ordering is correctness-critical, so a supplied value
        // must either create the Blocks edge or fail loudly — never report
        // "No changes specified".
        if let Some(raw_blocked_by) = req.blocked_by.as_deref() {
            let mut blocker_ids: Vec<String> = Vec::new();
            for candidate in raw_blocked_by
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if !blocker_ids.iter().any(|existing| existing == candidate) {
                    blocker_ids.push(candidate.to_string());
                }
            }

            if blocker_ids.is_empty() {
                return Err(McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(format!(
                        "blocked_by was supplied but named no task IDs (got {raw_blocked_by:?}). \
                         Pass a comma-separated list of blocker task IDs, or use \
                         `dep_remove dep_type=blocks` to drop an existing blocker."
                    )),
                    data: None,
                });
            }

            if blocker_ids.iter().any(|id| id == &req.id) {
                return Err(McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(format!("Task {} cannot block itself.", req.id)),
                    data: None,
                });
            }

            let existing_deps = task_store.get_dependencies(&req.id).map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to read dependencies: {e}")),
                data: None,
            })?;

            // Same guard as create (cas-6009): a task must not be both a child
            // of and blocked by the same task.
            let effective_epic = req_epic_for_blocker_guard.clone().or_else(|| {
                existing_deps
                    .iter()
                    .find(|dep| dep.dep_type == DependencyType::ParentChild)
                    .map(|dep| dep.to_id.clone())
            });
            if let Some(epic) = effective_epic.as_deref()
                && blocker_ids.iter().any(|id| id == epic)
            {
                return Err(McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(format!(
                        "Task cannot be both a child of and blocked by the same task ({epic}). \
                         Use `blocked_by` for peer tasks only."
                    )),
                    data: None,
                });
            }

            // Validate every blocker BEFORE writing any edge. `add_dependency`
            // commits one row per call, so validating inside the write loop
            // would leave the earlier edges of a multi-ID list persisted while
            // the call reports failure.
            for blocker_id in &blocker_ids {
                task_store.get(blocker_id).map_err(|e| McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(format!("Blocker task not found: {blocker_id} ({e})")),
                    data: None,
                })?;
                if task_store
                    .would_create_cycle(&req.id, blocker_id)
                    .map_err(|e| McpError {
                        code: ErrorCode::INTERNAL_ERROR,
                        message: Cow::from(format!(
                            "Failed to check blocker {blocker_id} for a dependency cycle: {e}"
                        )),
                        data: None,
                    })?
                {
                    return Err(McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from(format!(
                            "Blocking task {} on {blocker_id} would create a dependency cycle.",
                            req.id
                        )),
                        data: None,
                    });
                }
            }

            for blocker_id in &blocker_ids {
                let already_present = existing_deps
                    .iter()
                    .any(|dep| dep.dep_type == DependencyType::Blocks && &dep.to_id == blocker_id);
                if already_present {
                    warnings.push(format!(
                        "Already blocked by {blocker_id} — dependency left unchanged."
                    ));
                    continue;
                }
                let dep = Dependency {
                    from_id: req.id.clone(),
                    to_id: blocker_id.clone(),
                    dep_type: DependencyType::Blocks,
                    created_at: chrono::Utc::now(),
                    created_by: Some("mcp".to_string()),
                };
                task_store.add_dependency(&dep).map_err(|e| McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(format!(
                        "Failed to add blocker {blocker_id} to task {}: {e}",
                        req.id
                    )),
                    data: None,
                })?;
            }
            changes.push("blocked_by");

            // A late blocking edge must re-arm a claimable task (same rule as
            // dep_add), otherwise the task stays claimable despite a blocker.
            // `get_blockers` already excludes closed blockers, so naming a
            // finished task leaves the status alone.
            //
            // The check deliberately runs against the status this call is
            // about to persist, including a status the same call requested:
            // `update status=in_progress blocked_by=<open task>` must not be
            // able to start work that is genuinely gated.
            let has_open_blocker = task_store
                .get_blockers(&req.id)
                .map_err(|e| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!(
                        "Blockers were added, but failed to evaluate them: {e}"
                    )),
                    data: None,
                })?
                .iter()
                .any(|blocker| blocker_ids.iter().any(|id| id == &blocker.id));
            if has_open_blocker {
                match task.status {
                    TaskStatus::Blocked => {}
                    TaskStatus::Open | TaskStatus::InProgress => {
                        let previous = lifecycle_status_change
                            .map(|(old, _)| old)
                            .unwrap_or(task.status);
                        task.status = TaskStatus::Blocked;
                        if previous == TaskStatus::Blocked {
                            lifecycle_status_change = None;
                        } else {
                            lifecycle_status_change = Some((previous, TaskStatus::Blocked));
                        }
                        if !changes.contains(&"status") {
                            changes.push("status");
                        }
                    }
                    other => {
                        // Delivery/close-side statuses are owned by the
                        // verification pipeline; surface the contradiction
                        // instead of silently rewriting it.
                        warnings.push(format!(
                            "Task {} now has an open blocker but its status ({other}) was left \
                             unchanged — resolve the blocker or correct the status explicitly.",
                            req.id
                        ));
                    }
                }
            }
        }

        // Holds are active structured state, never inferred from notes. An
        // explicit status=blocked request records a hold even if dependencies
        // also block the task; clearing those dependencies must preserve it.
        if explicit_open_status {
            set_execution_state_patch_field(&mut execution_state_patch, "answered_blocker", serde_json::Value::Null);
            set_execution_state_patch_field(
                &mut execution_state_patch,
                "blocked_hold",
                serde_json::Value::Null,
            );
        }
        if explicit_block_status && task.status == TaskStatus::Blocked {
            let who = self
                .get_agent_id()
                .unwrap_or_else(|_| "unknown".to_string());
            let hold = crate::mcp::tools::core::task::block_hold::explicit(
                explicit_block_reason.as_deref(),
                &who,
            );
            let value = serde_json::to_value(hold).map_err(|error| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!(
                    "Could not encode structured blocked hold: {error}"
                )),
                data: None,
            })?;
            set_execution_state_patch_field(
                &mut execution_state_patch,
                "blocked_hold",
                value,
            );
        }

        if let Some(patch) = execution_state_patch.as_ref() {
            let current = task_store
                .get_execution_state(&req.id)
                .map_err(|error| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!(
                        "Failed to read structured execution state before update: {error}"
                    )),
                    data: None,
                })?
                .unwrap_or_else(|| serde_json::json!({}));
            cas_types::merge_task_execution_state_patch(&current, patch).map_err(|error| {
                McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(format!(
                        "TASK EXECUTION STATE REJECTED: {error}. No state was changed."
                    )),
                    data: None,
                }
            })?;
            if !changes.contains(&"execution_state") {
                changes.push("execution_state");
            }
        }

        if let Some(batch) = staged_batch {
            let note = batch.as_ref().map(|batch| format!(
                "integration batch staged: {}@{} base={} delivery={} supervisor={}",
                batch.branch, batch.tip, batch.base, batch.delivered_head, batch.supervisor_id
            )).unwrap_or_else(|| "integration batch staging cleared by registered supervisor".into());
            task.deliverables.integration_batch = batch;
            changes.push("merged_into");
            if !task.notes.is_empty() { task.notes.push('\n'); }
            task.notes.push_str(&note);
        }

        if changes.is_empty() {
            return Ok(update_result(&task, "No changes specified".into()));
        }

        if let Some(evidence) = direct_close_hook_evidence {
            task.deliverables.pre_close_hook = Some(evidence);
        }

        task.updated_at = chrono::Utc::now();

        let lifecycle_actor = lifecycle_status_change.as_ref().map(|_| {
            self.get_agent_id()
                .ok()
                .and_then(|id| {
                    self.open_agent_store()
                        .ok()
                        .and_then(|s| s.get(&id).ok())
                        .map(|a| a.name)
                })
                .unwrap_or_else(|| "unknown".into())
        });
        // Snapshot before persisting ownership changes. A concurrent claim
        // must never turn this update into permission to revoke a new epoch.
        let lease_snapshot = if req.assignee.is_some() || explicit_block_status {
            let agents = self.open_agent_store()?;
            let lease = agents.get_lease(&req.id).map_err(|error| Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Cannot inspect task lease before update: {error}"),
            ))?;
            lease.map(|lease| (agents, lease))
        } else {
            None
        };
        // cas-ec74: adopt the store-owned stamp so the lifecycle occurrence
        // pushed below matches the persisted row.
        // Parent/dependency edits above can change which phase this transition
        // depends on. Re-evaluate against the final graph before persisting status.
        if let Some((_, status)) = lifecycle_status_change
            && matches!(status, TaskStatus::InProgress | TaskStatus::Closed | TaskStatus::AwaitingMerge)
        {
            crate::phase_outcome::check(&self.cas_root, task_store.as_ref(), &task.id,
                status != TaskStatus::InProgress)
                .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
        }
        // Fence queue repair until the old assignment and its lease have been
        // removed. Otherwise repair can start the just-unassigned cursor again.
        let prior_queue = if task.assignee != prior_assignee {
            match prior_assignee.as_deref() {
                Some(worker) => self.lock_assignment_queue(worker).await?,
                None => None,
            }
        } else {
            None
        };
        let written = if closing_report.covered() {
            #[cfg(test)]
            super::lifecycle::close_ops::lifecycle_race_hook::fire(&task.id);
            let current = task_store.get(&task.id).map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to update: {e}")),
                data: None,
            })?;
            #[cfg(test)]
            super::lifecycle::close_ops::lifecycle_race_hook::fire_before_cas(&task.id);
            // The report proof is rechecked on the write transaction's own
            // connection, so a revocation cannot land after the check.
            task_store.update_if_current_guarded(
                &task, &current,
                &|conn: &rusqlite::Connection| closing_report
                    .recheck(conn, stored_task.as_ref().unwrap_or(&task), &task, &current)
                    .map_err(|change| change.to_string()),
            )
        } else {
            task_store.update(&task)
        };
        if let Err(cas_store::StoreError::WriteGuardRefused(change)) = &written {
            return Ok(Self::tool_error(crate::gates::tag("G-68", format!(
                "VERIFICATION REQUIRED: task {} changed while this update was running ({change}), so update status=closed did not close it. \
                 Use task action=close to request a review of the current report.",
                task.id
            ))));
        }
        task.updated_at = written.map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to update: {e}")),
            data: None,
        })?;

        if let Some(audit) = retarget_rebind_event.as_ref() {
            record_source_rebind(&self.cas_root, &task.id, audit);
        }

        if let Some(previous) = previous_labels {
            crate::efficiency_facts::finding_reclassified(
                &self.cas_root, &task.id, &previous, &task.labels, chrono::Utc::now(),
            );
        }

        crate::epic_design_review::observe(&self.cas_root, &task.id)
            .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR,
                format!("Task updated, but epic design review trigger could not be evaluated: {error}")))?;

        if changes.contains(&"labels") {
            crate::quality_ledger::bug_labelled(
                &self.cas_root,
                &task.id,
                &task.title,
                task.task_type,
                &task.labels,
                None,
            );
        }

        if epic_update_supplied {
            match crate::cloud::epic_split::release_obsolete_claims_for_task(
                &self.cas_root,
                &req.id,
            ) {
                Ok(released) if released > 0 => warnings.push(format!(
                    "Released {released} obsolete split-derived Cloud claim(s) after retargeting."
                )),
                Ok(_) => {}
                Err(error) => warnings.push(format!(
                    "Task fields were updated, but split Cloud claim cleanup failed: {error}. Check the Cloud claim before starting the task."
                )),
            }
        }


        // cas-ea9c (GH #1005): an assignment attaches the GitHub issues the
        // task cites, so a worker without GitHub credentials reads them from
        // disk. Only a credentialed caller (supervisor or operator) fetches;
        // the fetch runs in the background and never delays the update.
        if task.assignee.is_some()
            && task.assignee != prior_assignee
            && !crate::harness_policy::is_worker_from_env()
        {
            crate::github_issue_attach::spawn_attach_cited_issues(&self.cas_root, &task);
            let notice = crate::finding_triage::staffing_notice(&self.cas_root, std::slice::from_ref(&task.id));
            if !notice.is_empty() { warnings.push(notice.trim().to_string()); }
            let release = super::lifecycle::epic_lane::published_release_note(&self.cas_root, task_store.as_ref(), &task);
            if !release.is_empty() { warnings.push(release.trim().to_string()); }
        }

        let qa_withdraw_reason = if demo_statement_cleared {
            Some("demo_statement cleared")
        } else if !was_no_code && crate::qa_pass::is_no_code(&task) {
            Some("task declared no-code")
        } else {
            None
        };
        if let Some(reason) = qa_withdraw_reason {
            // Only an unclaimed round: a reviewer already at work keeps it.
            // If the diff itself is user-facing, the next park or close
            // opens a fresh round from the paths.
            match cas_store::withdraw_open_qa_pass(
                &self.cas_root,
                &task.id,
                reason,
                false,
                chrono::Utc::now(),
            ) {
                Ok(Some(pass)) => {
                    let cancelled = self.cancel_withdrawn_qa_task(&pass, reason);
                    warnings.push(format!(
                        "Independent QA round {} (pass {}) for @{} withdrawn: {reason}.{cancelled}",
                        pass.round,
                        pass.id,
                        pass.head8(),
                    ));
                }
                Ok(None) => {}
                Err(error) => warnings.push(format!(
                    "⚠️ The pending independent QA round could not be withdrawn: {error}"
                )),
            }
        }

        if let Some(patch) = execution_state_patch.as_ref() {
            task_store
                .patch_execution_state(&req.id, patch)
                .map_err(|error| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!(
                        "Task fields updated, but structured execution state was not persisted: {error}"
                    )),
                    data: None,
                })?;
        }

        if let Some((agents, lease)) = lease_snapshot {
            let holder = agents.get(&lease.agent_id).ok();
            let holder_label = holder.as_ref()
                .map(|agent| format!("{} ({})", agent.name, lease.agent_id))
                .unwrap_or_else(|| lease.agent_id.clone());
            let same_holder = task.assignee.as_deref()
                .is_some_and(|assignee| assignee.eq_ignore_ascii_case(&lease.agent_id))
                || holder.as_ref().is_some_and(|holder| {
                    super::task_assignee_matches_agent(agents.as_ref(), task.assignee.as_deref(), holder)
                });
            let reassigned = req.assignee.is_some() && !same_holder;
            let yielding = explicit_block_status && task.status == TaskStatus::Blocked
                && self.get_registered_agent_id_read_only().ok().as_deref() == Some(lease.agent_id.as_str())
                && holder.as_ref().is_some_and(|holder| holder.role == cas_types::AgentRole::Worker);
            let supervisor_reassigned = reassigned && self.resolve_live_supervisor_authority().is_ok();
            if yielding || supervisor_reassigned {
                let reason = if yielding { "Worker yielded on blocked hold" } else { "Supervisor reassigned task" };
                match agents.release_lease_if_owner_epoch(&req.id, &lease.agent_id, lease.epoch, reason) {
                    Ok(true) => {
                        warnings.push(format!("Lease released from {holder_label}: {reason}."));
                        // Release only this holder's peer claim, never a receiver's
                        // claim established after the local lease was released.
                        if let Some(claims) = crate::cloud::peer_claims::PeerClaims::for_project(&self.cas_root) {
                            if let Err(error) = claims.release_own(&req.id, &lease.agent_id) {
                                warnings.push(format!("Previous holder's Cloud claim could not be released: {error}. Check the claim before the new assignee starts."));
                            }
                        }
                    }
                    Ok(false) => match agents.get_lease(&req.id) {
                        Ok(Some(current)) => warnings.push(format!(
                            "Lease retained by {} until {}: its generation changed during update; no replacement lease was revoked. Check ownership before starting.",
                            current.agent_id, current.expires_at.to_rfc3339(),
                        )),
                        Ok(None) => {},
                        Err(error) => warnings.push(format!("Lease generation changed during update; current holder could not be read: {error}. Check ownership before starting.")),
                    },
                    Err(error) => warnings.push(format!(
                        "Lease release from {holder_label} failed: {error}. Task fields were updated; check the lease before starting.",
                    )),
                }
            } else if reassigned || explicit_block_status {
                warnings.push(format!(
                    "Lease retained by {holder_label} until {}. Assignment/status changes did not release it; ask a live supervisor to reassign or transfer the task, or have the holder yield with status=blocked before starting.",
                    lease.expires_at.to_rfc3339(),
                ));
            }
        }

        if let Some((worker, lock)) = prior_queue.filter(|(worker, _)| {
            task.assignee.as_deref().is_none_or(|assignee| assignee != worker.name && assignee != worker.id)
        }) {
            match self.drop_from_locked_queue(&req.id, worker, lock, "assignment removed").await {
                Ok(Some(note)) => warnings.push(note),
                Ok(None) => {},
                Err(error) => warnings.push(format!("Assignment persisted but task queue cleanup failed: {}", error.message)),
            }
        }

        if task.status == TaskStatus::InProgress
            && (task.assignee != prior_assignee || lifecycle_status_change.is_some())
            && let Some(assignee) = task.assignee.as_deref()
            && let Ok(agents) = self.open_agent_store().and_then(|store| store.list(None)
                .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string())))
            && let Some((worker, _)) = assignment_agent(&agents, assignee)
            && let Some(notice) = crate::worker_sandbox_profile::refresh_worker_launch(&self.cas_root, worker, &task.id)
        {
            warnings.push(notice);
        }

        if task.assignee.is_some() && task.assignee != prior_assignee {
            let publication = super::lifecycle::epic_lane::assignment_branch_note(&self.cas_root, task_store.as_ref(), &task);
            if !publication.is_empty() { warnings.push(publication.trim().to_string()); }
            if let Err(error) = crate::task_assignment::enqueue(&self.cas_root, &task) {
                warnings.push(format!("Assignment persisted but dispatch could not be queued: {error}. Send the worker a coordination message."));
            }
        }

        // cas-062d: push blocked / closed transitions.
        if let Some((old_st, new_st)) = lifecycle_status_change {
            use crate::mcp::tools::core::task::lifecycle::supervisor_push::LifecycleTransition;
            let kind = match new_st {
                TaskStatus::Blocked => Some(LifecycleTransition::Blocked),
                TaskStatus::Closed => Some(LifecycleTransition::Closed),
                _ => None,
            };
            if let Some(kind) = kind {
                let actor = lifecycle_actor.as_deref().unwrap_or("unknown");
                let occurrence =
                    crate::mcp::tools::core::task::lifecycle::supervisor_push::occurrence_from_updated_at(
                        task.updated_at,
                    );
                if let Err(e) = self.push_task_lifecycle(
                    &req.id,
                    &task.title,
                    old_st,
                    new_st,
                    actor,
                    None,
                    kind,
                    &occurrence,
                ) {
                    use crate::mcp::tools::core::task::lifecycle::supervisor_push::{
                        lifecycle_push_failure_message, transition_key,
                    };
                    let key = transition_key(
                        &req.id,
                        old_st,
                        new_st,
                        std::env::var("CAS_FACTORY_SESSION").ok().as_deref(),
                        kind,
                        &occurrence,
                    );
                    return Err(Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        lifecycle_push_failure_message(&req.id, new_st, kind, &key, &e),
                    ));
                }
            }
        }

        if changes.contains(&"assignee") {
            let _ = crate::hooks::handlers::session_hygiene::append_factory_session_event(
                &self.cas_root,
                "task_assigned",
                &[
                    ("task_id", &req.id),
                    ("title", &task.title),
                    ("prior_assignee", prior_assignee.as_deref().unwrap_or("")),
                    ("assignee", task.assignee.as_deref().unwrap_or("")),
                ],
            );
        }

        // Build response message with warnings if any
        let mut response = format!("Updated task {}: {}", req.id, changes.join(", "));
        if !warnings.is_empty() {
            response = format!("{}\n\n{}", response, warnings.join("\n"));
        }
        if changes.contains(&"acceptance_criteria") {
            response.push_str(&crate::task_assignment::test_policy_note(&task.acceptance_criteria));
            response.push_str(&crate::task_assignment::acceptance_proof_warning(&task.acceptance_criteria));
        }
        if split_takeover.is_some() { response = crate::gates::override_tag("G-07", response); }
        if binding_override {response=crate::gates::override_tag("G-151",response);}

        Ok(update_result(&task, response))
    }
}

/// cas-6fb6: every epic in the store, for recognising a target that is some
/// epic's lane. Read only when cheaper inheritance checks do not decide.
pub(crate) fn known_epics(task_store: &dyn cas_store::TaskStore) -> Vec<Task> {
    task_store
        .list(None)
        .unwrap_or_default()
        .into_iter()
        .filter(|task| task.task_type == TaskType::Epic)
        .collect()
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
            prefix = crate::mcp::tools::core::guidance::supervisor_prefix(),
        ))),
        data: None,
    })
}

#[cfg(test)]
mod status_transition_tests {
    use super::*;
    use crate::mcp::tools::core::task::lifecycle::close_ops::{
        EpicCloseGateOutcome, run_epic_close_merge_gate,
    };
    use cas_types::{Agent, AgentRole, Priority, Task, TaskStatus, TaskType};
    use tempfile::TempDir;

    fn git(repo: &std::path::Path, args: &[&str]) -> String {
        let out = crate::bounded_process::Command::new("git")
            .args(args)
            .current_dir(repo)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }


    #[tokio::test]
    async fn finding_priority_stays_derived_and_the_reply_says_why_gh1636() {
        let temp = TempDir::new().unwrap();
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        let tasks = core.open_task_store().unwrap();
        tasks.init().unwrap();
        let agents = core.open_agent_store().unwrap();
        agents.init().unwrap();
        let sup = Agent::new_with_role("sup-id".into(), "sup".into(), AgentRole::Supervisor);
        agents.register(&sup).unwrap();
        core.set_agent_id_for_testing(sup.id);

        let mut task = Task::new("cas-finding-p".into(), "finding".into());
        task.priority = Priority(2);
        task.notes = "Repro: task update priority=1 keeps P2 while saving design".into();
        task.labels = vec!["from-finding".into(), "severity:broken".into(), "reach:secondary".into()];
        tasks.add(&task).unwrap();

        // GH #1781: mismatched priority rejects the whole mixed-field update.
        for requested in [1, 0] {
            let request: TaskUpdateRequest = serde_json::from_value(serde_json::json!({
                "id": task.id, "priority": requested, "labels": "incident", "design": "x",
            })).unwrap();
            let error = core.cas_task_update(Parameters(request)).await.expect_err("derived priority must refuse an override");
            assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
            let data = error.data.unwrap();
            assert_eq!(data["rule_id"], "finding_priority_derived");
            assert_eq!(data["requested_priority"], requested);
            assert_eq!(data["derived_priority"], 2);
            assert_eq!(data["applied_fields"], serde_json::json!([]));
            for axis in ["severity:broken", "reach:secondary"] {
                assert!(data["labels"].as_array().unwrap().contains(&serde_json::json!(axis)));
            }
            let stored = tasks.get(&task.id).unwrap();
            assert_eq!(stored.priority, task.priority);
            assert_eq!(stored.labels, task.labels);
            assert_eq!(stored.design, task.design);
            assert_eq!(stored.updated_at, task.updated_at);
        }
        // Retry without the conflicting field, then accept an agreeing value.
        for priority in [None, Some(2)] {
            let request: TaskUpdateRequest = serde_json::from_value(serde_json::json!({
                "id": task.id, "priority": priority, "labels": "incident", "design": "x",
            })).unwrap();
            let result = core.cas_task_update(Parameters(request)).await.unwrap();
            assert_eq!(result.structured_content.unwrap()["priority"], 2);
        }
        let stored = tasks.get(&task.id).unwrap();
        assert_eq!(stored.priority, Priority(2));
        assert!(stored.labels.iter().any(|l| l == "incident"));
        assert_eq!(stored.design, "x");
        let observations = || -> i64 {
            let db = rusqlite::Connection::open(temp.path().join("cas.db")).unwrap();
            if !db.table_exists(None, "efficiency_observations").unwrap() {
                return 0;
            }
            db.query_row(
                "SELECT count(*) FROM efficiency_observations WHERE kind='finding_judged_theoretical'
                 AND json_extract(payload,'$.task_id')=?1",
                [&task.id], |row| row.get(0),
            ).unwrap()
        };
        assert_eq!(observations(), 0);
        let theoretical: TaskUpdateRequest = serde_json::from_value(serde_json::json!({
            "id": task.id, "labels": "reach:theoretical",
        })).unwrap();
        core.cas_task_update(Parameters(theoretical)).await.unwrap();
        assert!(tasks.get(&task.id).unwrap().labels.iter().any(|label| label == "reach:theoretical"));
        assert_eq!(observations(), 1);
    }

    #[tokio::test]
    async fn worker_cannot_raise_priority_of_own_in_progress_task() {
        let temp = TempDir::new().unwrap();
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        let tasks = core.open_task_store().unwrap();
        tasks.init().unwrap();
        let agents = core.open_agent_store().unwrap();
        agents.init().unwrap();

        let mut worker = Agent::new_with_role(
            "priority-worker-id".into(),
            "priority-worker".into(),
            AgentRole::Worker,
        );
        worker.factory_session = Some("priority-session".into());
        agents.register(&worker).unwrap();
        let mut task = Task::new("cas-priority-worker".into(), "worker task".into());
        task.status = TaskStatus::InProgress;
        task.assignee = Some(worker.name.clone());
        task.priority = Priority::MEDIUM;
        tasks.add(&task).unwrap();
        agents
            .try_claim(&task.id, &worker.id, 3600, Some("working"))
            .unwrap();
        core.set_agent_id_for_testing(worker.id);

        let request: TaskUpdateRequest = serde_json::from_value(serde_json::json!({
            "id": task.id,
            "priority": 0,
        }))
        .unwrap();
        let error = core
            .cas_task_update(Parameters(request))
            .await
            .expect_err("a worker must not promote its active task");

        assert_eq!(tasks.get(&task.id).unwrap().priority, Priority::MEDIUM);

        // Taking the real update path back to Open must not unlock a P0
        // promotion before the worker starts its task again.
        let reopen: TaskUpdateRequest = serde_json::from_value(serde_json::json!({
            "id": task.id, "status": "open",
        }))
        .unwrap();
        core.cas_task_update(Parameters(reopen)).await.unwrap();
        assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::Open);
        let promotion: TaskUpdateRequest = serde_json::from_value(serde_json::json!({
            "id": task.id, "priority": 0,
        }))
        .unwrap();
        let result = core.cas_task_update(Parameters(promotion)).await;
        assert!(result.is_err(), "reopen -> P0 must be refused: {result:?}");
        assert_eq!(tasks.get(&task.id).unwrap().priority, Priority::MEDIUM);
    }

    #[tokio::test]
    async fn worker_cannot_promote_priority_when_starting_or_blocked() {
        let temp = TempDir::new().unwrap();
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        let tasks = core.open_task_store().unwrap();
        tasks.init().unwrap();
        let agents = core.open_agent_store().unwrap();
        agents.init().unwrap();
        let mut worker = Agent::new_with_role(
            "priority-transition-worker-id".into(),
            "priority-transition-worker".into(),
            AgentRole::Worker,
        );
        worker.factory_session = Some("priority-transition-session".into());
        agents.register(&worker).unwrap();
        core.set_agent_id_for_testing(worker.id);

        let mut starting = Task::new("cas-priority-starting".into(), "starting task".into());
        starting.assignee = Some("priority-transition-worker".into());
        starting.priority = Priority::MEDIUM;
        tasks.add(&starting).unwrap();
        let start_request: TaskUpdateRequest = serde_json::from_value(serde_json::json!({
            "id": starting.id,
            "status": "in_progress",
            "priority": 0,
        }))
        .unwrap();
        let start_error = core
            .cas_task_update(Parameters(start_request))
            .await
            .expect_err("a worker cannot combine task start with a priority promotion");

        let unchanged = tasks.get(&starting.id).unwrap();
        assert_eq!(unchanged.status, TaskStatus::Open);
        assert_eq!(unchanged.priority, Priority::MEDIUM);

        let mut blocked = Task::new("cas-priority-blocked".into(), "blocked task".into());
        blocked.status = TaskStatus::Blocked;
        blocked.assignee = Some("priority-transition-worker".into());
        blocked.priority = Priority::MEDIUM;
        tasks.add(&blocked).unwrap();
        let blocked_request: TaskUpdateRequest = serde_json::from_value(serde_json::json!({
            "id": blocked.id,
            "priority": 0,
        }))
        .unwrap();
        let blocked_error = core
            .cas_task_update(Parameters(blocked_request))
            .await
            .expect_err("a worker cannot promote priority while its task is blocked");

        let unchanged = tasks.get(&blocked.id).unwrap();
        assert_eq!(unchanged.status, TaskStatus::Blocked);
        assert_eq!(unchanged.priority, Priority::MEDIUM);

        // Cover every other non-terminal state without a combined status
        // update; those states were previously outside the priority guard.
        let mut failures = Vec::new();
        for status in [TaskStatus::Open, TaskStatus::AwaitingMerge] {
            let mut task = Task::new(format!("cas-priority-{status}"), "parked task".into());
            task.status = status;
            task.assignee = Some("priority-transition-worker".into());
            task.priority = Priority::MEDIUM;
            tasks.add(&task).unwrap();
            let request = serde_json::from_value(serde_json::json!({
                "id": task.id, "priority": 0, "title": "must not change",
            })).unwrap();
            let result = core.cas_task_update(Parameters(request)).await;
            let stored = tasks.get(&task.id).unwrap();
            if result.is_ok() || stored.priority != Priority::MEDIUM || stored.title != task.title {
                failures.push(format!("{status}: result={result:?}, priority={}, title={}", stored.priority.0, stored.title));
            }
        }
        assert!(failures.is_empty(), "non-terminal priority bypass: {}", failures.join("; "));
    }

    #[tokio::test]
    async fn unregistered_priority_reopen_refusal_names_priority_and_preserves_task() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = TempDir::new().unwrap();
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        let tasks = core.open_task_store().unwrap();
        tasks.init().unwrap();
        core.open_agent_store().unwrap().init().unwrap();

        let mut failures = Vec::new();
        for (status, status_name, refusal) in [
            (
                TaskStatus::Blocked,
                "blocked",
                "TASK PRIORITY UPDATE REJECTED",
            ),
            (
                TaskStatus::Closed,
                "closed",
                "TASK UPDATE REJECTED: terminal task",
            ),
        ] {
            let mut task = Task::new(
                format!("cas-priority-reopen-{status_name}"),
                "reopen with priority".into(),
            );
            task.status = status;
            task.priority = Priority::MEDIUM;
            tasks.add(&task).unwrap();

            let request = serde_json::from_value(serde_json::json!({
                "id": task.id,
                "status": "open",
                "priority": 0,
            }))
            .unwrap();
            let result = core.cas_task_update(Parameters(request)).await;
            let stored = tasks.get(&task.id).unwrap();
            match result {
                Err(error)
                    if error.message.contains(refusal)
                        && stored.status == status
                        && stored.priority == Priority::MEDIUM => {}
                Err(error) => failures.push(format!("{status_name}: {}", error.message)),
                Ok(response) => failures.push(format!(
                    "{status_name}: unexpectedly accepted {response:?}"
                )),
            }
        }
        assert!(
            failures.is_empty(),
            "priority reopen refusals: {}",
            failures.join("; ")
        );
    }

    #[tokio::test]
    async fn priority_update_refuses_unreadable_agent_store_before_mutating_task() {
        let temp = TempDir::new().unwrap();
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        let tasks = core.open_task_store().unwrap();
        tasks.init().unwrap();
        let agents = core.open_agent_store().unwrap();
        agents.init().unwrap();
        let worker = Agent::new_with_role(
            "unreadable-priority-worker".into(), "unreadable-worker".into(), AgentRole::Worker,
        );
        agents.register(&worker).unwrap();
        core.set_agent_id_for_testing(worker.id.clone());
        let mut task = Task::new("cas-priority-unreadable".into(), "original title".into());
        task.status = TaskStatus::InProgress;
        task.assignee = Some(worker.name);
        task.priority = Priority::MEDIUM;
        tasks.add(&task).unwrap();

        // A real SQLite read failure at the existing cached store boundary,
        // while the task store remains usable. No mock authority can grant it.
        rusqlite::Connection::open(temp.path().join("cas.db")).unwrap()
            .execute("ALTER TABLE agents RENAME TO unavailable_agents", []).unwrap();
        assert!(agents.get(&worker.id).is_err());
        let request = serde_json::from_value(serde_json::json!({
            "id": task.id, "priority": 0, "title": "must not change",
        })).unwrap();
        let result = core.cas_task_update(Parameters(request)).await;
        let stored = tasks.get(&task.id).unwrap();
        assert!(result.is_err(), "unreadable authority must refuse: {result:?}");
        assert_eq!(stored.priority, Priority::MEDIUM, "refusal must precede task writes");
        assert_eq!(stored.title, task.title);

        // Notes do not acquire priority authority just because a client sends
        // its current priority too. Compare the persisted, normalized value;
        // an out-of-range input still writes BACKLOG, not a new priority.
        for (priority, requested) in [
            (Priority::MEDIUM, None),
            (Priority::MEDIUM, Some(2_u8)),
            (Priority::BACKLOG, Some(u8::MAX)),
        ] {
            let mut current = tasks.get(&task.id).unwrap();
            current.priority = priority;
            tasks.update(&current).unwrap();
            let note = format!("progress with unchanged priority {requested:?}");
            let request = serde_json::from_value(serde_json::json!({
                "id": task.id, "priority": requested, "notes": note,
            }))
            .unwrap();
            core.cas_task_update(Parameters(request))
                .await
                .expect("an unchanged priority must not require readable authority");
            let stored = tasks.get(&task.id).unwrap();
            assert_eq!(stored.priority, priority);
            assert_eq!(stored.title, task.title);
            assert!(stored.notes.contains(&note));
        }
    }

    #[tokio::test]
    async fn supervisor_can_change_priority_of_in_progress_task() {
        let temp = TempDir::new().unwrap();
        let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
        let tasks = core.open_task_store().unwrap();
        tasks.init().unwrap();
        let agents = core.open_agent_store().unwrap();
        agents.init().unwrap();

        let worker = Agent::new_with_role(
            "priority-managed-worker-id".into(),
            "priority-managed-worker".into(),
            AgentRole::Worker,
        );
        agents.register(&worker).unwrap();
        let supervisor = Agent::new_with_role(
            "priority-supervisor-id".into(),
            "priority-supervisor".into(),
            AgentRole::Supervisor,
        );
        agents.register(&supervisor).unwrap();
        let mut task = Task::new("cas-priority-managed".into(), "managed task".into());
        task.status = TaskStatus::InProgress;
        task.assignee = Some(worker.name.clone());
        task.priority = Priority::MEDIUM;
        tasks.add(&task).unwrap();
        agents
            .try_claim(&task.id, &worker.id, 3600, Some("working"))
            .unwrap();
        core.set_agent_id_for_testing(supervisor.id);

        let request: TaskUpdateRequest = serde_json::from_value(serde_json::json!({
            "id": task.id,
            "priority": 0,
        }))
        .unwrap();
        core.cas_task_update(Parameters(request))
            .await
            .expect("a live supervisor can reprioritize active work");
        assert_eq!(tasks.get(&task.id).unwrap().priority, Priority::CRITICAL);
    }

    #[tokio::test]
    async fn task_update_rejects_terminal_status_changes_and_reopen_clears_factory_branch_anchor() {
        use futures::FutureExt;

        let _ambient = crate::test_env_guard::AmbientEnvRestore::set("CAS_AGENT_ROLE", "worker");
        for unwind in [false, true] {
            let result = std::panic::AssertUnwindSafe(task_update_reopen_fixture(unwind))
                .catch_unwind()
                .await;
            assert_eq!(result.is_err(), unwind);
            let _lock = crate::test_env_guard::test_env_lock();
            assert_eq!(
                std::env::var("CAS_AGENT_ROLE").as_deref(),
                Ok("worker"),
                "the actual update/reopen fixture must restore its caller's role (unwind={unwind})"
            );
        }
    }

    async fn task_update_reopen_fixture(unwind: bool) {
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        let temp = TempDir::new().unwrap();
        let repo = temp.path();
        git(repo, &["init", "-q", "-b", "main"]);
        git(repo, &["config", "user.email", "cas@example.com"]);
        git(repo, &["config", "user.name", "Cassy Test"]);
        std::fs::write(repo.join("base.rs"), "// base\n").unwrap();
        git(repo, &["add", "base.rs"]);
        git(repo, &["commit", "-q", "-m", "base"]);
        git(repo, &["checkout", "-q", "-b", "factory/worker"]);
        std::fs::write(repo.join("first.rs"), "// first close cycle\n").unwrap();
        git(repo, &["add", "first.rs"]);
        git(repo, &["commit", "-q", "-m", "first close cycle"]);
        let already_merged_anchor = git(repo, &["rev-parse", "HEAD"]);
        git(repo, &["checkout", "-q", "main"]);
        git(repo, &["merge", "-q", "--no-ff", "factory/worker"]);

        let cas_dir = temp.path().join(".cas");
        std::fs::create_dir_all(&cas_dir).unwrap();
        env.set("CAS_ROOT", &cas_dir);
        assert_eq!(crate::store::find_cas_root_from(repo).unwrap(), cas_dir);
        let core = CasCore::with_daemon(cas_dir, None, None);
        let store = core.open_task_store().unwrap();
        store.init().unwrap();
        let agent_store = core.open_agent_store().unwrap();
        agent_store.init().unwrap();
        agent_store
            .register(&Agent::new("supervisor-agent".into(), "supervisor".into()))
            .unwrap();
        core.set_agent_id_for_testing("supervisor-agent".into());

        let mut task = Task::new("cas-anchor".into(), "Anchored closed task".into());
        task.status = TaskStatus::Closed;
        task.terminal_outcome = Some(cas_types::TaskTerminalOutcome::Delivered);
        task.assignee = Some("worker".into());
        task.deliverables.factory_branch_anchor = Some(already_merged_anchor);
        task.deliverables.parked_branch = Some("factory/worker".into());
        store.add(&task).unwrap();

        for status in ["in_progress", "blocked"] {
            let req: TaskUpdateRequest = serde_json::from_value(serde_json::json!({
                "id": task.id,
                "status": status
            }))
            .unwrap();
            let error = core
                .cas_task_update(Parameters(req))
                .await
                .expect_err("generic update must not silently reopen a terminal task");

            assert_eq!(store.get("cas-anchor").unwrap().status, TaskStatus::Closed);
        }

        // The attributed supervisor-only reopen path remains the sanctioned
        // way to start a fresh close cycle.
        env.set("CAS_AGENT_ROLE", "supervisor");
        core.cas_task_reopen(Parameters(TaskReopenRequest {
            id: "cas-anchor".into(),
            reason: Some("delivery needs a fresh review cycle".into()),
        }))
        .await
        .unwrap();
        if unwind {
            panic!("exercise fixture restoration after the real reopen");
        }

        let updated = store.get("cas-anchor").unwrap();
        assert_eq!(updated.status, TaskStatus::Open);
        assert!(
            updated
                .notes
                .contains("actor=supervisor (supervisor-agent)")
        );
        assert!(
            updated
                .notes
                .contains("reason=delivery needs a fresh review cycle")
        );
        assert!(
            updated.deliverables.factory_branch_anchor.is_none(),
            "a Closed -> non-Closed transition must invalidate the prior close cycle's anchor"
        );
        assert_eq!(
            updated.terminal_outcome, None,
            "active work must not retain the prior terminal disposition"
        );

        git(repo, &["checkout", "-q", "factory/worker"]);
        std::fs::write(repo.join("rework.rs"), "// new unmerged work\n").unwrap();
        git(repo, &["add", "rework.rs"]);
        git(repo, &["commit", "-q", "-m", "new unmerged rework"]);

        let mut epic = Task::new("cas-epic".into(), "Parent epic".into());
        epic.task_type = TaskType::Epic;
        let close_req: TaskCloseRequest = serde_json::from_value(serde_json::json!({
            "id": epic.id
        }))
        .unwrap();
        let gate = run_epic_close_merge_gate(&epic, &close_req, "main", repo, &[updated]);
        assert!(
            matches!(gate, EpicCloseGateOutcome::Reject(_)),
            "after status-update rework, the epic gate must inspect the live branch and block; \
             got {gate:?}"
        );
    }
}

#[cfg(test)]
mod epic_owner_transfer_auth_tests {
    use super::*;
    use cas_types::{Agent, AgentRole, AgentStatus};

    fn agent(id: &str, name: &str, role: AgentRole, status: AgentStatus) -> Agent {
        let mut a = Agent::new(id.to_string(), name.to_string());
        a.role = role;
        a.status = status;
        a.last_heartbeat = chrono::Utc::now();
        a
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn peer_epic_owner_transfer_uses_project_directory_cas_90d3() {
        use wiremock::{Mock, MockServer, ResponseTemplate};
        use wiremock::matchers::{method, path};
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        env.set("CAS_AGENT_ROLE", "supervisor");
        let dir = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(dir.path()).unwrap();
        let core = CasCore::with_daemon(root.clone(), None, None);
        core.set_agent_id_for_testing("local".into());
        let agents = core.open_agent_store().unwrap();
        agents.register(&Agent::new_with_role("local".into(), "local".into(), AgentRole::Supervisor)).unwrap();
        let tasks = core.open_task_store().unwrap();
        let mut epic = cas_types::Task::new("cas-peer-train".into(), "Peer transfer".into());
        epic.task_type = cas_types::TaskType::Epic;
        epic.epic_verification_owner = Some("local".into());
        tasks.add(&epic).unwrap();
        let server = MockServer::start().await;
        std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='github.com/acme/owner-transfer'\n").unwrap();
        crate::cloud::CloudConfig {
            endpoint: server.uri(), token: Some("fixture-token".into()), ..Default::default()
        }.save_to_cas_dir(&root).unwrap();
        let row = |id: &str, role: &str, project: &str, user: &str, age: i64| serde_json::json!({
            "id": id, "name": id, "agent_type": "primary", "status": "active", "active_tasks": 0,
            "last_heartbeat": (chrono::Utc::now()-chrono::Duration::seconds(age)).to_rfc3339(),
            "machine_id": "peer-box", "user_id": user,
            "metadata": {"role":role,"canonical_id":project,"factory_session":"peer-session","hostname":"peer-box"}
        });
        let project = "github.com/acme/owner-transfer";
        Mock::given(method("GET")).and(path("/api/agents"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"agents":[
                row("local","supervisor",project,"account",0),
                row("remote-a","supervisor",project,"account",0),
                row("remote-b","supervisor",project,"account",0),
                row("foreign","supervisor","github.com/acme/other","account",0),
                row("teammate","supervisor",project,"other-account",0),
                row("worker","worker",project,"account",0),
                row("stale","supervisor",project,"account",600)
            ]}))).mount(&server).await;
        for (selector, canonical) in [("remote-a", "remote-a"), ("remote-b@peer-box", "remote-b")] {
            let request = serde_json::from_value(serde_json::json!({"id":epic.id,"epic_verification_owner":selector})).unwrap();
            let response = core.cas_task_update(Parameters(request)).await.unwrap();
            assert_ne!(response.is_error, Some(true), "{response:?}");
            assert_eq!(tasks.get(&epic.id).unwrap().epic_verification_owner.as_deref(), Some(canonical));
        }
        for selector in ["foreign", "teammate", "worker", "stale", "missing"] {
            let request = serde_json::from_value(serde_json::json!({"id":epic.id,"epic_verification_owner":selector})).unwrap();
            assert!(core.cas_task_update(Parameters(request)).await.is_err(), "{selector}");
            assert_eq!(tasks.get(&epic.id).unwrap().epic_verification_owner.as_deref(), Some("remote-b"));
        }
        assert_eq!(agents.list(None).unwrap().len(), 1);
    }

    #[test]
    fn test_bf98_normalize_assignee_empty_clears() {
        assert_eq!(normalize_assignee_update_value(""), None);
        assert_eq!(normalize_assignee_update_value("   \t  "), None);
        assert_eq!(
            normalize_assignee_update_value("  hv-scope  ").as_deref(),
            Some("hv-scope")
        );
        // Must never treat empty as a value that could session-id match.
        assert!(normalize_assignee_update_value("").is_none());
    }

    #[test]
    fn test_cc74_normalize_trims_and_rejects_empty() {
        assert_eq!(
            normalize_epic_verification_owner("  owner-id  ").as_deref(),
            Some("owner-id")
        );
        assert_eq!(normalize_epic_verification_owner(""), None);
        assert_eq!(normalize_epic_verification_owner("   \t  "), None);
    }

    #[test]
    fn test_cc74_unauthorized_caller_cannot_rewrite_owner() {
        let err = authorize_epic_owner_transfer_caller(
            Some("owner-id"),
            Some("other-id"),
            Some("other-name"),
            None,
            false,
        )
        .unwrap_err();
    }

    #[test]
    fn test_cc74_unknown_caller_identity_fail_closed() {
        let err = authorize_epic_owner_transfer_caller(Some("owner-id"), None, None, None, false)
            .unwrap_err();

        // Whitespace-only identity facets also count as unknown.
        let err_ws = authorize_epic_owner_transfer_caller(
            Some("owner-id"),
            Some("  "),
            Some(""),
            None,
            true, // even supervisor role without real identity fails
        )
        .unwrap_err();
    }

    #[test]
    fn test_cc74_current_owner_may_transfer() {
        assert!(
            authorize_epic_owner_transfer_caller(
                Some("owner-id"),
                Some("owner-id"),
                None,
                None,
                false,
            )
            .is_ok()
        );
        // Match by display name
        assert!(
            authorize_epic_owner_transfer_caller(
                Some("owner-sup"),
                None,
                Some("owner-sup"),
                None,
                false,
            )
            .is_ok()
        );
        // Match ignores surrounding whitespace on facets
        assert!(
            authorize_epic_owner_transfer_caller(
                Some("owner-id"),
                Some("  owner-id  "),
                None,
                None,
                false,
            )
            .is_ok()
        );
    }

    #[test]
    fn test_cc74_supervisor_may_transfer_or_claim_unset() {
        assert!(
            authorize_epic_owner_transfer_caller(
                Some("owner-id"),
                Some("other-sup"),
                None,
                None,
                true,
            )
            .is_ok()
        );
        assert!(
            authorize_epic_owner_transfer_caller(None, Some("sup-id"), None, None, true,).is_ok()
        );
    }

    #[test]
    fn test_cc74_non_supervisor_cannot_claim_unset_owner() {
        let err = authorize_epic_owner_transfer_caller(
            None,
            Some("worker-id"),
            Some("worker-1"),
            None,
            false,
        )
        .unwrap_err();
    }

    #[test]
    fn test_cc74_target_must_be_live_supervisor_identity() {
        let sup = agent(
            "sup-1",
            "bold-merlin",
            AgentRole::Supervisor,
            AgentStatus::Active,
        );
        assert!(validate_epic_owner_target_agent(&sup, EPIC_OWNER_TARGET_STALE_SECS).is_ok());

        let director = agent(
            "dir-1",
            "director",
            AgentRole::Director,
            AgentStatus::Active,
        );
        assert!(validate_epic_owner_target_agent(&director, EPIC_OWNER_TARGET_STALE_SECS).is_ok());

        let worker = agent("w-1", "worker-1", AgentRole::Worker, AgentStatus::Active);
        let err =
            validate_epic_owner_target_agent(&worker, EPIC_OWNER_TARGET_STALE_SECS).unwrap_err();
        assert!(
            err.contains("cas-cc74"),
            "worker target must fail: {err}"
        );

        let mut dead = agent(
            "sup-dead",
            "dead-sup",
            AgentRole::Supervisor,
            AgentStatus::Shutdown,
        );
        let err =
            validate_epic_owner_target_agent(&dead, EPIC_OWNER_TARGET_STALE_SECS).unwrap_err();

        dead.status = AgentStatus::Active;
        dead.last_heartbeat = chrono::Utc::now() - chrono::Duration::seconds(10_000);
        let err =
            validate_epic_owner_target_agent(&dead, EPIC_OWNER_TARGET_STALE_SECS).unwrap_err();
    }

    #[test]
    fn test_cc74_find_agent_by_id_or_name_unknown_fail_closed() {
        let agents = vec![
            agent(
                "sup-uuid",
                "OwnerSup",
                AgentRole::Supervisor,
                AgentStatus::Active,
            ),
            agent("w-uuid", "worker-1", AgentRole::Worker, AgentStatus::Active),
        ];
        assert_eq!(
            find_agent_for_epic_owner(&agents, "sup-uuid").map(|a| a.id.as_str()),
            Some("sup-uuid")
        );
        assert_eq!(
            find_agent_for_epic_owner(&agents, "ownersup").map(|a| a.id.as_str()),
            Some("sup-uuid")
        );
        assert!(find_agent_for_epic_owner(&agents, "missing").is_none());
        assert!(find_agent_for_epic_owner(&agents, "  ").is_none());
    }

    #[test]
    fn test_cc74_audit_note_records_transfer() {
        let note = epic_owner_transfer_audit_note(Some("old-owner"), "new-owner", "caller-1");
        assert!(
            note.contains("DECISION")
                && note.contains("old-owner")
                && note.contains("new-owner")
                && note.contains("caller-1")
                && note.contains("cas-cc74"),
            "audit note shape wrong: {note}"
        );
        let note_unset = epic_owner_transfer_audit_note(None, "new-owner", "sup");
        assert!(
            note_unset.contains("<unset>") && note_unset.contains("new-owner"),
            "unset previous must be explicit: {note_unset}"
        );
    }
}

#[cfg(test)]
mod assignment_freshness_branch_tests {
    use super::*;
    use crate::test_support::TestEnvGuard;
    use cas_types::{Dependency, DependencyType, Task, TaskType, WorkTarget};
    use tempfile::TempDir;

    fn open_store() -> (TempDir, std::sync::Arc<dyn cas_store::TaskStore>) {
        let temp = TempDir::new().unwrap();
        let cas_dir = temp.path().join(".cas");
        std::fs::create_dir_all(&cas_dir).unwrap();
        let store = crate::store::open_task_store(&cas_dir).expect("open task store");
        store.init().expect("init task store");
        (temp, store)
    }

    #[test]
    fn prefers_parent_epic_branch_over_unrelated_epic() {
        let (_tmp, store) = open_store();

        let mut epic_a = Task::new("cas-epica".into(), "Epic A".into());
        epic_a.task_type = TaskType::Epic;
        epic_a.branch = Some("epic/a".into());
        store.add(&epic_a).unwrap();

        let mut epic_b = Task::new("cas-epicb".into(), "Epic B".into());
        epic_b.task_type = TaskType::Epic;
        epic_b.branch = Some("epic/z-last".into());
        store.add(&epic_b).unwrap();

        let child = Task::new("cas-childa".into(), "Child of A".into());
        store.add(&child).unwrap();
        store
            .add_dependency(&Dependency::new(
                child.id.clone(),
                epic_a.id.clone(),
                DependencyType::ParentChild,
            ))
            .unwrap();

        let branch = resolve_assignment_freshness_branch(store.as_ref(), &child);
        assert_eq!(
            branch.as_deref(),
            Some("epic/a"),
            "must use parent epic A branch, not concurrent epic B"
        );
        assert_ne!(branch.as_deref(), Some("epic/z-last"));
    }

    #[test]
    fn epic_task_uses_own_branch() {
        let (_tmp, store) = open_store();
        let mut epic = Task::new("cas-epic1".into(), "Epic".into());
        epic.task_type = TaskType::Epic;
        epic.branch = Some("epic/self".into());
        store.add(&epic).unwrap();

        let branch = resolve_assignment_freshness_branch(store.as_ref(), &epic);
        assert_eq!(branch.as_deref(), Some("epic/self"));
    }

    #[test]
    fn standalone_task_without_focus_returns_none() {
        let _env = TestEnvGuard::with_optional_vars(&[("CAS_FACTORY_SESSION", None)]);
        let (_tmp, store) = open_store();
        let task = Task::new("cas-solo".into(), "Standalone".into());
        store.add(&task).unwrap();

        let branch = resolve_assignment_freshness_branch(store.as_ref(), &task);
        assert_eq!(
            branch, None,
            "no parent epic and no focus pin → None (caller uses base/main)"
        );
    }

    #[test]
    fn declared_work_target_beats_parent_epic_and_focus_pin() {
        let session = format!("test-focus-{}", std::process::id());
        let _env =
            TestEnvGuard::with_optional_vars(&[("CAS_FACTORY_SESSION", Some(session.as_str()))]);
        let (_tmp, store) = open_store();

        let mut parent = Task::new("cas-parent".into(), "Parent Epic".into());
        parent.task_type = TaskType::Epic;
        parent.branch = Some("epic/parent".into());
        store.add(&parent).unwrap();

        let mut focused = Task::new("cas-focused".into(), "Focused Epic".into());
        focused.task_type = TaskType::Epic;
        focused.branch = Some("epic/focused".into());
        store.add(&focused).unwrap();

        let mut task = Task::new("cas-solof".into(), "Declared delivery".into());
        task.deliverables.work_target = Some(WorkTarget {
            repo_selector: "remote:example.invalid/acme/cas".into(),
            target_branch: "main".into(),
        });
        store.add(&task).unwrap();
        store
            .add_dependency(&Dependency::new(
                task.id.clone(),
                parent.id.clone(),
                DependencyType::ParentChild,
            ))
            .unwrap();

        // Write session metadata with pinned focus on epic A.
        let meta_path = crate::ui::factory::metadata_path(&session);
        if let Some(parent) = meta_path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let meta = serde_json::json!({
            "name": session,
            "created_at": "2026-07-21T00:00:00Z",
            "daemon_pid": 1,
            "socket_path": "/tmp/test.sock",
            "supervisor": { "name": "sup", "pid": null },
            "workers": [],
            "epic_id": null,
            "pinned_epic_id": "cas-focused",
            "project_dir": null
        });
        std::fs::write(&meta_path, meta.to_string()).unwrap();
        let branch = resolve_assignment_freshness_branch(store.as_ref(), &task);
        let _ = std::fs::remove_file(&meta_path);

        assert_eq!(
            branch.as_deref(),
            Some("main"),
            "the declared WorkTarget is the delivery contract; neither parent nor focus may override it"
        );
    }
}

#[cfg(test)]
mod epic_move_work_target_tests {
    //! cas-c85e (GH #997): `task update epic=` moves the delivery target with
    //! the task, so worktree_merge never inherits a stale trunk target.
    use super::*;
    use cas_types::{Dependency, DependencyType, Task, TaskStatus, TaskType, WorkTarget};
    use tempfile::TempDir;

    const REPO: &str = "project:cas-c85e";

    fn target(branch: &str) -> WorkTarget {
        WorkTarget {
            repo_selector: REPO.into(),
            target_branch: branch.into(),
        }
    }

    fn epic(id: &str, lane: &str) -> Task {
        let mut epic = Task::new(id.into(), format!("epic {lane}"));
        epic.task_type = TaskType::Epic;
        epic.branch = Some(lane.into());
        epic.deliverables.work_target = Some(target("main"));
        epic
    }

    fn git(repo: &std::path::Path, args: &[&str]) -> String {
        let output = crate::bounded_process::Command::new("git")
            .args(["-c", "user.name=test", "-c", "user.email=test@example.invalid"])
            .args(args)
            .current_dir(repo)
            .output()
            .expect("run git");
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    async fn move_into(core: &CasCore, task_id: &str, epic_id: &str) {
        let req: TaskUpdateRequest = serde_json::from_value(serde_json::json!({
            "id": task_id,
            "epic": epic_id,
        }))
        .unwrap();
        core.cas_task_update(Parameters(req))
            .await
            .unwrap_or_else(|error| panic!("move {task_id} into {epic_id}: {}", error.message));
    }

    fn branch_of(store: &std::sync::Arc<dyn cas_store::TaskStore>, id: &str) -> String {
        store
            .get(id)
            .unwrap()
            .deliverables
            .work_target
            .expect("task keeps a WorkTarget")
            .target_branch
    }

    #[tokio::test]
    async fn epic_move_rebinds_a_pinned_previous_lane_and_reports_a_distinct_target_cas_0ef5() {
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        env.set("CAS_AGENT_ROLE", "supervisor");
        let root = TempDir::new().unwrap();
        let core = CasCore::with_daemon(root.path().to_path_buf(), None, None);
        let store = core.open_task_store().unwrap();
        store.init().unwrap();
        store.add(&epic("cas-0ef5-old", "epic/old")).unwrap();
        store.add(&epic("cas-0ef5-new", "epic/new")).unwrap();
        let mut legacy = epic("cas-0ef5-legacy", "epic/legacy");
        legacy.deliverables.work_target = None;
        store.add(&legacy).unwrap();
        let mut failures = Vec::new();
        for (id, parent, pinned, branch, status, expected) in [
            ("cas-0ef5-pinned", "cas-0ef5-old", true, "epic/old", TaskStatus::Open, "epic/new"),
            ("cas-0ef5-inherited", "cas-0ef5-old", false, "epic/old", TaskStatus::InProgress, "epic/new"),
            ("cas-0ef5-distinct", "cas-0ef5-old", true, "release/selected", TaskStatus::Blocked, "release/selected"),
            ("cas-0ef5-branch-only", "cas-0ef5-legacy", true, "epic/legacy", TaskStatus::Open, "epic/new"),
        ] {
            let mut task = Task::new(id.into(), "Move between release trains".into());
            task.status = status;
            task.deliverables.work_target = Some(target(branch));
            task.deliverables.work_target_pinned = pinned;
            task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
                work_target: target(branch), assignee: "prior-worker".into(),
                branch: "factory/prior-worker".into(), base_sha: "a".repeat(40),
            });
            store.add(&task).unwrap();
            store.add_dependency(&Dependency::new(
                id.into(), parent.into(), DependencyType::ParentChild,
            )).unwrap();
            let response = core.cas_task_update(Parameters(serde_json::from_value(
                serde_json::json!({"id":id,"epic":"cas-0ef5-new"}),
            ).unwrap())).await.unwrap();
            assert_ne!(response.is_error, Some(true), "{response:?}");
            let moved = store.get(id).unwrap();
            let actual = moved.deliverables.work_target.as_ref().unwrap();
            if actual != &target(expected) {
                failures.push(format!("{id}: expected {}, got {}", expected, actual.target_branch));
            }
            assert_eq!(parent_of(&store, id), vec!["cas-0ef5-new".to_string()]);
            assert_eq!(moved.deliverables.factory_branch_start, task.deliverables.factory_branch_start);
            if branch == expected {
                let reply = response.content.iter().filter_map(|c| c.as_text())
                    .map(|c| c.text.as_str()).collect::<String>();
                if !reply.contains(branch) {
                    failures.push(format!("{id}: preserved branch {branch} absent from reply"));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[tokio::test]
    async fn update_epic_moves_work_target_to_epic_lane_but_keeps_explicit_pin_cas_c85e() {
        let root = TempDir::new().unwrap();
        let core = CasCore::with_daemon(root.path().to_path_buf(), None, None);
        let store = core.open_task_store().unwrap();
        store.init().unwrap();
        store.add(&epic("cas-c85e-epica", "epic/a")).unwrap();
        store.add(&epic("cas-c85e-epicb", "epic/b")).unwrap();

        // The GH #997 shape: created standalone on trunk, then moved.
        let mut trunk_task = Task::new("cas-c85e-trunk".into(), "created on main".into());
        trunk_task.deliverables.work_target = Some(target("main"));
        store.add(&trunk_task).unwrap();
        move_into(&core, &trunk_task.id, "cas-c85e-epica").await;
        assert_eq!(
            branch_of(&store, &trunk_task.id),
            "epic/a",
            "a task moved into an epic must deliver on the epic lane, not main"
        );

        // Moving between epics carries the inherited lane along.
        move_into(&core, &trunk_task.id, "cas-c85e-epicb").await;
        assert_eq!(branch_of(&store, &trunk_task.id), "epic/b");

        // A task with no target at all inherits too.
        let bare = Task::new("cas-c85e-bare".into(), "no target".into());
        store.add(&bare).unwrap();
        move_into(&core, &bare.id, "cas-c85e-epica").await;
        assert_eq!(branch_of(&store, &bare.id), "epic/a");

        // An explicit distinct lane is operator authority and stays.
        let mut pinned = Task::new("cas-c85e-pinned".into(), "release pin".into());
        pinned.deliverables.work_target = Some(target("release/operator-selected"));
        store.add(&pinned).unwrap();
        move_into(&core, &pinned.id, "cas-c85e-epica").await;
        assert_eq!(
            branch_of(&store, &pinned.id),
            "release/operator-selected",
            "an explicit non-default target must not be overwritten"
        );
    }

    #[tokio::test]
    async fn assigned_started_epic_moves_rebind_only_unchanged_empty_source() {
        let _env = crate::test_support::TestEnvGuard::temp_home();
        let repo = TempDir::new().unwrap();
        git(repo.path(), &["init", "-q", "-b", "main"]);
        std::fs::create_dir_all(repo.path().join(".cas")).unwrap();
        std::fs::write(
            repo.path().join(".cas/config.toml"),
            "[project]\ncanonical_id = \"cas-c85e\"\n\n[factory]\nepic_base_branch = \"main\"\n",
        ).unwrap();
        git(repo.path(), &["commit", "--allow-empty", "-qm", "seed"]);
        let base = git(repo.path(), &["rev-parse", "HEAD"]);
        git(repo.path(), &["branch", "epic/old", &base]);
        git(repo.path(), &["branch", "epic/new", &base]);
        let empty_lane = "factory/real-worker-empty";
        let nonempty_lane = "factory/real-worker-nonempty";
        git(repo.path(), &["branch", empty_lane, &base]);
        git(repo.path(), &["checkout", "-q", "-b", nonempty_lane, "main"]);
        std::fs::write(repo.path().join("delivery.rs"), "pub fn delivered() {}\n").unwrap();
        git(repo.path(), &["add", "delivery.rs"]);
        git(repo.path(), &["commit", "-qm", "fix: delivered work"]);
        git(repo.path(), &["checkout", "-q", "main"]);

        let core = CasCore::with_daemon(repo.path().join(".cas"), None, None);
        core.set_agent_id_for_testing("real-supervisor".into());
        let store = core.open_task_store().unwrap();
        store.init().unwrap();
        store.add(&epic("cas-c85e-old", "epic/old")).unwrap();
        store.add(&epic("cas-c85e-new", "epic/new")).unwrap();

        for (id, lane, delivered, assignee) in [
            ("cas-c85e-empty-start", empty_lane, false, Some("real-worker")),
            ("cas-c85e-nonempty-start", nonempty_lane, true, Some("real-worker")),
            ("cas-c85e-unassigned-empty-start", empty_lane, false, None),
        ] {
            let mut task = Task::new(id.into(), "started retarget".into());
            task.status = TaskStatus::InProgress;
            task.assignee = assignee.map(str::to_string);
            task.deliverables.work_target = Some(target("epic/old"));
            let original_start = cas_types::FactoryBranchStart {
                work_target: target("epic/old"),
                assignee: "real-worker".into(),
                branch: lane.into(),
                base_sha: base.clone(),
            };
            task.deliverables.factory_branch_start = Some(original_start.clone());
            store.add(&task).unwrap();
            store.add_dependency(&Dependency::new(
                id.into(), "cas-c85e-old".into(), DependencyType::ParentChild,
            )).unwrap();

            move_into(&core, id, "cas-c85e-new").await;
            let moved = store.get(id).unwrap();
            assert_eq!(branch_of(&store, id), "epic/new");
            let start = moved.deliverables.factory_branch_start.as_ref().unwrap();
            if delivered || assignee.is_none() {
                assert_eq!(start, &original_start, "source without eligible rebinding keeps its original start");
                assert!(!moved.notes.contains("DELIVERY BRANCH REBOUND"));
            } else {
                assert_eq!(start.work_target, target("epic/new"));
                assert!(moved.notes.contains("DELIVERY BRANCH REBOUND"));
            }
        }
    }

    async fn add_parent(core: &CasCore, task_id: &str, epic_id: &str) -> Result<(), String> {
        let req: DependencyRequest = serde_json::from_value(serde_json::json!({
            "from_id": task_id,
            "to_id": epic_id,
            "dep_type": "parent",
        }))
        .unwrap();
        core.cas_task_dep_add(Parameters(req))
            .await
            .map(|_| ())
            .map_err(|error| error.message.to_string())
    }

    fn parent_of(store: &std::sync::Arc<dyn cas_store::TaskStore>, id: &str) -> Vec<String> {
        store
            .get_dependencies(id)
            .unwrap()
            .into_iter()
            .filter(|dep| dep.dep_type == DependencyType::ParentChild)
            .map(|dep| dep.to_id)
            .collect()
    }

    /// cas-6fb6: the 17 cas-f29b moves that kept their old epic lane. The
    /// old parent edge was already gone (cas-8f1b: dep_remove first), or the
    /// old epic carried only a branch. Either way the old lane follows the
    /// task to the new epic; a release pin no epic owns stays.
    #[tokio::test]
    async fn re_parenting_moves_a_target_on_another_epics_lane_cas_6fb6() {
        let root = TempDir::new().unwrap();
        let core = CasCore::with_daemon(root.path().to_path_buf(), None, None);
        let store = core.open_task_store().unwrap();
        store.init().unwrap();
        store.add(&epic("cas-6fb6-old", "epic/old")).unwrap();
        let mut branch_only = Task::new("cas-6fb6-c4d3".into(), "epic with a branch only".into());
        branch_only.task_type = TaskType::Epic;
        branch_only.branch = Some("epic/c4d3".into());
        store.add(&branch_only).unwrap();
        store.add(&epic("cas-6fb6-new", "epic/new")).unwrap();

        // The old parent edge was removed before the move.
        let mut orphaned = Task::new("cas-6fb6-orphan".into(), "edge already removed".into());
        orphaned.deliverables.work_target = Some(target("epic/old"));
        store.add(&orphaned).unwrap();
        move_into(&core, &orphaned.id, "cas-6fb6-new").await;
        assert_eq!(branch_of(&store, &orphaned.id), "epic/new");

        // The old epic has a branch but no WorkTarget, and the edge exists.
        let mut on_c4d3 = Task::new("cas-6fb6-lane".into(), "on a branch-only epic".into());
        on_c4d3.deliverables.work_target = Some(target("epic/c4d3"));
        store.add(&on_c4d3).unwrap();
        store
            .add_dependency(&Dependency::new(on_c4d3.id.clone(), branch_only.id.clone(), DependencyType::ParentChild))
            .unwrap();
        move_into(&core, &on_c4d3.id, "cas-6fb6-new").await;
        assert_eq!(branch_of(&store, &on_c4d3.id), "epic/new");
        assert_eq!(parent_of(&store, &on_c4d3.id), vec!["cas-6fb6-new".to_string()]);

        // dep_add parent follows the same rule.
        let mut via_dep_add = Task::new("cas-6fb6-dep".into(), "parent-linked".into());
        via_dep_add.deliverables.work_target = Some(target("epic/old"));
        store.add(&via_dep_add).unwrap();
        add_parent(&core, &via_dep_add.id, "cas-6fb6-new").await.unwrap();
        assert_eq!(branch_of(&store, &via_dep_add.id), "epic/new");

        // An explicitly chosen non-epic target is preserved by both paths.
        let mut pinned = Task::new("cas-6fb6-pinned".into(), "release pin".into());
        pinned.deliverables.work_target = Some(target("release/operator-selected"));
        store.add(&pinned).unwrap();
        move_into(&core, &pinned.id, "cas-6fb6-new").await;
        assert_eq!(branch_of(&store, &pinned.id), "release/operator-selected");
        let mut pinned_dep = Task::new("cas-6fb6-pinned-dep".into(), "hotfix pin".into());
        pinned_dep.deliverables.work_target = Some(target("hotfix/operator"));
        store.add(&pinned_dep).unwrap();
        add_parent(&core, &pinned_dep.id, "cas-6fb6-new").await.unwrap();
        assert_eq!(branch_of(&store, &pinned_dep.id), "hotfix/operator");
    }

    /// cas-6fb6: a delivery already parked for merge is not retargeted
    /// implicitly. Both paths refuse with the proof_scope_fix route and leave
    /// the parent edge and the target untouched.
    #[tokio::test]
    async fn re_parenting_a_parked_delivery_is_refused_with_guidance_cas_6fb6() {
        let root = TempDir::new().unwrap();
        let core = CasCore::with_daemon(root.path().to_path_buf(), None, None);
        let store = core.open_task_store().unwrap();
        store.init().unwrap();
        store.add(&epic("cas-6fb6-old", "epic/old")).unwrap();
        store.add(&epic("cas-6fb6-new", "epic/new")).unwrap();
        let mut parked = Task::new("cas-6fb6-parked".into(), "parked".into());
        parked.status = TaskStatus::AwaitingMerge;
        parked.deliverables.work_target = Some(target("epic/old"));
        store.add(&parked).unwrap();
        store
            .add_dependency(&Dependency::new(parked.id.clone(), "cas-6fb6-old".into(), DependencyType::ParentChild))
            .unwrap();

        let req: TaskUpdateRequest = serde_json::from_value(serde_json::json!({
            "id": parked.id,
            "epic": "cas-6fb6-new",
        }))
        .unwrap();
        let refused = core.cas_task_update(Parameters(req)).await.unwrap_err().message.to_string();
        assert!(
            refused.contains("DELIVERY PROOF SCOPE LOCKED") && refused.contains("proof_scope_fix")
                && refused.contains("epic/new"),
            "{refused}"
        );
        assert_eq!(branch_of(&store, &parked.id), "epic/old");
        assert_eq!(parent_of(&store, &parked.id), vec!["cas-6fb6-old".to_string()]);

        let refused = add_parent(&core, &parked.id, "cas-6fb6-new").await.unwrap_err();
        assert!(
            refused.contains("RE-PARENT REFUSED") && refused.contains("proof_scope_fix=true")
                && refused.contains("target_branch=epic/new"),
            "{refused}"
        );
        assert_eq!(branch_of(&store, &parked.id), "epic/old");
        assert_eq!(parent_of(&store, &parked.id), vec!["cas-6fb6-old".to_string()]);
    }

    /// cas-6fb6 (cas-940f): dep_add parent on a task left on the trunk
    /// fallback, into an epic whose own target is its lane, used to keep the
    /// trunk target. It now follows the epic, as `update epic=` does.
    #[tokio::test]
    async fn dep_add_parent_moves_a_trunk_fallback_onto_a_lane_targeted_epic_cas_6fb6() {
        let repo = TempDir::new().unwrap();
        let git = |args: &[&str]| {
            let status = crate::bounded_process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .current_dir(repo.path())
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(repo.path().join(".gitignore"), ".cas/\n").unwrap();
        git(&["add", ".gitignore"]);
        git(&["commit", "-q", "-m", "seed"]);
        git(&["branch", "epic/f29b"]);
        let cas_dir = repo.path().join(".cas");
        std::fs::create_dir_all(&cas_dir).unwrap();
        std::fs::write(
            cas_dir.join("config.toml"),
            "[project]\ncanonical_id = \"cas-6fb6-fixture\"\n\n[factory]\nepic_base_branch = \"main\"\n",
        )
        .unwrap();
        let at = |branch: &str| WorkTarget {
            repo_selector: "project:cas-6fb6-fixture".into(),
            target_branch: branch.into(),
        };
        assert!(
            crate::mcp::tools::core::task::repo_context::resolve_repo_context(&cas_dir, &at("main")).is_ok(),
            "precondition: the fixture project resolves"
        );

        let core = CasCore::with_daemon(cas_dir.clone(), None, None);
        let store = core.open_task_store().unwrap();
        store.init().unwrap();
        let mut lane_epic = Task::new("cas-6fb6-f29b".into(), "lane-targeted epic".into());
        lane_epic.task_type = TaskType::Epic;
        lane_epic.branch = Some("epic/f29b".into());
        lane_epic.deliverables.work_target = Some(at("epic/f29b"));
        store.add(&lane_epic).unwrap();
        let mut trunk = Task::new("cas-6fb6-940f".into(), "trunk fallback".into());
        trunk.deliverables.work_target = Some(at("main"));
        store.add(&trunk).unwrap();

        add_parent(&core, &trunk.id, &lane_epic.id).await.unwrap();
        assert_eq!(branch_of(&store, &trunk.id), "epic/f29b");
    }

    #[tokio::test]
    async fn repeating_update_epic_repairs_a_task_moved_before_the_fix_cas_c85e() {
        let root = TempDir::new().unwrap();
        let core = CasCore::with_daemon(root.path().to_path_buf(), None, None);
        let store = core.open_task_store().unwrap();
        store.init().unwrap();
        store.add(&epic("cas-c85e-epic", "epic/live")).unwrap();

        // Pre-fix state: the parent edge exists but the target is still main.
        let mut stale = Task::new("cas-c85e-stale".into(), "stale".into());
        stale.deliverables.work_target = Some(target("main"));
        store.add(&stale).unwrap();
        store
            .add_dependency(&Dependency::new(
                stale.id.clone(),
                "cas-c85e-epic".into(),
                DependencyType::ParentChild,
            ))
            .unwrap();

        move_into(&core, &stale.id, "cas-c85e-epic").await;
        assert_eq!(branch_of(&store, &stale.id), "epic/live");
    }
}

#[cfg(test)]
mod merge_hold_tests {
    use cas_types::{Agent, AgentRole, Task, TaskStatus};
    use chrono::{Duration, Utc};

    async fn update(core: &crate::mcp::CasCore, patch: serde_json::Value) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
        core.cas_task_update_with_delivery_mode(
            serde_json::from_value(serde_json::json!({"id": "cas-6f92"})).unwrap(),
            None, None, false, None, Some(patch), None, None, false,
        ).await
    }

    /// GH #2278: only a live supervisor holds a parked delivery, for a
    /// bounded time. Cassy stamps the supervisor and the parked anchor and
    /// records the owner and reason on the task.
    #[tokio::test]
    async fn only_a_supervisor_holds_a_parked_delivery_gh2278() {
        let _env = crate::test_support::TestEnvGuard::temp_home();
        let temp = tempfile::TempDir::new().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let lead = crate::mcp::CasCore::with_daemon(root.clone(), None, None);
        let agents = lead.open_agent_store().unwrap();
        let supervisor = Agent::new_with_role("hold-supervisor".into(), "lead-2278".into(), AgentRole::Supervisor);
        let worker = Agent::new_with_role("hold-worker".into(), "worker-2278".into(), AgentRole::Worker);
        agents.register(&supervisor).unwrap();
        agents.register(&worker).unwrap();
        let store = crate::store::open_task_store_local(&root).unwrap();
        let anchor = "6f92".repeat(10);
        let mut parked = Task::new("cas-6f92".into(), "Awaiting an external review".into());
        (parked.status, parked.assignee) = (TaskStatus::AwaitingMerge, Some(worker.name.clone()));
        parked.deliverables.factory_branch_anchor = Some(anchor.clone());
        store.add(&parked).unwrap();
        let until = Utc::now() + Duration::hours(12);
        let hold = |until: chrono::DateTime<Utc>| serde_json::json!({"merge_hold": {"owner": "Ben", "reason": "GitHub review of prompt text", "until": until}});
        let held = || store.get_execution_state("cas-6f92").unwrap().and_then(|state| state.get("merge_hold").cloned());

        let assignee = crate::mcp::CasCore::with_daemon(root.clone(), None, None);
        assignee.set_agent_id_for_testing(worker.id.clone());
        assert!(update(&assignee, hold(until)).await.is_err(), "a worker cannot hold its own delivery");
        lead.set_agent_id_for_testing(supervisor.id.clone());
        for until in [Utc::now() - Duration::minutes(1), Utc::now() + Duration::days(8)] {
            assert!(update(&lead, hold(until)).await.is_err(), "unbounded or past deadline {until}");
        }
        let forged = serde_json::json!({"merge_hold": {"owner": "Ben", "reason": "r", "until": until, "anchor": anchor}});
        assert!(update(&lead, forged).await.is_err(), "the anchor is stamped, never supplied");
        assert!(held().is_none());

        update(&lead, hold(until)).await.unwrap_or_else(|error| panic!("{}", error.message));
        let stored: cas_types::TaskMergeHold = serde_json::from_value(held().unwrap()).unwrap();
        assert_eq!(stored, cas_types::TaskMergeHold {
            owner: "Ben".into(), reason: "GitHub review of prompt text".into(), until,
            supervisor: supervisor.name.clone(), anchor,
        });
        let notes = store.get("cas-6f92").unwrap().notes;
        assert!(notes.contains("Ben") && notes.contains("GitHub review of prompt text"), "{notes}");

        // Only a parked delivery can be held.
        let mut working = store.get("cas-6f92").unwrap();
        working.status = TaskStatus::InProgress;
        store.update(&working).unwrap();
        update(&lead, serde_json::json!({"merge_hold": null})).await.unwrap_or_else(|error| panic!("{}", error.message));
        assert!(update(&lead, hold(until)).await.is_err());
        assert!(held().is_none());
    }
}
