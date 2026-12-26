mod assignment;
mod proof_scope;

pub(crate) use proof_scope::refuse_retarget_of_parked_delivery;

use crate::tools::core::imports::*;

use crate::cloud::{CloudConfig, TeamRegistration};

fn update_result(task: &Task, message: String) -> CallToolResult {
    let mut result = CasCore::success(format!("{message}\nPriority: P{}", task.priority.0));
    result.structured_content = Some(serde_json::json!({"id": task.id, "priority": task.priority.0}));
    result
}

// Branch-only retargeting preserves a declared repository, but legacy
// targetless tasks default to the project exactly as public creation does.
// gate-audit[input]: Validates the requested branch target exists and matches the repository input contract.
pub(super) fn branch_update_work_target(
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

/// Whether `target` diverges from `epic`'s own delivery lane and therefore
/// must be pinned as task-owned authority (`work_target_pinned = true`).
///
/// Targeting the epic's live lane (or a tracking-only epic's own target)
/// stays unpinned so future lane renames continue to propagate (cas-1cc7).
pub(super) fn work_target_is_off_epic_lane(
    target: &cas_types::WorkTarget,
    epic: &Task,
) -> bool {
    if epic
        .deliverables
        .work_target
        .as_ref()
        .is_some_and(|epic_target| epic_target.repo_selector != target.repo_selector)
    {
        return true;
    }
    if let Some(lane) = epic.effective_epic_branch() {
        lane != target.target_branch
            && epic.branch.as_deref() != Some(target.target_branch.as_str())
            && !(target.target_branch.starts_with("epic/")
                && target.target_branch.ends_with(&format!("-{}", epic.id)))
    } else {
        super::repo_context::inherited_work_target_from_epic(epic)
            .is_some_and(|inherited| inherited != *target)
    }
}

impl CasCore {
    pub(super) fn refuse_divergent_unparked_target(
        &self,
        task: &Task,
        target: &cas_types::WorkTarget,
    ) -> Result<(), McpError> {
        let Some(base) = divergent_unparked_target(&self.cas_root, task, target) else {
            return Ok(());
        };
        let agents = self.open_agent_store()?;
        let assignee = task.assignee.as_deref().unwrap_or_else(|| {
            &task
                .deliverables
                .factory_branch_start
                .as_ref()
                .expect("validated start")
                .assignee
        });
        let worker = super::resolve_agent_identity(agents.as_ref(), assignee);
        let name = worker.as_ref().map_or(assignee, |worker| worker.name.as_str());
        let branch = format!(
            "{}-retarget",
            crate::factory_isolation::worker_task_branch(name, &task.id)
        );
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
            format!(
                "The assigned worker first runs `{prefix}task action=start id={}` on the unchanged old lane. ",
                task.id
            )
        } else {
            String::new()
        };
        Err(McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(crate::gates::tag("G-151", format!(
                "WORK TARGET MIGRATION REQUIRED: task {} has a recorded start outside {base}. No task fields were changed. Preserve its old branch and any dirty or foreign work; do not reset it. {prepare}A live supervisor runs `{prefix}task action=update id={} proof_scope_fix=true target_branch={} reason=\"<approval>\"`. Create a clean replacement branch `{branch}` from `{base}`, then the supervisor runs `{prefix}task action=rebind_branch id={} branch={branch} reason=\"<approval>\"` before the worker starts again. Rebind refuses dirty work or an old lane with unpreserved delivery.",
                task.id, task.id, target.target_branch, task.id,
            ))),
            data: Some(serde_json::json!({
                "rule_id":"unparked_target_base_migration",
                "recovery":recovery,
            })),
        })
    }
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
    agents.iter().find(|agent| cas_types::task_assignee_matches(Some(assignee), "", &agent.name)).map(|agent| (agent, true))
        .or_else(|| agents.iter().find(|agent| cas_types::task_assignee_matches(Some(assignee), &agent.id, "")).map(|agent| (agent, false)))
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
    if !cas_runtime::agent_liveness::holds_its_work(agent) {
        return Err(format!(
            "epic_verification_owner transfer refused: target '{}' heartbeat is \
             stale (>{}s, cas-cc74).",
            agent.name, cas_runtime::agent_liveness::RECLAIM_STALE_SECS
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

    pub async fn cas_task_update(
        &self,
        Parameters(req): Parameters<TaskUpdateRequest>,
    ) -> Result<CallToolResult, McpError> {
        self.cas_task_update_with_target(req, None, None, false, None, None)
            .await
    }

    pub async fn cas_task_update_with_target(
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
        // Unassigning or reopening a stopped task is allowed; working on it is not.
        if assignment_changes && req.assignee.as_deref().and_then(normalize_assignee_update_value).is_some()
            || status_reentry && req.status.as_deref().and_then(|value| value.parse().ok()) == Some(TaskStatus::InProgress)
        {
            super::repeat_review::refuse_past_limit(&self.cas_root, &task.id)?;
        }
        let repair_review = if assignment_changes || status_reentry || proof_scope_fix {
            super::repeat_review::admit_repair(&self.cas_root, &task.id)?
        } else { super::repeat_review::RepairAdmission::default() };
        let review_dispatch_update = req.review_dispatch_id.as_deref()
            .map(|value| self.normalize_review_dispatch_id(Some(value))).transpose()?;
        self.ensure_review_assignee(
            review_dispatch_update.as_ref().unwrap_or(&task.review_dispatch_id).as_deref(),
            req.assignee.as_deref().or(task.assignee.as_deref()),
        )?;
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
                        hold.refusal(&req.id, &crate::tools::core::guidance::caller_prefix()),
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
            .map(|targets| crate::tools::types::parse_proof_targets(Some(targets)))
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
        if proof_scope_fix {
            return self.correct_update_proof_scope(
                task_store.as_ref(),
                task,
                &req,
                target_repo,
                target_branch,
                proof_scope_fix_reason,
                effective_proof_targets,
                effective_risk,
                state_patch.is_some(),
                &mut execution_state_patch,
            );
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
        self.validate_update_proof_scope(
            task_store.as_ref(),
            &task,
            &req,
            target_repo,
            target_branch,
        )?;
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
        // Normalization drops an unknown axis word and a reach without a
        // recorded repro; reporting that as success hid the refusal (cas-857a).
        let dropped = req.labels.as_deref().unwrap_or_default().split(',').map(str::trim)
            .filter(|label| !label.is_empty() && !triaged_labels.iter().any(|kept| kept == label))
            .collect::<Vec<_>>();
        if !dropped.is_empty() {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(format!(
                    "FINDING UPDATE REJECTED: {} would not be stored. No task fields were changed. Use one label per axis: severity:money|data_loss|broken|awkward|cosmetic and reach:main|secondary|theoretical. Reach main or secondary needs a recorded reproduction; pass repro=\"<command and wrong output>\" in this update. Omit runtime-repro and triage-backlog, which are derived.",
                    dropped.join(", "),
                )),
                data: Some(serde_json::json!({
                    "rule_id": "finding_labels_not_applied", "dropped": dropped,
                    "labels": task.labels, "priority": task.priority.0, "applied_fields": [],
                })),
            });
        }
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
        let resulting_tracking_only = task.task_type == TaskType::Epic
            && triaged_labels
                .iter()
                .any(|label| label.eq_ignore_ascii_case(cas_types::TRACKING_ONLY_EPIC_LABEL));
        if resulting_tracking_only {
            if let Some(branch) = task
                .branch
                .as_deref()
                .map(str::trim)
                .filter(|branch| !branch.is_empty())
            {
                return Err(McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(format!(
                        "TRACKING-ONLY EPIC REJECTED: epic {} already has recorded branch `{branch}`; a tracking-only epic cannot carry an epic branch.",
                        task.id
                    )),
                    data: None,
                });
            }
            let resulting_target_branch = target_branch.or_else(|| {
                task.deliverables
                    .work_target
                    .as_ref()
                    .map(|target| target.target_branch.as_str())
            });
            if super::lifecycle::epic_lane::adopted_epic_lane(resulting_target_branch).is_some() {
                return Err(McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(
                        "TRACKING-ONLY EPIC REJECTED: a tracking-only epic creates no epic branch and cannot target an `epic/` branch.",
                    ),
                    data: None,
                });
            }
        }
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
                crate::tools::types::validate_execution_note(Some(raw)).map_err(|msg| {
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
        if let Some(depth) = crate::tools::types::validate_depth(req.depth.as_deref())
            .map_err(|msg| McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(msg),
                data: None,
            })?
        {
            task.depth = depth;
            changes.push("depth");
        }

        if let Some(delivery_mode) = crate::tools::types::validate_delivery_mode(delivery_mode)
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
            {
                self.refuse_divergent_unparked_target(&task, target)?;
            }
            // cas-7305 / cas-0d51: an explicit retarget off the parent epic's
            // lane, such as to trunk, is the task's own delivery authority, and
            // worktree_merge accepts it without allow_trunk. Explicitly targeting
            // the epic's live lane clears any prior pin so it follows a lane
            // rename (cas-1cc7).
            if let Some(target) = task.deliverables.work_target.as_ref()
                && let Some(epic) = task_store.get_parent_epic(&task.id).ok().flatten()
            {
                task.deliverables.work_target_pinned =
                    work_target_is_off_epic_lane(target, &epic);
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
                                        && cas_types::task_assignee_matches(task.assignee.as_deref(), &agent.id, &agent.name)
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
                    validate_epic_owner_target_agent(target)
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
                task.deliverables.work_target_pinned = false;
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
            let hold = crate::tools::core::task::block_hold::explicit(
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
            #[cfg(any(test, feature = "test-support"))]
            super::lifecycle::close_ops::lifecycle_race_hook::fire(&task.id);
            let current = task_store.get(&task.id).map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to update: {e}")),
                data: None,
            })?;
            #[cfg(any(test, feature = "test-support"))]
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
            let capability = crate::task_assignment::privileged_assignment_note(&self.cas_root, &task);
            if !capability.is_empty() { warnings.push(capability.trim().to_string()); }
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
            let same_holder = cas_types::task_assignee_matches(task.assignee.as_deref(), &lease.agent_id, "")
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
            !cas_types::task_assignee_matches(task.assignee.as_deref(), &worker.id, &worker.name)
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
            use crate::tools::core::task::lifecycle::supervisor_push::LifecycleTransition;
            let kind = match new_st {
                TaskStatus::Blocked => Some(LifecycleTransition::Blocked),
                TaskStatus::Closed => Some(LifecycleTransition::Closed),
                _ => None,
            };
            if let Some(kind) = kind {
                let actor = lifecycle_actor.as_deref().unwrap_or("unknown");
                let occurrence =
                    crate::tools::core::task::lifecycle::supervisor_push::occurrence_from_updated_at(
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
                    use crate::tools::core::task::lifecycle::supervisor_push::{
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
            let _ = crate::config::operator_policy::append_factory_session_event(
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

#[cfg(test)]
mod epic_owner_transfer_auth_tests;
#[cfg(test)]
mod assignment_freshness_branch_tests;
#[cfg(test)]
mod merge_hold_tests;
