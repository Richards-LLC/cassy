pub(crate) mod usage_limits;
mod spawn_names;
use crate::factory_target_cache::missing_gitdir_checkouts;
use crate::factory_auth_health::{codex_home_path, installed_codex_version, resolve_lane_account_models};
use crate::mcp::tools::core::workflow::verification_tools::VERIFICATION_REJECTED_REOPEN_LABEL;
use crate::mcp::tools::service::imports::*;
use crate::opencode_preflight::{
    OpenCodeRoute, hosted_lane_for_selector, hosted_serving_identity, opencode_route_for_selector,
    preflight_hosted_from_env, require_supported_selector, validate_hosted_effort_for_lane,
};
use cas_factory::routing::{
    default_worker_effort_for_cli, default_worker_model_for_cli, resolve_lane_specs,
    validate_lane_request,
};

mod account_preflight;
mod worker_spec;
mod shutdown_safety;
mod spawn_specs;
mod lifecycle_helpers;
mod gc_report;
mod process_cleanup;
mod worker_sync;
mod worker_activity;
mod transcripts;
mod liveness_rows;
mod context_tracking;
mod worker_git;
mod lifecycle_ops;
mod worker_status_ops;
mod sync_gc_ops;
mod epic_ops;
use account_preflight::*;
pub(crate) use worker_spec::*;
pub(crate) use shutdown_safety::*;
pub(crate) use spawn_specs::*;
use lifecycle_helpers::*;
pub(in crate::mcp::tools::service) use gc_report::*;
pub(crate) use process_cleanup::*;
pub(crate) use worker_sync::*;
pub(crate) use worker_activity::*;
pub(crate) use transcripts::*;
pub(crate) use liveness_rows::*;
pub(crate) use context_tracking::*;
pub(crate) use worker_git::*;

/// Heartbeat age at which a worker is considered **stale** and becomes
/// eligible for the opportunistic prune in `factory_worker_status`.
///
/// Re-exported from [`super::agent_liveness`] (cas-e98e single source of
/// truth). Callers/tests that assert the 30s pin continue to use this
/// name.
pub(crate) use super::agent_liveness::WORKER_STALE_SECS;

// Process-alive probes live in `agent_liveness` (cas-e98e). Re-export so
// existing call sites and tests keep compiling.
pub(crate) use super::agent_liveness::agent_process_is_alive;

use crate::factory_context_reset::claude_project_slug as escaped_project_slug;

/// Resolve the ref used by `sync_all_workers` without touching worker clones.
///
/// Resolution order is intentionally strict:
/// 1. A supplied epic id is authoritative and must resolve to a live Epic with
///    a branch in this project's task store. Any failure is terminal.
/// 2. An explicit branch is used as-is.
/// 3. The current session's pinned/default epic is used only after its
///    `project_dir` is proven to match this Cassy root's project.
/// 4. With no focused epic, use the local repository's default branch.
///
/// There is deliberately no "first ready/in-progress epic" fallback: task
/// store listing may include synchronized/global records from other projects,
/// and choosing one would turn ambient state into a branch mutation target.
fn resolve_sync_all_workers_target(
    cas_root: &std::path::Path,
    req: &FactoryRequest,
) -> std::result::Result<String, String> {
    use crate::store::open_task_store;
    use cas_types::TaskType;

    fn epic_parent_branch(
        task_store: &dyn crate::store::TaskStore,
        epic_id: &str,
        source: &str,
    ) -> std::result::Result<String, String> {
        let epic = task_store
            .get(epic_id)
            .map_err(|e| format!("sync_all_workers: {source} epic {epic_id} not found: {e}"))?;
        if epic.task_type != TaskType::Epic {
            return Err(format!(
                "sync_all_workers: {source} task {epic_id} is not an Epic (task_type={:?})",
                epic.task_type
            ));
        }
        if epic.is_terminal() {
            return Err(format!(
                "sync_all_workers: {source} epic {epic_id} is Closed"
            ));
        }
        epic.deliverables
            .work_target
            .as_ref()
            .map(|target| target.target_branch.trim())
            .filter(|branch| !branch.is_empty())
            .map(str::to_string)
            .or_else(|| epic.branch.filter(|branch| !branch.trim().is_empty()))
            .ok_or_else(|| {
                format!("sync_all_workers: {source} epic {epic_id} has no parent branch")
            })
    }

    if let Some(raw_id) = req.id.as_deref() {
        let epic_id = raw_id.trim();
        if epic_id.is_empty() {
            return Err("sync_all_workers: explicit epic id cannot be blank".to_string());
        }
        let task_store = open_task_store(cas_root)
            .map_err(|e| format!("sync_all_workers: failed to open task store: {e}"))?;
        return epic_parent_branch(task_store.as_ref(), epic_id, "explicit");
    }

    if let Some(branch) = req
        .branch
        .as_deref()
        .map(str::trim)
        .filter(|b| !b.is_empty())
    {
        let bare = normalize_branch_ref(branch);
        let current = crate::mcp::tools::core::task::repo_context::effective_epic_ref(cas_root, &bare);
        return Ok(if current == bare {
            branch.to_string()
        } else {
            current
        });
    }

    if let Some(factory_session) = current_factory_session() {
        use crate::ui::factory::{SessionMetadata, metadata_path};

        let path = metadata_path(&factory_session);
        let data = std::fs::read_to_string(&path).map_err(|e| {
            format!(
                "sync_all_workers: cannot validate factory session {factory_session} metadata: {e}"
            )
        })?;
        let metadata: SessionMetadata = serde_json::from_str(&data).map_err(|e| {
            format!("sync_all_workers: invalid factory session {factory_session} metadata: {e}")
        })?;

        let project_root = cas_root.parent().unwrap_or(cas_root);
        let metadata_project = metadata
            .project_dir
            .as_deref()
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .ok_or_else(|| {
                format!(
                    "sync_all_workers: factory session {factory_session} has no project_dir; refusing unscoped epic focus"
                )
            })?;
        let metadata_project = std::fs::canonicalize(metadata_project).map_err(|e| {
            format!(
                "sync_all_workers: cannot resolve factory session {factory_session} project_dir {metadata_project}: {e}"
            )
        })?;
        let project_root = std::fs::canonicalize(project_root).map_err(|e| {
            format!(
                "sync_all_workers: cannot resolve current project {}: {e}",
                project_root.display()
            )
        })?;
        if metadata_project != project_root {
            return Err(format!(
                "sync_all_workers: factory session {factory_session} belongs to {}, not current project {}; refusing cross-project epic focus",
                metadata_project.display(),
                project_root.display()
            ));
        }

        let focused_epic_id = metadata
            .pinned_epic_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .or_else(|| {
                metadata
                    .epic_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
            });
        if let Some(epic_id) = focused_epic_id {
            let task_store = open_task_store(cas_root)
                .map_err(|e| format!("sync_all_workers: failed to open task store: {e}"))?;
            return epic_parent_branch(task_store.as_ref(), epic_id, "focused");
        }
    }

    // Use local main branch, not origin/main. In factory mode the supervisor
    // merges worker branches into the local default branch, so workers should
    // rebase onto it directly.
    use crate::worktree::GitOperations;
    Ok(GitOperations::detect_repo_root(cas_root)
        .ok()
        .map(GitOperations::new)
        .map(|git| git.detect_default_branch())
        .unwrap_or_else(|| "main".to_string()))
}

impl CasService {

    // gate-audit[force_build_guard]: bypass G-135 Admits a spawn despite measured builder-capacity refusal.
    // gate-audit[force_peer_claim]: bypass G-142 Admits a duplicate spawn despite a current peer claim.
    async fn factory_spawn_workers_in_with_name_source(
        &self,
        ctx: &crate::ops::fleet::FleetContext,
        mut req: FactoryRequest,
        provisioner_build: Option<&str>,
        next_name: &mut (dyn FnMut() -> String + Send),
    ) -> Result<CallToolResult, McpError> {
        use crate::mcp::tools::types::validate_delivery_mode;
        use crate::store::{open_agent_store, open_spawn_queue_store, open_task_store};
        use crate::ui::factory::{metadata_path, persist_session_metadata_delivery_mode_at};
        use cas_types::{TaskStatus, TaskType};

        if let Some(hold) = cas_store::project_hold::notice(&self.inner.cas_root) {
            return Err(Self::error(ErrorCode::INVALID_REQUEST, hold));
        }
        let build_check_notice = if let Some(session) = ctx.factory_session.as_deref() {
            match factory_provision_build_compatibility(session, provisioner_build) {
                FactoryProvisionBuildCheck::Compatible => String::new(),
                FactoryProvisionBuildCheck::Mismatch(message) => {
                    return Err(Self::error(ErrorCode::INVALID_REQUEST, message));
                }
                FactoryProvisionBuildCheck::Skipped(reason) => format!(
                    "\nBuild check: skipped ({reason}); the provisioner still checks at spawn time"
                ),
            }
        } else {
            String::new()
        };

        let task_store = open_task_store(&self.inner.cas_root).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to open task store: {e}"),
            )
        })?;
        let requested_delivery_mode = validate_delivery_mode(req.delivery_mode.as_deref())
            .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
        if req.branch.is_some() && req.task_id.is_none() {
            return Err(Self::error(ErrorCode::INVALID_PARAMS,
                "spawn_workers branch requires task_id; persist the task target before requesting its launch branch"));
        }

        let workers_len = spawn_worker_entries_len(req.workers.as_deref())
            .map_err(|e| Self::error(ErrorCode::INVALID_PARAMS, e))?;
        let count = req.count.unwrap_or_else(|| workers_len.unwrap_or(1) as i32);
        let isolate = req.isolate.unwrap_or(false);
        let mut worker_names: Vec<String> = req
            .worker_names
            .as_deref()
            .map(parse_worker_name_list)
            .unwrap_or_default();
        // cas-ee68 (communication contract v2, P3.7): a spawn brief rides on
        // the pre-assigned task, so the worker reads it before task start.
        let spawn_brief = req
            .spawn_brief
            .as_deref()
            .map(str::trim)
            .filter(|brief| !brief.is_empty())
            .map(str::to_string);
        if let Some(brief) = spawn_brief.as_deref() {
            if let Some(message) =
                crate::mcp::tools::core::task::caller_note_marker_rejection(brief)
            {
                return Err(Self::error(ErrorCode::INVALID_PARAMS, message));
            }
            if req.task_id.is_none() {
                return Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    "spawn_brief needs task_id: the brief is stored on the pre-assigned task. \
                     For workers without a task, send a sticky all_workers broadcast instead.",
                ));
            }
            if brief.chars().count() > SPAWN_BRIEF_MAX_CHARS {
                return Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!(
                        "spawn_brief is {} characters; the limit is {SPAWN_BRIEF_MAX_CHARS}. \
                         Put longer material in the task description or an artifact.",
                        brief.chars().count()
                    ),
                ));
            }
        }

        // cas-6913: task_id pre-assigns a task to the (single) spawned
        // worker. Reject anything that would make "the spawned worker"
        // ambiguous — a task can't be assigned to N workers at once — so a
        // supervisor gets a clear error instead of silent no-op or a
        // surprising assignment to whichever worker happens to finish
        // spawning first.
        //
        // cas-549c (GH #96): this runs BEFORE the epic gate, because a
        // dispatchable task_id is itself sufficient authorization to spawn.
        // `None` = a task_id was supplied but may not stand in for an epic; the
        // string says why, and is only surfaced when there is also no epic, so
        // epic-present behaviour is unchanged.
        let mut task_id_authorization: Option<Result<(), String>> = None;
        let mut preassigned_task: Option<cas_types::Task> = None;
        let mut stale_assignee_notice = String::new();
        if let Some(ref task_id) = req.task_id {
            // Takeover needs an existing worker registration to bind to.
            // Spawn first, then use an authenticated, reasoned assignment.
            if let Some(hold) =
                crate::cloud::epic_split::split_hold_for(&self.inner.cas_root, task_id)
            {
                let prefix = crate::mcp::tools::core::guidance::caller_prefix();
                return Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    hold.refusal(task_id, &prefix),
                ));
            }
            let requested_worker_count = if worker_names.is_empty() {
                count
            } else {
                worker_names.len() as i32
            };
            if requested_worker_count != 1 {
                return Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!(
                        "task_id can only be used with a single-worker spawn_workers request \
                         (count=1, or exactly one name in worker_names) — got {requested_worker_count} \
                         worker(s) requested. Assign the task after spawning instead: \
                         {tool_prefix}task action=update id={task_id} assignee=<worker-name>.",
                        tool_prefix = crate::mcp::tools::core::guidance::caller_prefix()
                    ),
                ));
            }

            let task = task_store.get(task_id).map_err(|e| {
                Self::error(
                    ErrorCode::INVALID_PARAMS,
                    // cas-549c: `get` cannot distinguish "no such row" from a
                    // store fault, and this is now the first fallible read on
                    // the task_id path — so do not assert "not found".
                    format!(
                        "task_id {task_id} could not be read (no such task, or the task store is \
                         unavailable): {e}"
                    ),
                )
            })?;
            if let Some(requested) = req.branch.as_deref() {
                let epic = task_store.get_parent_epic(task_id)
                    .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
                let target = crate::mcp::tools::core::task::repo_context::effective_task_work_target(&task, epic.as_ref());
                let effective = target.as_ref().map(|target| target.target_branch.as_str());
                let normalize = crate::ui::factory::daemon::runtime::ci_watch::normalize_external_target_branch;
                if requested.trim().is_empty() || effective.is_none_or(|target| normalize(requested) != normalize(target)) {
                    let mut error = Self::error(ErrorCode::INVALID_PARAMS, format!(
                        "Spawn target mismatch for {task_id}: requested branch {requested:?}, effective task target {}. Nothing was queued. Persist the intended target with task action=update id={task_id} target_branch=<branch>, then retry spawn_workers. A spawn brief does not change delivery authority.",
                        effective.unwrap_or("(undeclared)"),
                    ));
                    error.data = Some(serde_json::json!({"code":"spawn_target_mismatch", "task_id":task_id,
                        "requested_branch":requested, "effective_target":effective}));
                    return Err(error);
                }
            }
            // cas-bc25: a repair for recorded failing tests needs its class audit.
            if let Some(class) = crate::mcp::tools::core::task::repair_class::require_class(
                task_store.as_ref(),
                task_id,
                req.class_audit.as_deref(),
            )
            .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?
            {
                task_store
                    .patch_execution_state(task_id, &serde_json::json!({"class_audit": class}))
                    .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
            }
            let mut recipe = crate::factory_build_routing::Recipe::from_request(&req);
            crate::factory_build_routing::apply_route_recipe(&task, &mut recipe, req.workers.as_deref())
                .map_err(|mismatch| {
                    let mut error = Self::error(ErrorCode::INVALID_PARAMS, mismatch.to_string());
                    error.data = Some(serde_json::json!({"code": crate::factory_build_routing::RecipeMismatch::CODE,
                        "task_id": mismatch.task_id, "field": mismatch.field, "slot": mismatch.slot,
                        "routed": mismatch.routed, "requested": mismatch.requested}));
                    error
                })?;
            (req.cli, req.model, req.effort, req.lane) = (recipe.cli, recipe.model, recipe.effort, recipe.lane);
            preassigned_task = Some(task.clone());
            if task.is_terminal() {
                return Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!(
                        "task_id {task_id} is terminal ({}) — cannot pre-assign it to a spawned worker.",
                        task.status
                    ),
                ));
            }

            // cas-2327 (GH #170): a display-name assignee can outlive its
            // worker session. Apply the same dual liveness rule that the
            // factory roster uses: a fresh heartbeat OR a live harness process
            // owns the task; a missing/dead row is stale and will be reset at
            // pre-assignment time. Never boot a worker just to discover this.
            let stale_holder = match task.assignee.as_deref() {
                Some(assignee) => {
                    let agents = open_agent_store(&self.inner.cas_root).map_err(|e| {
                        Self::error(
                            ErrorCode::INTERNAL_ERROR,
                            format!(
                                "Failed to inspect assignee {assignee} for task {task_id}: {e}"
                            ),
                        )
                    })?;
                    // `Task.assignee` is a worker display name, whereas
                    // `AgentStore::get` is keyed by opaque agent ID. Resolve
                    // every same-name row: a live respawn must not be hidden
                    // by an older stale registration. A registry read failure
                    // is uncertain ownership, so fail closed rather than
                    // stealing the task.
                    let registered_agents = agents.list(None).map_err(|e| {
                        Self::error(
                            ErrorCode::INTERNAL_ERROR,
                            format!(
                                "Failed to list assignee {assignee} for task {task_id}: {e}; \
                                 refusing replacement spawn while liveness is uncertain"
                            ),
                        )
                    })?;
                    let alive = crate::mcp::tools::service::agent_liveness::has_live_agent_named(
                        &registered_agents,
                        assignee,
                    );
                    if alive {
                        return Err(Self::error(
                            ErrorCode::INVALID_REQUEST,
                            format!(
                                "task {task_id} is already assigned to live worker '{assignee}'; \
                                 refusing to spawn another worker for it"
                            ),
                        ));
                    }
                    stale_assignee_notice = format!(
                        "\nStale assignee '{assignee}' was detected; its task binding will be \
                         force-released with reset semantics before pre-assignment."
                    );
                    true
                }
                None => false,
            };

            // Standing in for an epic is a stronger claim than being a legal
            // pre-assignment target, so it is held to a stricter bar: the task
            // must be work a NEW worker can actually pick up. A task parked in
            // AwaitingMerge is finished and waiting on
            // the supervisor; a Blocked task cannot be started; a task that
            // already has an assignee belongs to another worker, and
            // `assign_task_to_new_worker` will refuse to steal it — the spawned
            // worker would boot a pane and worktree only to sit permanently
            // idle. Everything below only ever *withholds* the epic bypass; the
            // pre-assignment rules above are unchanged, so a request made with
            // an open epic behaves exactly as before.
            task_id_authorization = Some(match (&task.status, &task.assignee) {
                (TaskStatus::Open | TaskStatus::InProgress, None) => Ok(()),
                (TaskStatus::Open | TaskStatus::InProgress, Some(_)) if stale_holder => Ok(()),
                (TaskStatus::Open | TaskStatus::InProgress, Some(assignee)) => Err(format!(
                    "task {task_id} is already assigned to '{assignee}', so it cannot stand in \
                     for an EPIC — that worker owns it and the pre-assignment would be refused."
                )),
                (status, _) => Err(format!(
                    "task {task_id} is {status:?}, which is not work a newly spawned worker can \
                     pick up, so it cannot stand in for an EPIC."
                )),
            });
        }

        // cas-0078: ask Cassy Cloud about peers before anything is queued. A
        // live peer claim on the pre-assigned task refuses the spawn unless
        // force=true; a peer on the worker's epic is reported; an unreachable
        // cloud is said, not hidden. Off the async runtime, within a budget.
        let peer_epics: Vec<String> = match req.task_id.as_deref() {
            Some(task_id) => task_store
                .get_dependencies(task_id)
                .unwrap_or_default()
                .into_iter()
                .filter(|dep| dep.dep_type == crate::types::DependencyType::ParentChild)
                .filter_map(|dep| task_store.get(&dep.to_id).ok())
                .filter(|parent| parent.task_type == TaskType::Epic)
                .map(|parent| parent.id)
                .collect(),
            None => ctx
                .factory_session
                .as_deref()
                .and_then(|session| std::fs::read_to_string(metadata_path(session)).ok())
                .and_then(|raw| {
                    serde_json::from_str::<crate::ui::factory::SessionMetadata>(&raw).ok()
                })
                .and_then(|metadata| metadata.pinned_epic_id.or(metadata.epic_id))
                .map(|epic| epic.trim().to_string())
                .filter(|epic| !epic.is_empty())
                .into_iter()
                .collect(),
        };
        let peer_check = {
            let (cas_root, task_id) = (self.inner.cas_root.clone(), req.task_id.clone());
            crate::cloud::peer_claims::PeerBudget::default()
                .run(move || {
                    crate::cloud::peer_claims::spawn_peer_check(
                        &cas_root,
                        task_id.as_deref(),
                        &peer_epics,
                    )
                })
                .await
                .unwrap_or_else(|why| {
                    Some(crate::cloud::peer_claims::SpawnPeerCheck {
                        unavailable: Some(why),
                        ..Default::default()
                    })
                })
        };
        let force_peer_claim = req.force.unwrap_or(false);
        let prefix = crate::mcp::tools::core::guidance::caller_prefix();
        let mut peer_notice = String::new();
        let source_ids = req.task_ids.clone().unwrap_or_else(|| req.task_id.iter().cloned().collect());
        self.refresh_task_sources(&source_ids).await?;
        let mut source_admissions = Vec::new();
        let mut checked_sources = std::collections::HashSet::new();
        for id in &source_ids {
            let task = task_store.get(id).map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error.to_string()))?;
            if let Some(key) = task.external_ref.as_deref().and_then(crate::cloud::peer_claims::github_source_key)
                && !checked_sources.insert(key) { continue; }
            let admission = self.inner.task_source_admission_for(&task, None).await?;
            peer_notice.push_str(&admission.notice);
            source_admissions.push(admission);
        }
        if let Some(check) = peer_check {
            if let Some((task_id, hold)) = check.task {
                // gate[G-142 spawn]: Peer task claim blocks duplicate spawn
                if !force_peer_claim {
                    return Err(Self::error(
                        ErrorCode::INVALID_REQUEST,
                        crate::gates::tag("G-142", format!(
                            "⛔ HELD BY A PEER — task {task_id} is claimed by {} (a session of this repository on another machine or clone) until {}. A worker spawned for it would duplicate their work, so nothing was queued. Ask them first: {prefix}coordination action=message target={} summary=\"{task_id}\" message=\"Are you still on {task_id}?\". To spawn anyway: {prefix}factory action=spawn_workers task_id={task_id} force=true",
                            hold.describe(),
                            hold.until(),
                            hold.name(),
                        )),
                    ));
                }
                peer_notice = crate::gates::override_tag("G-142", peer_notice);
                peer_notice.push_str(&format!(
                    "\n⚠️  PEER CLAIM OVERRIDE — {} claims {task_id} until {}; spawned anyway (force=true). The worker's start will be refused unless it is forced too. Tell them: {prefix}coordination action=message target={} summary=\"took over {task_id}\" message=\"...\"",
                    hold.describe(),
                    hold.until(),
                    hold.name(),
                ));
            }
            for (epic_id, hold) in &check.epics {
                peer_notice.push_str(&hold.shared_epic_note(epic_id, &prefix));
            }
            if let Some(why) = check.unavailable {
                peer_notice.push_str(&format!(
                    "\n⚠️  PEERS NOT CHECKED — Cassy Cloud is unreachable ({}), so whether a session on another machine already holds {} could not be checked.",
                    crate::mcp::tools::truncate_str(&why, 200),
                    req.task_id.as_deref().unwrap_or("this work"),
                ));
            }
        }

        // The epic gate exists to stop *unscoped* spawning — workers summoned
        // with no stated work, which is how a factory ends up with idle panes
        // and no plan. A concrete open task_id already states the work, so it
        // satisfies that intent on its own (cas-549c, GH #96). Requiring an
        // epic anyway forced a ceremonial single-child epic for every
        // post-epic follow-up, which distorts epic reporting and the
        // "all subtasks closed → verify and close the epic" flow.
        let queue = open_spawn_queue_store(&self.inner.cas_root).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to open spawn queue: {e}"),
            )
        })?;

        // A task authorizes ONE spawn. Nothing here mutates the task — binding
        // happens later, at worker registration — so without this check the same
        // open task_id could authorize an unbounded burst of epic-free spawns,
        // where only the first worker ever binds and the rest boot into
        // permanent idleness. Scoped to the bypass path so an epic-backed
        // factory keeps its existing (re-issuable) behaviour.
        if matches!(task_id_authorization, Some(Ok(())))
            && let Some(ref task_id) = req.task_id
        {
            let already_queued = queue
                .peek(SPAWN_QUEUE_DUPLICATE_SCAN)
                .map_err(|e| {
                    Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        format!("Failed to inspect spawn queue: {e}"),
                    )
                })?
                .into_iter()
                .any(|entry| entry.task_id.as_deref() == Some(task_id.as_str()));
            if already_queued {
                task_id_authorization = Some(Err(format!(
                    "a spawn for task {task_id} is already queued and has not been consumed yet, \
                     so it cannot authorize a second worker. Wait for that worker to register, or \
                     open an EPIC if you really want more workers."
                )));
            }
        }

        if !matches!(task_id_authorization, Some(Ok(()))) {
            let has_open_epic = task_store
                .list(None)
                .map_err(|e| {
                    Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        format!("Failed to list tasks: {e}"),
                    )
                })?
                .into_iter()
                .any(|t| t.task_type == TaskType::Epic && !t.is_terminal());

            if !has_open_epic {
                let why = match task_id_authorization {
                    Some(Err(reason)) => reason,
                    _ => "no task_id was supplied.".to_string(),
                };
                return Err(Self::error(
                    ErrorCode::INVALID_REQUEST,
                    no_active_epic_guidance(&why),
                ));
            }
        }

        // Refuse locally knowable provision failures before provider probes,
        // brief/delivery-mode writes or the success-shaped enqueue receipt.
        let mut retarget_notice = None;
        if isolate
            && let Ok(repo) = crate::worktree::GitOperations::detect_repo_root(&self.inner.cas_root)
        {
            let focused_branch = ctx.factory_session.as_deref()
                .and_then(crate::ui::factory::preferred_epic_id_from_session_metadata_named)
                .and_then(|id| task_store.get(&id).ok())
                .and_then(|epic| epic.branch);
            retarget_notice = crate::ui::factory::preflight_spawn_base(
                &self.inner.cas_root,
                &repo,
                req.task_id.as_deref(),
                focused_branch.as_deref(),
            )
            .map_err(|error| Self::error(ErrorCode::INVALID_REQUEST, error))?;
        }

        let slots = if worker_names.is_empty() {
            count as usize
        } else {
            worker_names.len()
        };
        // Resource contention is checked immediately before worker-spec
        // resolution and queue insertion. This keeps a rejected request from
        // doing provider preflight work, and counts the full requested batch
        // so a request cannot bypass the fleet cap by queueing four workers at
        // once. `force=true` is an explicit operator override and remains
        // visible in the queued receipt.
        let config = crate::config::Config::load(&self.inner.cas_root).unwrap_or_default();
        let factory_config = config.factory();
        let build_guard = crate::factory_build_guard::inspect_for_task(
            &self.inner.cas_root,
            &factory_config,
            slots,
            preassigned_task.as_ref(),
        );
        let force_build_guard = req.force.unwrap_or(false);
        // Route only a single task, never silently split an ordered worker queue.
        // Accepted asks retain ownership; unsent asks yield to recovered local capacity.
        if req.task_ids.is_none()
            && let Some(task_id) = req.task_id.as_deref()
        {
            let sender = self.inner.resolve_live_supervisor_authority().ok().or_else(|| {
                ctx.supervisor_authorized.then(|| {
                    open_agent_store(&self.inner.cas_root).ok()?.list(None).ok()?
                        .into_iter().find(|agent| agent.role == cas_types::AgentRole::Supervisor
                            && agent.is_alive() && agent.factory_session == ctx.factory_session)
                }).flatten()
            });
            if let Some(sender) = sender {
                let (root, id, brief, config, guard) = (
                    self.inner.cas_root.clone(), task_id.to_string(), spawn_brief.clone(),
                    factory_config.clone(), build_guard.clone(),
                );
                let recipe = crate::factory_build_routing::Recipe::from_request(&req);
                let routed = tokio::task::spawn_blocking(move || {
                    let mut config = config;
                    // A forced local spawn releases a prior automatic route.
                    config.auto_route_builds &= !force_build_guard;
                    crate::factory_build_routing::route(&root, &sender, &id, brief.as_deref(), &recipe, &config, &guard)
                }).await.map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?
                    .map_err(|error| Self::error(ErrorCode::INVALID_REQUEST, error))?;
                if let Some(receipt) = routed { return Ok(Self::success(receipt)) }
            }
        }
        for id in &source_ids {
            let task = task_store.get(id).map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error.to_string()))?;
            crate::factory_build_routing::ensure_local_platform(&task)
                .map_err(|error| Self::error(ErrorCode::INVALID_REQUEST, error))?;
        }
        // gate[G-135 spawn]: Local builder capacity admission
        if !build_guard.violations().is_empty() && !force_build_guard {
            // The refusal names what could be freed; scan off the async executor.
            let (root, guard) = (self.inner.cas_root.clone(), build_guard.clone());
            let refused = tokio::task::spawn_blocking(move || guard.with_reclaimable_dirs(&root))
                .await
                .unwrap_or(build_guard);
            return Err(Self::error(
                ErrorCode::INVALID_REQUEST,
                crate::gates::tag("G-135", refused.refusal_message()),
            ));
        }
        let live_workers = crate::factory_build_routing::live_workers(&self.inner.cas_root)
            .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error))?;
        if !force_build_guard && let Some(refusal) = live_workers.refusal(&config, slots) {
            return Err(Self::error(ErrorCode::INVALID_REQUEST, refusal));
        }
        let mut build_guard_notice = build_guard.receipt_notice(force_build_guard);
        if build_guard.disabled || (force_build_guard && !build_guard.violations().is_empty()) {
            build_guard_notice = crate::gates::override_tag("G-135", build_guard_notice);
        }
        let throttle_notice =
            crate::factory_build_guard::throttle_notice(&factory_config, slots, &build_guard);
        // Resolve a concrete WorkerSpec per queued worker. Batch-level fields
        // remain the resolver defaults; `workers=[{...}]` is its final,
        // per-slot layer.
        let mut lane_snapshot = None;
        let mut registry_model = Vec::new();
        let (mut specs, mut lane_recipe, mut lane_warnings, default_sources_notice) =
            if let Some(lane) = req.lane.as_deref() {
                validate_lane_request(
                    lane,
                    req.cli.is_some(),
                    req.model.is_some(),
                    req.effort.is_some(),
                )
                .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error.to_string()))?;
                let snapshot = tokio::task::spawn_blocking(
                    crate::factory_preflight::collect_live_capability_snapshot,
                )
                .await
                .map_err(|error| {
                    Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        format!("failed to collect lane capability snapshot: {error}"),
                    )
                })?;
                let (specs, recipe, warnings) = build_lane_spawn_specs(
                    slots,
                    lane,
                    req.config_dir.as_deref(),
                    req.workers.as_deref(),
                    &snapshot,
                )
                .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error))?;
                lane_snapshot = Some(snapshot);
                (specs, recipe, warnings, String::new())
            } else {
                let (specs, sources_notice, registry_models) = resolve_spawn_specs_with_project_config(
                    slots,
                    req.cli.as_deref(),
                    req.model.as_deref(),
                    req.effort.as_deref(),
                    req.config_dir.as_deref(),
                    req.workers.as_deref(),
                    Some(self.inner.cas_root.join("config.toml")),
                )
                .map_err(|e| Self::error(ErrorCode::INVALID_PARAMS, e))?;
                registry_model = registry_models;
                (specs, String::new(), Vec::new(), sources_notice)
            };

        // Hosted DashScope is an explicit route with its own auth/model
        // preflight.  This is intentionally after spec resolution and before
        // queue insertion: an invalid hosted key cannot leave an apparently
        // runnable queue row, while local OpenCode rows remain unaffected.
        preflight_hosted_opencode_specs(&specs)
            .map_err(|e| Self::error(ErrorCode::INVALID_PARAMS, e))?;

        // `workers[].name` is optional, but when every slot names itself it
        // is equivalent to worker_names= and must become the actual visible
        // worker identity rather than merely receipt decoration.
        if worker_names.is_empty() && specs.iter().all(|spec| spec.name.is_some()) {
            worker_names = specs.iter().filter_map(|spec| spec.name.clone()).collect();
        }
        // Resolve concrete names before binding, while the producer can still
        // refuse without creating a queue row or pre-assigning a task.
        if isolate {
            let requested = if worker_names.is_empty() {
                specs.iter().map(|spec| spec.name.clone()).collect()
            } else { worker_names.iter().cloned().map(Some).collect() };
            worker_names = spawn_names::allocate(self.inner.cas_root.clone(), req.task_id.clone(), requested, next_name)
                .await.map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error))?;
        }

        // Capture the requesting account separately for each resolved
        // harness; a Claude supervisor's profile must never become a Codex
        // worker's CODEX_HOME (or vice versa).
        for spec in &mut specs {
            spec.requester_config_dir = ctx
                .requester_from_env
                .then(|| requester_account_dir(spec.cli))
                .flatten();
            spec.requester_secure_storage_dir = ctx
                .requester_from_env
                .then(|| requester_secure_storage_dir(spec.cli))
                .flatten();
        }

        let lane_automatic_accounts = specs.iter().map(|spec| spec.config_dir.is_none()
            && factory_config.codex_home.as_deref().is_none_or(|home| home.trim().is_empty())).collect::<Vec<_>>();
        let account_policy = crate::account_selection::load_policy(Some(&self.inner.cas_root));
        let mut account_selection_notice = recommend_spawn_accounts(&mut specs, req.lane.is_some(), &factory_config, &account_policy, chrono::Utc::now(), |provider| {
            let home = dirs::home_dir().ok_or_else(|| std::io::Error::other("home directory unavailable"))?;
            crate::account_registry::collect_for(provider, &home, false)
        }).map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error))?;
        if let (Some(lane), Some(snapshot)) = (req.lane.as_deref(), lane_snapshot.as_ref()) {
            let previous_harnesses = specs.iter().map(|spec| spec.cli).collect::<Vec<_>>();
            (lane_recipe, lane_warnings) = resolve_spawn_lane_accounts(lane, &mut specs, &lane_automatic_accounts, snapshot, cas_mux::gateway::codex_hub_models(&self.inner.cas_root).as_deref(), &account_policy, chrono::Utc::now(), || {
                let home = dirs::home_dir().ok_or_else(|| std::io::Error::other("home directory unavailable"))?;
                crate::account_registry::collect_for(crate::accounts::Provider::Codex, &home, false)
            })
                .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error))?;
            if specs.iter().zip(&previous_harnesses).any(|(spec, previous)| spec.cli != *previous) {
                for (spec, previous) in specs.iter_mut().zip(previous_harnesses) {
                    if spec.cli != previous {
                        spec.requester_config_dir = ctx.requester_from_env.then(|| requester_account_dir(spec.cli)).flatten();
                        spec.requester_secure_storage_dir = ctx.requester_from_env.then(|| requester_secure_storage_dir(spec.cli)).flatten();
                    }
                }
                account_selection_notice.push_str(&recommend_spawn_accounts(&mut specs, true, &factory_config, &account_policy, chrono::Utc::now(), |provider| {
                    let home = dirs::home_dir().ok_or_else(|| std::io::Error::other("home directory unavailable"))?;
                    crate::account_registry::collect_for(provider, &home, false)
                }).map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error))?);
            }
        }
        let account_error = |error: String| Self::error(ErrorCode::INVALID_PARAMS,
            format!("{error}{account_selection_notice}{default_sources_notice}"));

        // Resolve configured preferences and recommendations through the same
        // existing-account validation as explicit config_dir, before queueing.
        if let Some(home) = dirs::home_dir() {
            crate::account_registry::resolve_worker_accounts(&mut specs, &home)
                .map_err(|error| account_error(error.to_string()))?;
        }

        // Preserve the existing install refusal when no Codex CLI is on PATH.
        // The account preflight is meaningful only after a binary can probe it.
        // A lane has already resolved candidates against capability evidence.
        let strict_cli = true;
        if req.lane.is_none()
            && specs.iter().any(|spec| spec.cli == cas_mux::SupervisorCli::Codex)
            && !cas_factory::probe::codex_binary_present()
        {
            cas_factory::apply_codex_fallback(
                &mut specs,
                strict_cli,
                Some(default_worker_model_for_cli(cas_mux::SupervisorCli::Claude)),
            )
            .map_err(|e| Self::error(ErrorCode::INVALID_PARAMS, e.to_string()))?;
        }

        // cas-3857: a registry-default model the chosen account cannot run
        // moves to the next registry recipe it can, instead of refusing.
        let mut model_fallback_notices = fall_back_registry_codex_models(
            &mut specs,
            &registry_model,
            chrono::Utc::now(),
            &|| installed_codex_version(crate::bounded_process::Deadline::after(ACCOUNT_PREFLIGHT_BUDGET)),
        );

        for spec in &specs {
            if spec.cli == cas_mux::SupervisorCli::Codex
                && let Some(config_dir) = spec.config_dir.as_deref()
            {
                preflight_codex_config_dir(config_dir)
                    .map_err(&account_error)?;
            }
        }

        // Validate the resolved or recommended account before the legacy
        // strict fallback can hide an unusable Codex home behind a generic
        // auth error. This gate precedes queue insertion and worktree creation.
        preflight_account_auth(&specs).map_err(&account_error)?;

        // A caller who requested Codex must either receive Codex or an
        // actionable refusal. Rewriting the provider/tier to Claude here is
        // a cost and capability change the supervisor did not approve.
        let mut notices = if req.lane.is_some() {
            // Lane resolution owns capability-aware substitution and warning
            // semantics. The legacy fallback must not rewrite a selected lane
            // route after its receipt has been constructed.
            Vec::new()
        } else {
            cas_factory::apply_codex_fallback(
                &mut specs,
                strict_cli,
                Some(default_worker_model_for_cli(cas_mux::SupervisorCli::Claude)),
            )
            .map_err(|error| account_error(error.to_string()))?
        };
        notices.append(&mut model_fallback_notices);
        let mut config_dir_warnings = Vec::new();
        for spec in &specs {
            if spec.cli == cas_mux::SupervisorCli::Codex
                && let Some(config_dir) = spec.config_dir.as_deref().or(spec.requester_config_dir.as_deref())
            {
                preflight_codex_config_dir(config_dir)
                    .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error))?;
            }
            if spec.cli == cas_mux::SupervisorCli::Claude
                && let Some(config_dir) = spec.config_dir.as_deref()
            {
                preflight_claude_config_dir(config_dir)
                    .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error))?;
            }
            if (spec.config_dir.is_some() || spec.requester_config_dir.is_some())
                && !account_dir_supported(spec.cli)
            {
                config_dir_warnings.push(format!(
                    "config_dir has no account plumbing for {}; the resolved worker will not receive an account directory",
                    spec.cli.backend().name()
                ));
            }
        }
        for notice in notices.iter().chain(config_dir_warnings.iter()) {
            tracing::warn!(target: "cas::factory", "{notice}");
        }
        let codex_fallback_notice = (!notices.is_empty())
            .then(|| format!("\nWarning: {}", notices.join("\nWarning: ")))
            .unwrap_or_default();
        let account_links_notice = dirs::home_dir()
            .map(|home| spawn_account_links_notice(&specs, &home))
            .unwrap_or_default();
        let config_dir_notice = (!config_dir_warnings.is_empty())
            .then(|| format!("\nWarning: {}", config_dir_warnings.join("\nWarning: ")))
            .unwrap_or_default();
        let connector_notices =
            cas_mux::worker_resources::claude_connector_notices(&self.inner.cas_root, &specs);
        let connector_notice = (!connector_notices.is_empty())
            .then(|| format!("\nWarning: {}", connector_notices.join("\n")))
            .unwrap_or_default();
        // Stamp the resolved lane on every spec after all recipe mutation, so
        // the queue row, launch env, agent metadata and turn spend agree.
        let slot_lanes = spawn_slot_lanes(
            req.lane.as_deref(),
            req.cli.is_some() || req.model.is_some() || req.effort.is_some(),
            req.workers.as_deref(),
            specs.len(),
        );
        for (spec, lane) in specs.iter_mut().zip(slot_lanes) {
            spec.lane = lane;
        }
        // Keep the legacy single-WorkerSpec queue payload for a uniform batch
        // that did not request MCP per-worker overrides. Besides preserving
        // existing consumers, this lets the daemon retain its inexpensive
        // clone-at-launch path. A project `[[factory.workers]]` difference
        // (including a configured name/account) requires the resolved vector.
        let legacy_single_spec_payload = req.workers.is_none()
            && specs
                .first()
                .is_some_and(|first| specs.iter().all(|spec| spec == first));
        let spec_json_owned = if legacy_single_spec_payload {
            serde_json::to_string(&specs[0])
        } else {
            serde_json::to_string(&specs)
        }
        .map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("failed to serialize worker specs: {e}"),
            )
        })?;

        let spec_summary = spawn_specs_summary(&specs, &worker_names);
        let lane_notice = req
            .lane
            .as_deref()
            .map(|lane| {
                let mut notice =
                    format!("\nLane request: lane={lane} resolved recipe={lane_recipe}");
                for warning in &lane_warnings {
                    notice.push_str(&format!("\nWarning: {warning}"));
                }
                notice
            })
            .unwrap_or_default();
        let spec_warning = spawn_warning_for_request(
            req.lane.is_some(),
            req.model.is_some(),
            req.effort.is_some(),
            legacy_single_spec_payload,
            &spec_json_owned,
            &specs,
        );
        let isolation_warning = if isolate {
            String::new()
        } else {
            "\nWARNING — NON-ISOLATED SHARED-CHECKOUT RISK: every spawned worker uses the same working directory and mutable HEAD. Another worker can switch HEAD between tool calls, causing commits to land on a foreign factory branch; an explicit HEAD:<mine> push can graft that worker's commits onto the caller's remote branch; and SKILL.md guidance can change on disk mid-session. Prefer isolate=true. Commit/merge/push guards will refuse unless the checkout is still on the calling worker's exact factory/<name> branch.".to_string()
        };

        // cas-bebc (GH #1023 finding 9): registering a worker under a name
        // another live session's worker holds supersedes, and so reaps, that
        // worker. Refuse the name instead of warning after the fact.
        if let Some(refusal) = worker_names.iter().find_map(|name| {
            crate::factory_session_scope::foreign_owner_in_store(
                &self.inner.cas_root,
                |agents, caller, now| {
                    crate::factory_session_scope::foreign_owner_of_worker(Some(&self.inner.cas_root), agents, caller, name, now)
                },
            )
            .map(|(owner, caller)| {
                owner.refusal(&format!("spawn_workers worker_names={name}"), &caller)
            })
        }) {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                crate::gates::tag("G-93", format!("{refusal} Pick a different worker name.")),
            ));
        }

        // GH #699: spawning while a second supervisor session is live on this
        // clone puts two fleets on one `.cas/` state, where either supervisor's
        // reset/merge/shutdown can reap the other's workers. Say so in the
        // receipt, before the workers exist rather than after one is reaped.
        //
        // A warning, not a refusal: an operator may deliberately run two panes
        // on one checkout, and grounding their spawn on a heuristic would be a
        // worse failure than an unmissable notice.
        let shared_clone_notice = open_agent_store(&self.inner.cas_root)
            .ok()
            .and_then(|store| store.list(None).ok())
            .and_then(|agents| {
                crate::factory_supervisor_overlap::shared_clone_warning(
                    &agents,
                    &self.inner.cas_root,
                    chrono::Utc::now(),
                )
            })
            .map(|warning| format!("\nWARNING — SHARED-CLONE SUPERVISOR OVERLAP: {warning}"))
            .unwrap_or_default();

        let factory_session = ctx.factory_session.clone();
        if let Some(delivery_mode) = requested_delivery_mode {
            let session = factory_session.as_deref().ok_or_else(|| {
                Self::error(
                    ErrorCode::INVALID_REQUEST,
                    "delivery_mode requires an active factory session (CAS_FACTORY_SESSION is not set)",
                )
            })?;
            persist_session_metadata_delivery_mode_at(&metadata_path(session), delivery_mode)
                .map_err(|error| {
                    Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        format!("failed to persist factory delivery mode: {error}"),
                    )
                })?;
        }
        let delivery_mode_notice = requested_delivery_mode
            .map(|mode| format!("\nDelivery mode: {mode}"))
            .unwrap_or_default();
        // Legacy rows carry requester selectors in their own columns. New
        // multi-worker rows persist the provider-correct selectors on every
        // WorkerSpec, so the daemon never flattens distinct accounts again.
        let requester_config_dir = (specs.len() == 1)
            .then(|| specs[0].requester_config_dir.as_deref())
            .flatten();
        let requester_secure_storage_dir = (specs.len() == 1)
            .then(|| specs[0].requester_secure_storage_dir.as_deref())
            .flatten();
        // cas-ee68: store the brief on the task before the worker exists, so
        // the spawn message can quote it and task show/start list it.
        let triage_notice = crate::finding_triage::staffing_notice(&self.inner.cas_root, &source_ids);
        let brief_delivery_note = match (spawn_brief.as_deref(), req.task_id.as_deref()) {
            (Some(brief), Some(task_id)) => {
                let note = crate::ui::factory::daemon::runtime::queue_and_events::spawn_brief_note(
                    brief,
                    chrono::Utc::now(),
                );
                task_store.append_note(task_id, &note).map_err(|e| {
                    Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        format!(
                            "spawn_brief could not be stored on {task_id}; no worker was queued: {e}"
                        ),
                    )
                })?;
                format!(
                    "\nSupervisor brief: stored on {task_id} and quoted in the worker's spawn \
                     message, so it is read before task start.{}",
                    crate::task_assignment::test_policy_note(brief),
                )
            }
            _ => "\nSupervisor brief: none supplied or delivered. Pass spawn_brief with task_id \
                  so the worker reads it before task start; a message sent after registration can \
                  arrive after the worker has started."
                .to_string(),
        };

        let request_id = queue
            .enqueue_spawn_with_task_queue(
                count,
                &worker_names,
                isolate,
                Some(spec_json_owned.as_str()),
                factory_session.as_deref(),
                req.task_id.as_deref(),
                requester_config_dir,
                requester_secure_storage_dir,
                req.task_ids.as_deref().unwrap_or_default(),
            )
            .map_err(|e| {
                Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    format!("Failed to queue spawn request: {e}"),
                )
            })?;
        super::mutation_receipt::spawn_queued(request_id, &connector_notice);

        // cas-ea9c (GH #1005): prefetch the issues the pre-assigned task
        // cites while the worker boots. The supervisor holds the GitHub
        // credentials the worker is spawned without.
        if let Some(task) = req
            .task_id
            .as_deref()
            .and_then(|task_id| task_store.get(task_id).ok())
        {
            crate::github_issue_attach::spawn_attach_cited_issues(&self.inner.cas_root, &task);
        }

        let mut task_id_note = req
            .task_id
            .as_ref()
            .map(|id| {
                format!("\nTask: {id} will be pre-assigned once the worker boots{stale_assignee_notice}")
            })
            .unwrap_or_default();
        // cas-0078: peer findings, measured before the queue row existed.
        task_id_note.push_str(&peer_notice);
        if let Some(notice) = retarget_notice {
            task_id_note.push_str(&format!("\n{notice}"));
        }
        if let Some(warning) = preassigned_task.as_ref().and_then(|task| {
            use crate::mcp::tools::core::task::repo_context;
            let epic = task_store.get_parent_epic(&task.id).ok().flatten();
            let target = repo_context::effective_task_work_target(task, epic.as_ref())?;
            let context = repo_context::resolve_repo_context(&self.inner.cas_root, &target).ok()?;
            repo_context::landed_task_warning(&context, &task.id)
        }) {
            task_id_note.push_str(&format!("\n{warning}"));
        }
        let request_id_text = request_id.to_string();
        let count_text = count.to_string();
        let worker_names_text = worker_names.join(",");
        let _ = crate::hooks::handlers::session_hygiene::append_factory_session_event(
            &self.inner.cas_root,
            "workers_spawn_queued",
            &[
                ("request_id", &request_id_text),
                ("count", &count_text),
                ("workers", &worker_names_text),
                ("task_id", req.task_id.as_deref().unwrap_or("")),
                ("isolate", if isolate { "true" } else { "false" }),
                (
                    "delivery_mode",
                    requested_delivery_mode
                        .map(|mode| mode.to_string())
                        .as_deref()
                        .unwrap_or(""),
                ),
            ],
        );

        // GH #60: the receipt confirms queue insertion and NOTHING about
        // liveness — it had the same shape whether a worker registered or the
        // queue was never consumed at all. Say so, and name the request id as
        // the handle to resolve it with, so a caller cannot read "Queued" as
        // "dispatched".
        let liveness_note = format!(
            "\nNOT YET CONFIRMED: this only means the request was queued. Call worker_status \
             to resolve request {request_id} to a worker and a state (registered / FAILED); \
             do not report dispatch complete until it shows registered."
        );
        // Recall is response-only and adds nothing when the shared BM25 index
        // has no useful project-local rule, memory or epic result. cas-3e41
        // (GH #993): recall for the work being spawned — the pre-assigned
        // task, else the session's pinned epic — not whichever open epic the
        // store happens to list first.
        let recall_subject = req
            .task_id
            .as_deref()
            .and_then(|task_id| task_store.get(task_id).ok())
            .or_else(|| {
                let session = ctx.factory_session.clone()?;
                let raw = std::fs::read_to_string(metadata_path(&session)).ok()?;
                let metadata =
                    serde_json::from_str::<crate::ui::factory::SessionMetadata>(&raw).ok()?;
                let epic_id = metadata
                    .pinned_epic_id
                    .or(metadata.epic_id)
                    .filter(|id| !id.trim().is_empty())?;
                task_store.get(epic_id.trim()).ok()
            })
            .or_else(|| {
                task_store.list(None).ok().and_then(|tasks| {
                    tasks.into_iter().find(|task| {
                        task.task_type == TaskType::Epic && task.status != TaskStatus::Closed
                    })
                })
            });
        let release_subject = req.task_id.as_deref()
            .and_then(|id| task_store.get(id).ok())
            .or_else(|| ctx.factory_session.as_deref()
                .and_then(crate::ui::factory::preferred_epic_id_from_session_metadata_named)
                .and_then(|id| task_store.get(&id).ok()));
        let release_notice = release_subject.as_ref().map(|subject| {
            crate::mcp::tools::core::task::lifecycle::epic_lane::published_release_note(
                &self.inner.cas_root, task_store.as_ref(), subject,
            )
        }).unwrap_or_default();
        let related_context = recall_subject
            .and_then(|subject| {
                self.inner.related_recall_excluding(
                    &crate::mcp::tools::core::task::lifecycle::task_recall_query(
                        &subject.title,
                        &subject.labels,
                        &subject.description,
                    ),
                    Some(&subject.id),
                )
            })
            .unwrap_or_default();

        let msg = if worker_names.is_empty() {
            format!(
                "Queued spawn request for {count} worker(s) (request ID: {request_id})\nWorker spec: {spec_summary}{account_selection_notice}{account_links_notice}{lane_notice}{default_sources_notice}{spec_warning}{codex_fallback_notice}{config_dir_notice}{connector_notice}{isolation_warning}{shared_clone_notice}{delivery_mode_notice}{task_id_note}{brief_delivery_note}{triage_notice}{build_check_notice}{build_guard_notice}{throttle_notice}{liveness_note}{release_notice}{related_context}"
            )
        } else {
            format!(
                "Queued spawn request for worker(s): {} (request ID: {})\nWorker spec: {spec_summary}{account_selection_notice}{account_links_notice}{lane_notice}{default_sources_notice}{spec_warning}{codex_fallback_notice}{config_dir_notice}{connector_notice}{isolation_warning}{shared_clone_notice}{delivery_mode_notice}{task_id_note}{brief_delivery_note}{triage_notice}{build_check_notice}{build_guard_notice}{throttle_notice}{liveness_note}{release_notice}{related_context}",
                worker_names.join(", "),
                request_id
            )
        };

        crate::quality_ledger::worker_spawned(
            &self.inner.cas_root,
            req.task_id.as_deref(),
            None,
        );

        Ok(Self::success(msg))
    }

    /// Arm or release the director's session-scoped worker hold gate.
    ///
    /// The environment-derived role check is the same workflow guardrail used
    /// by other supervisor-only operations. It is not an adversarial security
    /// boundary; factory process ownership remains the trust boundary.
    /// Restart the factory daemon's spawn queue without touching the session
    /// (cas-73b5, GH #970).
    ///
    /// Records a reset request the daemon applies on its next loop pass. If
    /// the loop is wedged, its watchdog first kills hung git/gh/ssh helpers so
    /// the pass can finish. Returns the current queue health so the caller
    /// sees what it is recovering from.
    pub(super) async fn factory_restart_spawn_queue(
        &self,
        _req: FactoryRequest,
    ) -> Result<CallToolResult, McpError> {
        use crate::harness_policy::is_supervisor_from_env;

        if !is_supervisor_from_env() {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                "coordination restart_spawn_queue rejected: only the supervisor may restart the \
                 factory spawn queue",
            ));
        }
        let factory_session = current_factory_session().ok_or_else(|| {
            Self::error(
                ErrorCode::INVALID_REQUEST,
                "restart_spawn_queue requires an active factory session (CAS_FACTORY_SESSION is \
                 not set)",
            )
        })?;
        let requester = self
            .inner
            .get_agent_id()
            .unwrap_or_else(|_| "supervisor".to_string());
        crate::factory_daemon_health::request_reset(
            &self.inner.cas_root,
            &factory_session,
            &requester,
        )
        .map_err(|error| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Could not record the spawn-queue restart request: {error}"),
            )
        })?;
        let health = crate::factory_daemon_health::worker_status_section(
            &self.inner.cas_root,
            &factory_session,
        );
        let health = if health.is_empty() {
            "Spawn queue health: no stall detected.".to_string()
        } else {
            health.trim_end().to_string()
        };
        Ok(Self::success(format!(
            "Spawn-queue restart requested for factory session '{factory_session}'. The daemon \
             applies it on its next loop pass: the in-flight spawn is abandoned and dequeued \
             actions that have not run are dropped. You will get a message naming what to \
             re-issue. If the loop is wedged, its watchdog first kills hung git/gh/ssh helper \
             processes; no pane is touched. Check `worker_status` for the result.\n\n{health}"
        )))
    }

    /// Ask the daemon to replace only this supervisor's pane (cas-b492).
    pub(super) async fn factory_restart_supervisor(
        &self,
        _req: FactoryRequest,
    ) -> Result<CallToolResult, McpError> {
        use crate::harness_policy::is_supervisor_from_env;

        if !is_supervisor_from_env() {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                "restart_supervisor rejected: only the supervisor may restart itself",
            ));
        }
        let factory_session = current_factory_session().ok_or_else(|| {
            Self::error(
                ErrorCode::INVALID_REQUEST,
                "restart_supervisor requires an active factory session (CAS_FACTORY_SESSION is \
                 not set)",
            )
        })?;
        let requester = self
            .inner
            .get_agent_id()
            .unwrap_or_else(|_| "supervisor".to_string());
        crate::factory_daemon_health::request_supervisor_restart(
            &self.inner.cas_root,
            &factory_session,
            &requester,
        )
        .map_err(|error| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Could not record the supervisor restart request: {error}"),
            )
        })?;
        Ok(Self::success(format!(
            "Supervisor restart requested for factory session '{factory_session}'. Within about \
             a second the daemon ends this session and starts a new one with the factory's boot \
             harness, model and effort. Workers keep their tasks, panes and leases. If this \
             session is still running after 10 seconds, the restart did not happen: a refusal \
             arrives as a message, and silence means the running daemon predates this action."
        )))
    }

    /// cas-dffe (GH #145): reset a worker's context for real, and prove it —
    /// or fail loudly.
    ///
    /// The old implementation enqueued the four characters `/clear` as an
    /// ordinary message. A Claude worker under Agent Teams therefore received
    /// the *string* "/clear" in its inbox, acknowledged it as a teammate note,
    /// and carried on with its whole conversation loaded — while this tool
    /// reported `Queued /clear for <worker>`. Six such calls across four
    /// workers in one session all "succeeded" and none reset anything.
    ///
    /// What happens now, per target:
    ///
    /// 1. Resolve the recipient's harness. A harness with no verified in-place
    ///    reset command is refused here, before anything is queued
    ///    ([`crate::factory_context_reset::context_reset_command`]).
    /// 2. Snapshot the recipient's existing session transcripts.
    /// 3. Queue a control command — the
    ///    [`crate::factory_context_reset::CONTEXT_RESET_CONTROL`] sentinel, not
    ///    readable text — which the daemon hard-routes to the PTY and delivers
    ///    as the harness's own command.
    /// 4. Wait (bounded) for the post-condition: a NEW session transcript whose
    ///    head records the `/clear`. That is the "new conversation id" evidence
    ///    the supervisor could never get before, and it is measured, not
    ///    assumed.
    /// 5. On confirmation, record the new session id on the agent so
    ///    `worker_status` follows the live transcript (its context band resets
    ///    with it) instead of reading the dead pre-reset file forever.
    ///
    /// If step 4 does not land inside the window the call returns an **error**
    /// naming exactly what was and was not observed. A reset Cassy cannot prove
    /// is never reported as a success.
    pub(super) async fn factory_clear_context(
        &self,
        req: FactoryRequest,
    ) -> Result<CallToolResult, McpError> {
        self.factory_clear_context_impl(req).await.map_err(|mut error| {
            // Codex delegates to safe recycling; the caller still requested
            // clear_context. Keep that action on every error, including
            // post-condition failures after a Claude control was queued.
            // A neutral prefix preserves whether the reset was attempted.
            error.message = format!("clear_context: {}", error.message).into();
            error
        })
    }

    async fn factory_clear_context_impl(
        &self,
        req: FactoryRequest,
    ) -> Result<CallToolResult, McpError> {
        use crate::factory_context_reset as reset;
        use crate::store::{open_agent_store, open_prompt_queue_store};
        use cas_types::{AgentRole, AgentStatus};

        let target = req.target.clone().ok_or_else(|| {
            Self::error(
                ErrorCode::INVALID_PARAMS,
                "target required for clear_context",
            )
        })?;

        // Validate target is an owned worker when supervisor scoping applies
        if target != "all_workers" && target != "supervisor" {
            if let Some(owned) = supervisor_owned_workers() {
                if !owned.contains(&target) {
                    return Err(Self::error(
                        ErrorCode::INVALID_PARAMS,
                        format!(
                            "Worker '{}' not owned by this supervisor. Owned: {}",
                            target,
                            owned.into_iter().collect::<Vec<_>>().join(", ")
                        ),
                    ));
                }
            }
        }

        let agent_store = open_agent_store(&self.inner.cas_root).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to open agent store: {e}"),
            )
        })?;
        let factory_session = current_factory_session();
        let owned = supervisor_owned_workers();
        let live_agents: Vec<_> = agent_store.list(None).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to list agents: {e}"),
            )
        })?.into_iter()
            // An idle registration is still the current worker. Ignoring it
            // can select an older active row with a different harness recipe.
            .filter(|agent| matches!(agent.status, AgentStatus::Active | AgentStatus::Idle))
            .collect();

        // Resolve the concrete recipients. `all_workers` fans out over this
        // supervisor's live workers; every other target names exactly one.
        let recipients: Vec<cas_types::Agent> = if target == "all_workers" {
            live_agents
                .iter()
                .filter(|agent| {
                    agent.role == AgentRole::Worker
                        && agent.visible_to_factory_session(factory_session.as_deref())
                        && owned.as_ref().is_none_or(|set| set.contains(&agent.name))
                })
                .cloned()
                .collect()
        } else {
            let found = live_agents
                .iter()
                .find(|agent| agent.name == target
                    && agent.visible_to_factory_session(factory_session.as_deref()))
                .cloned()
                .ok_or_else(|| {
                    Self::error(
                        ErrorCode::INVALID_PARAMS,
                        format!(
                            "No live agent named '{target}' — cannot reset the context of an \
                             agent Cassy cannot see. Check `worker_status`."
                        ),
                    )
                })?;
            vec![found]
        };

        if recipients.is_empty() {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                "No live workers to reset.".to_string(),
            ));
        }

        // Codex's `/clear` resets in place but leaves no record Cassy can
        // attribute to a worker until its next turn (cas-c3f3), so a lone Codex
        // worker is recycled, which Cassy can confirm. Mixed `all_workers`
        // calls refuse their Codex recipients below.
        // cas-24f3: resolve the harness exactly as the recycle recipe does, so
        // a Codex row misrecorded as Claude is not sent down the Claude path.
        if recipients.len() == 1
            && recipients[0].role == AgentRole::Worker
            && context_reset_cli(&recipients[0]) == cas_mux::SupervisorCli::Codex
        {
            let mut recycle_req = req;
            recycle_req.action = "recycle_worker".to_string();
            recycle_req.target = Some(recipients[0].name.clone());
            return self.factory_recycle_worker(recycle_req).await;
        }

        let queue = open_prompt_queue_store(&self.inner.cas_root).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to open message queue: {e}"),
            )
        })?;
        let caller = self.inner.get_agent_id().ok();
        let source = caller.clone().unwrap_or_else(|| "unknown".to_string());
        // cas-d9a8: stamp the reset control row with the registry id of the
        // caller CAS actually resolved. `source` above falls back to the string
        // "unknown", which is not an identity, so the stamp is taken from a
        // real agent row or omitted entirely.
        let source_agent = agent_store.get(&source).ok();
        let resume_source =
            resume_brief_sender(source_agent.as_ref(), &live_agents, factory_session.as_deref());
        let queue_origin = source_agent
            .map(|agent| cas_store::QueueOrigin::RegisteredAgent { agent_id: agent.id });

        // Pre-flight every recipient BEFORE queueing anything: an unsupported
        // harness or an unlocatable transcript directory means Cassy could never
        // confirm the reset, so it must not claim one.
        struct PendingReset {
            agent: cas_types::Agent,
            watch: reset::ResetWatch,
            row: i64,
            withdrawal: Option<Result<bool, String>>,
        }
        let mut pending: Vec<PendingReset> = Vec::new();
        let mut refusals: Vec<String> = Vec::new();

        for agent in recipients {
            let cli = context_reset_cli(&agent);
            if reset::context_reset_command(cli).is_none() {
                refusals.push(format!(
                    "{}: {}",
                    agent.name,
                    reset::unsupported_reason(cli)
                ));
                continue;
            }
            if cli == cas_mux::SupervisorCli::Codex && agent.role == AgentRole::Supervisor {
                refusals.push(format!(
                    "{}: a Codex supervisor's in-place /clear leaves nothing Cassy can attribute to \
                     it until its next turn, and a supervisor cannot be recycled, so Cassy did not \
                     attempt a reset.",
                    agent.name
                ));
                continue;
            }
            if cli == cas_mux::SupervisorCli::Codex {
                refusals.push(format!(
                    "{}: a Codex worker is reset by recycling it, because its in-place /clear leaves \
                     nothing Cassy can attribute to the worker until its next turn. Name it \
                     (clear_context target={}) to recycle it.",
                    agent.name, agent.name
                ));
                continue;
            }
            let Some(clone_path) = agent.metadata.get("clone_path").cloned() else {
                refusals.push(format!(
                    "{}: no clone_path recorded for this worker, so Cassy cannot locate its session \
                     transcripts and could not verify a reset. Refusing rather than reporting an \
                     unverifiable success.",
                    agent.name
                ));
                continue;
            };
            let watch = if cli == cas_mux::SupervisorCli::Agy {
                let Some(state) = cas_pty::agy_state_dir().filter(|state| state.join("brain").is_dir())
                else {
                    refusals.push(format!(
                        "{}: no agy state directory with a brain folder found, so Cassy could not \
                         verify a reset and did not attempt one.",
                        agent.name
                    ));
                    continue;
                };
                reset::ResetWatch::agy(state, clone_path)
            } else if cli == cas_mux::SupervisorCli::Grok {
                use crate::cli::factory::wedged::{ProcessTable, RealProcessTable, find_worker_pid};
                let Some(pid) = find_worker_pid(&RealProcessTable, &agent.name) else {
                    refusals.push(format!(
                        "{}: no running Grok process found for this worker, so Cassy could not \
                         attribute a new session to it and did not attempt a reset.",
                        agent.name
                    ));
                    continue;
                };
                let Some(sessions) = RealProcessTable
                    .environ(pid)
                    .as_deref()
                    .and_then(grok_sessions_dir_from_environ)
                else {
                    refusals.push(format!(
                        "{}: could not read a Grok home (GROK_HOME or HOME) from the worker \
                         process's environment, so Cassy could not verify a reset and did not \
                         attempt one.",
                        agent.name
                    ));
                    continue;
                };
                let session = agent.cc_session_id.clone().unwrap_or_default();
                match reset::ResetWatch::grok(
                    reset::grok_sessions_dir_for(&sessions, &clone_path),
                    sessions.with_file_name("active_sessions.json"),
                    pid,
                    &session,
                ) {
                    Ok(watch) => watch,
                    Err(reason) => {
                        refusals.push(format!(
                            "{}: {reason}, so Cassy could not verify a reset and did not attempt one.",
                            agent.name
                        ));
                        continue;
                    }
                }
            } else {
                let dirs = reset::transcript_dirs_for(&clone_path);
                if dirs.is_empty() {
                    refusals.push(format!(
                        "{}: no Claude project directory found for {clone_path} under {}. Cassy could \
                         not verify a reset, so it did not attempt one.",
                        agent.name,
                        reset::claude_config_roots()
                            .iter()
                            .map(|root| root.display().to_string())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                    continue;
                }
                if let Some(evidence) = reset::prompt_overflow_failure_evidence(&dirs) {
                    refusals.push(format!(
                        "{}: refusing clear_context because the Claude harness is in a terminal prompt-overflow failure loop ({}). Use shutdown_workers + spawn_workers to recycle it; retrying /clear would add another failed prompt.",
                        agent.name,
                        evidence.display()
                    ));
                    continue;
                }
                reset::ResetWatch::claude(dirs)
            };
            pending.push(PendingReset { agent, watch, row: 0, withdrawal: None });
        }

        if pending.is_empty() {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                format!(
                    "No context reset was attempted:\n  • {}",
                    refusals.join("\n  • ")
                ),
            ));
        }

        for item in &mut pending {
            item.row = queue
                .enqueue_urgent_with_outcome(
                    &source,
                    &item.agent.name,
                    reset::CONTEXT_RESET_CONTROL,
                    factory_session.as_deref(),
                    Some(reset::CONTEXT_RESET_SUMMARY),
                    Some(cas_store::NotificationPriority::Critical),
                    // Control rows take the interrupt-and-inject lane: a worker
                    // mid-turn must have its turn broken before the reset
                    // command can be typed, and two resets in a row must never
                    // be content-deduped into one.
                    true,
                    queue_origin.as_ref(),
                )
                .map_err(|e| {
                    Self::error(
                        ErrorCode::INTERNAL_ERROR,
                        format!("Failed to queue context reset for {}: {e}", item.agent.name),
                    )
                })?
                .id();
        }

        // Wait for the post-condition. Polling the filesystem is what makes the
        // result verifiable: the daemon can only prove it typed bytes into a
        // pane, and "bytes typed" is precisely the evidence that was never
        // enough (GH #145).
        let deadline = std::time::Instant::now() + reset::confirmation_timeout();
        let mut confirmed: Vec<(String, reset::ContextResetEvidence, String)> = Vec::new();
        // cas-e9fc: resets whose worker row was gone once the new session
        // appeared, and whether Cassy could restore the registration.
        let mut lost: Vec<(String, reset::ContextResetEvidence, Result<(), String>)> = Vec::new();
        let mut outstanding: Vec<PendingReset> = pending;
        loop {
            tokio::time::sleep(reset::CONFIRMATION_POLL).await;
            let expired = std::time::Instant::now() >= deadline;
            if expired {
                for item in &mut outstanding {
                    item.withdrawal = Some(
                        queue
                            .withdraw_unclaimed(
                                item.row,
                                "context reset withdrawn: not confirmed before the timeout",
                            )
                            .map_err(|error| error.to_string()),
                    );
                }
            }
            outstanding.retain(|item| {
                if matches!(item.withdrawal, Some(Ok(true))) {
                    return true;
                }
                let injected = queue
                    .message_delivery_report(item.row)
                    .ok()
                    .flatten()
                    .is_some_and(|report| report.delivered_at.is_some());
                match item.watch.detect(injected) {
                    Some(evidence) => {
                        let previous = item
                            .agent
                            .cc_session_id
                            .clone()
                            .unwrap_or_else(|| item.agent.id.clone());
                        // Point Cassy's transcript resolution at the live session
                        // so worker_status/worker_activity/is-wedged stop
                        // reading the pre-reset file (AC4).
                        let registration = match &item.watch {
                            reset::ResetWatch::Agy { state, .. } => {
                                match cas_pty::record_agy_conversation_in(state, &previous, &evidence.session_id) {
                                    Ok(_) => ResetRegistration::Recorded,
                                    Err(error) => ResetRegistration::Unrecorded(error.to_string()),
                                }
                            }
                            reset::ResetWatch::Claude { .. } | reset::ResetWatch::Grok { .. } => {
                                record_reset_registration(agent_store.as_ref(), &item.agent, &evidence.session_id)
                            }
                        };
                        match registration {
                            ResetRegistration::Recorded => {
                                confirmed.push((item.agent.name.clone(), evidence, previous));
                            }
                            ResetRegistration::Unrecorded(error) => {
                                tracing::warn!(
                                    agent = %item.agent.name,
                                    %error,
                                    "cas-dffe: context reset confirmed but recording the new session \
                                     id failed; worker_status will keep resolving the old transcript"
                                );
                                confirmed.push((item.agent.name.clone(), evidence, previous));
                            }
                            ResetRegistration::Restored => {
                                lost.push((item.agent.name.clone(), evidence, Ok(())));
                            }
                            ResetRegistration::RestoreFailed(error) => {
                                lost.push((item.agent.name.clone(), evidence, Err(error)));
                            }
                        }
                        false
                    }
                    None => true,
                }
            });
            if outstanding.is_empty() || expired {
                break;
            }
        }

        let mut output = String::new();
        for (name, evidence, previous) in &confirmed {
            output.push_str(&format!(
                "✅ {name}: context reset CONFIRMED\n    session: {} → {} (new conversation)\n    \
                 evidence: {}\n    preserved: registration, worktree, model/effort settings (the \
                 worker process was not restarted)\n",
                short_session(previous),
                short_session(&evidence.session_id),
                evidence.transcript.display(),
            ));
        }
        for item in &outstanding {
            let fate = match &item.withdrawal {
                Some(Ok(true)) => format!(
                    "The queued reset was {}, so it cannot land later; retry clear_context once \
                     the worker is at its prompt, or if it is wedged use shutdown_workers + \
                     spawn_workers (same name/worktree).",
                    reset::RESET_WITHDRAWN
                ),
                Some(Ok(false)) => format!(
                    "The reset was {}, so it may yet land; verify with worker_status, and if the \
                     worker is wedged use shutdown_workers + spawn_workers (same name/worktree).",
                    reset::RESET_IN_FLIGHT
                ),
                Some(Err(error)) => format!(
                    "The reset could not be withdrawn ({error}), so it may yet land; verify with \
                     worker_status, and if the worker is wedged use shutdown_workers + \
                     spawn_workers (same name/worktree)."
                ),
                None => "The reset was not withdrawn, so it may yet land; verify with \
                     worker_status, and if the worker is wedged use shutdown_workers + \
                     spawn_workers (same name/worktree)."
                    .to_string(),
            };
            output.push_str(&format!(
                "❌ {}: reset UNCONFIRMED after {}s — no {}. {fate}\n",
                item.agent.name,
                reset::confirmation_timeout().as_secs(),
                item.watch.expected(),
            ));
        }
        for (name, evidence, outcome) in &lost {
            match outcome {
                Ok(()) => output.push_str(&format!(
                    "❌ {name}: context reset landed (new session {}), but the worker's registration \
                     was gone afterwards. Cassy restored it under the same name, so messages and \
                     shutdown_workers reach it again; its task leases may have been released, so \
                     check its assignment with worker_status before relying on it.\n",
                    short_session(&evidence.session_id),
                )),
                Err(error) => output.push_str(&format!(
                    "❌ {name}: context reset landed (new session {}), but the worker's registration \
                     was gone afterwards and could not be restored ({error}). Its process is still \
                     running unregistered: stop it (ps for --agent-name {name}) and spawn_workers \
                     the same name with its task.\n",
                    short_session(&evidence.session_id),
                )),
            }
        }
        for refusal in &refusals {
            output.push_str(&format!("❌ {refusal}\n"));
        }

        // Only a new transcript proves the old context is gone. Queue its
        // replacement brief afterwards, including already-received answers.
        // Codex resets return through the recycle path above, whose daemon
        // completion already queues this same brief.
        let mut brief_failed = false;
        for name in confirmed.iter().map(|(name, _, _)| name).chain(
            lost.iter()
                .filter_map(|(name, _, restored)| restored.is_ok().then_some(name)),
        ) {
            match crate::ui::factory::enqueue_context_resume_brief(
                &self.inner.cas_root,
                &resume_source,
                factory_session.as_deref(),
                name,
            ) {
                Ok(Some(id)) => output.push_str(&format!(
                    "✅ {name}: resume brief queued (notification #{id}).\n"
                )),
                Ok(None) => {}
                Err(error) => {
                    brief_failed = true;
                    output.push_str(&format!(
                        "❌ {name}: context reset landed, but its resume brief could not be queued: {error}. Recover from task notes and received supervisor messages before continuing.\n"
                    ));
                }
            }
        }

        if !outstanding.is_empty() || !refusals.is_empty() || !lost.is_empty() || brief_failed {
            // Never report success for a reset that was not observed.
            return Err(Self::error(ErrorCode::INTERNAL_ERROR, output));
        }

        Ok(Self::success(output))
    }
}

#[cfg(test)]
mod resume_brief_sender_tests;

#[cfg(test)]
mod gc_report_render_tests;

#[cfg(test)]
mod spawn_lifecycle_tests {
    use super::*;
    mod cases;
    use cas_store::{SpawnLifecycle, SpawnLifecycleState};

    fn row(
        id: i64,
        worker: Option<&str>,
        state: SpawnLifecycleState,
        age_secs: i64,
        detail: Option<&str>,
    ) -> SpawnLifecycle {
        SpawnLifecycle {
            id,
            worker_name: worker.map(str::to_string),
            state,
            detail: detail.map(str::to_string),
            requested_names: Vec::new(),
            task_id: None,
            created_at: chrono::Utc::now() - chrono::Duration::seconds(age_secs),
            state_at: None,
        }
    }

    fn render(rows: &[SpawnLifecycle]) -> String {
        format_spawn_lifecycle_section(rows, chrono::Utc::now())
    }

    fn spec_for(cli: cas_mux::SupervisorCli, config_dir: Option<&str>) -> cas_mux::WorkerSpec {
        cas_mux::WorkerSpec {
            name: None,
            cli,
            model: None,
            effort: None,
            config_dir: config_dir.map(str::to_string),
            requester_config_dir: None,
            requester_secure_storage_dir: None,
            ..Default::default()
        }
    }

    fn evidence(availability: cas_factory::CapabilityAvailability, reason: &str) -> cas_factory::CapabilityEvidence {
        let mut evidence = cas_factory::CapabilityEvidence::new(availability, 0);
        evidence.reason = Some(reason.to_string());
        evidence
    }

    #[cfg(unix)]
    #[test]
    fn codex_spawn_requires_selected_account_cas_cba9() {
        use std::os::unix::fs::PermissionsExt;
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        let bin = env.home().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let codex = bin.join("codex");
        std::fs::write(&codex, "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'codex-cli 0.163.0'; exit 0; fi\nif [ -f \"$CODEX_HOME/auth.json\" ]; then echo 'Logged in'; else echo 'Not logged in'; exit 1; fi\n").unwrap();
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
        if std::env::var_os("CODEX_SPAWN_FIXTURE_CHILD").is_none() {
            let output = crate::bounded_process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "mcp::tools::service::factory_ops::spawn_lifecycle_tests::codex_spawn_requires_selected_account_cas_cba9", "--nocapture"])
                .env("PATH", &bin)
                .env("CODEX_SPAWN_FIXTURE_CHILD", "1")
                .output().unwrap();
            assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            return;
        }
        let logged_in = env.home().join(".codex-b@example.com");
        std::fs::create_dir_all(&logged_in).unwrap();
        std::fs::write(logged_in.join("auth.json"), "{}").unwrap();
        let logged_out = env.home().join(".codex-a@example.com");
        std::fs::create_dir_all(&logged_out).unwrap();
        let mut spec = spec_for(cas_mux::SupervisorCli::Codex, None);
        let error = preflight_account_auth(&[spec.clone()])
            .expect_err("unselected account must refuse before launch");
        for detail in [
            "config_dir",
            logged_in.to_str().unwrap(),
            "No worktree was created",
        ] {
            assert!(error.contains(detail), "missing {detail:?}: {error}");
        }
        assert!(
            !error.contains(logged_out.to_str().unwrap()),
            "logged-out home must not be offered: {error}"
        );
        // cas-2ece: a transiently missing usage report must not send the
        // spawn back to the logged-out default when one home is logged in.
        let default = env.home().join(".codex");
        std::fs::create_dir_all(&default).unwrap();
        let mut unresolved = vec![spec.clone()];
        let selection_notice = recommend_spawn_accounts(
            &mut unresolved,
            false, // Direct Codex spawn without a lane or explicit account.
            &Default::default(),
            &Default::default(),
            chrono::Utc::now(),
            |provider| crate::account_registry::collect_for(provider, env.home(), false),
        ).unwrap();
        assert_eq!(unresolved[0].config_dir.as_deref(), logged_in.to_str(), "{selection_notice}");
        assert!(selection_notice.contains("usage unknown"), "{selection_notice}");
        preflight_account_auth(&unresolved)
            .expect("the recommended logged-in home passes spawn auth despite unknown usage");
        spec.config_dir = Some(logged_in.to_str().unwrap().to_string());
        preflight_account_auth(&[spec.clone()]).expect("explicit account passes auth preflight");
        spec.requester_config_dir = spec.config_dir.take();
        preflight_account_auth(&[spec]).expect("captured CODEX_HOME passes auth preflight");
        // An implicit default is already the worker's launch target; accepting
        // its authenticated login never chooses a different registered account.
        let logged_out = preflight_account_auth(&[spec_for(cas_mux::SupervisorCli::Codex, None)])
            .expect_err("an existing logged-out default must be distinguished from a missing directory");
        // pin: filesystem absence and affirmative login-status refusal are distinct user remedies.
        assert!(logged_out.contains("logged out") && !logged_out.contains("is missing"), "{logged_out}");
        std::fs::write(default.join("auth.json"), "{}").unwrap();
        preflight_account_auth(&[spec_for(cas_mux::SupervisorCli::Codex, None)])
            .expect("authenticated default account remains usable without an explicit selector");
        preflight_account_auth(&[spec_for(cas_mux::SupervisorCli::Codex, None)])
            .expect("consecutive calls resolve the same authenticated default");
    }

    fn lost_relay(task_summary: &str) -> cas_store::UndeliveredLifecycleRelay {
        cas_store::UndeliveredLifecycleRelay {
            prompt_id: 7783,
            source: "lifecycle-wake:3386".to_string(),
            target: "supervisor".to_string(),
            summary: Some(task_summary.to_string()),
            prompt: "<task-lifecycle transition=\"task_awaiting_merge\" task_id=\"cas-fe23\">"
                .to_string(),
            stage: "abandoned".to_string(),
            reason: Some(cas_store::PendingReason::UndeliveredLifecycleRelay),
            detail: Some("task closed before delivery".to_string()),
            factory_session: Some("cas-src-fast-pelican-83".to_string()),
            created_at: chrono::Utc::now(),
            processed_at: Some(chrono::Utc::now()),
            next_attempt_at: None,
            operator_alert_id: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    mod lifecycle_tests;
    mod spawn_spec_tests;
    mod status_tests;
    mod transcript_tests;
    mod git_status_tests;

    async fn spawn_build_check_case(
        session: &str,
        daemon_build_hash: Option<&str>,
        provisioner_build: Option<&str>,
        pinned_build: Option<&str>,
    ) -> (Result<String, String>, Vec<cas_store::SpawnRequest>) {
        use cas_store::SpawnQueueStore;
        use cas_types::TaskType;

        let _env = crate::test_support::TestEnvGuard::temp_home();
        let project = tempfile::tempdir().expect("temp project");
        let cas_root = crate::store::init_cas_dir(project.path()).expect("CAS root");
        let tasks = crate::store::open_task_store(&cas_root).expect("open task store");
        tasks.init().expect("initialize task store");
        let mut epic = cas_types::Task::new("cas-1174-epic".into(), "worker build check".into());
        epic.task_type = TaskType::Epic;
        tasks.add(&epic).expect("add active epic");

        if let Some(daemon_build_hash) = daemon_build_hash {
            let sessions = crate::ui::factory::SessionManager::new();
            sessions.ensure_dir().expect("create session directory");
            let mut metadata = crate::ui::factory::create_metadata(
                session,
                std::process::id(),
                "supervisor",
                &[],
                None,
                Some(cas_root.to_string_lossy().as_ref()),
                None,
            );
            metadata.daemon_build_hash = Some(daemon_build_hash.to_string());
            std::fs::write(
                crate::ui::factory::metadata_path(session),
                serde_json::to_vec(&metadata).expect("encode session metadata"),
            )
            .expect("write session metadata");
        }
        // cas-cef2: the daemon's pinned provisioner, reporting `pinned_build`.
        #[cfg(unix)]
        if let Some(pinned_build) = pinned_build {
            use std::os::unix::fs::PermissionsExt;
            let pin = crate::ui::factory::provisioner_pin_path(session);
            std::fs::create_dir_all(pin.parent().unwrap()).unwrap();
            std::fs::write(&pin, format!("#!/bin/sh\necho {pinned_build}\n")).unwrap();
            std::fs::set_permissions(&pin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let core = CasCore::with_daemon(cas_root.clone(), None, None);
        #[cfg(feature = "mcp-proxy")]
        let service = CasService::new(core, None);
        #[cfg(not(feature = "mcp-proxy"))]
        let service = CasService::new(core);
        let req: FactoryRequest = serde_json::from_value(serde_json::json!({
            "action": "spawn_workers",
            "count": 1,
            "cli": "grok"
        }))
        .expect("valid spawn request");
        let response = service
            .factory_spawn_workers_in_with_provisioner_build(
                &crate::ops::fleet::FleetContext::operator(session),
                req,
                provisioner_build,
            )
            .await;
        let receipt = response
            .map(|response| {
                response
                    .content
                    .into_iter()
                    .filter_map(|content| match content {
                        rmcp::model::ContentBlock::Text(text) => Some(text.text),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .map_err(|error| error.to_string());
        let queue = crate::store::open_spawn_queue_store(&cas_root).expect("open spawn queue");
        (receipt, queue.peek(10).expect("read spawn queue"))
    }

    // -----------------------------------------------------------------
    // cas-2c05: shutdown_workers target resolution.
    //
    // Reproduced by the cas-src supervisor against an idle worker with no
    // assigned task: shutdown by name AND by session id both returned
    // "Worker target(s) not found", and the same error printed that worker in
    // its known list. Three different notions of identity were in play — the
    // id selector matched name-or-id, the names selector matched name only,
    // and the message was built from a third filtered set.
    // -----------------------------------------------------------------

    fn worker_named(name: &str, id: &str) -> cas_types::Agent {
        let mut agent = cas_types::Agent::new(id.to_string(), name.to_string());
        agent.role = AgentRole::Worker;
        // The reporter's worker had just closed its last task: idle, no task
        // assigned. If identity resolution filtered on a non-idle state this
        // is the case that would fail.
        agent.status = cas_types::AgentStatus::Idle;
        agent
    }

    // GH #1362: fresh registry heartbeats can outlive the owning daemon.
    fn adopted_fleet_gh1362(
        caller: &str,
    ) -> (
        crate::test_support::TestEnvGuard,
        CasService,
        cas_types::Agent,
    ) {
        use cas_types::{Dependency, DependencyType, Task, TaskType};
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        env.set("CAS_FACTORY_SESSION", "adopter-session");
        env.set("CAS_AGENT_NAME", "adopter");
        env.set("CAS_AGENT_ROLE", "supervisor");
        env.set("CAS_SUPERVISOR_NAME", "old-supervisor");
        let root = crate::store::init_cas_dir(env.home()).unwrap();
        let agents = crate::store::open_agent_store(&root).unwrap();
        for (name, session) in [
            ("old-supervisor", "dead-session"),
            ("adopter", "adopter-session"),
        ] {
            let mut supervisor = worker_named(name, &format!("id-{name}"));
            supervisor.role = AgentRole::Supervisor;
            supervisor.factory_session = Some(session.into());
            agents.register(&supervisor).unwrap();
        }
        let mut worker = worker_named("orphan-worker", "orphan-id");
        worker.factory_session = Some("dead-session".into());
        worker.metadata.insert("worker_cli".into(), "claude".into());
        agents.register(&worker).unwrap();
        let tasks = crate::store::open_task_store(&root).unwrap();
        let mut epic = Task::new("cas-adopted-epic".into(), "Adopted epic".into());
        epic.task_type = TaskType::Epic;
        epic.epic_verification_owner = Some("adopter".into());
        tasks.add(&epic).unwrap();
        let mut task = Task::new("cas-orphan-work".into(), "Orphan work".into());
        task.assignee = Some(worker.name.clone());
        task.status = cas_types::TaskStatus::InProgress;
        tasks.add(&task).unwrap();
        agents.add_working_epic(&worker.id, &epic.id).unwrap();
        tasks
            .add_dependency(&Dependency::new(
                task.id,
                epic.id,
                DependencyType::ParentChild,
            ))
            .unwrap();
        let mut metadata = crate::ui::factory::create_metadata(
            "dead-session",
            i32::MAX as u32,
            "old-supervisor",
            &[worker.name.clone()],
            None,
            env.home().to_str(),
            None,
        );
        metadata.daemon_pid_starttime = Some(1);
        std::fs::create_dir_all(crate::ui::factory::sessions_dir()).unwrap();
        std::fs::write(
            crate::ui::factory::metadata_path("dead-session"),
            serde_json::to_vec(&metadata).unwrap(),
        )
        .unwrap();
        crate::ui::factory::daemon::runtime::teams::TeamsManager::new("dead-session")
            .init_team_config(
                &[worker.name.clone()],
                env.home(),
                &std::collections::HashMap::new(),
                "old-supervisor",
            )
            .unwrap();
        let core = CasCore::with_daemon(root, None, None);
        core.set_agent_id_for_testing(if caller == "orphan-id" {
            caller.into()
        } else {
            format!("id-{caller}")
        });
        #[cfg(feature = "mcp-proxy")]
        let service = CasService::new(core, None);
        #[cfg(not(feature = "mcp-proxy"))]
        let service = CasService::new(core);
        (env, service, worker)
    }

    fn response_text(response: CallToolResult) -> String {
        response
            .content
            .into_iter()
            .filter_map(|content| match content {
                rmcp::model::ContentBlock::Text(text) => Some(text.text),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn valid_claude_config(dir: &std::path::Path) {
        std::fs::write(dir.join("settings.json"), "{}").unwrap();
        std::fs::write(dir.join(".credentials.json"), "credential").unwrap();
        std::fs::create_dir(dir.join("agents")).unwrap();
        std::fs::create_dir(dir.join("skills")).unwrap();
    }

    #[cfg(target_os = "linux")]
    struct SyntheticProcessGroup {
        child: std::process::Child,
        pgid: u32,
    }

    #[cfg(target_os = "linux")]
    impl Drop for SyntheticProcessGroup {
        fn drop(&mut self) {
            // SAFETY: the test child starts a dedicated session/process group.
            unsafe { libc::killpg(self.pgid as libc::pid_t, libc::SIGKILL) };
            let _ = self.child.wait();
        }
    }

    use crate::test_support::TestEnvGuard;
    use cas_types::AgentRole;

    /// Session id used across the glob tests. Stable UUID shape, unique
    /// across fake projects so the glob doesn't collide with anything else
    /// the test happens to create.
    const TEST_SESSION: &str = "cas-900b-test-0000-0000-000000000000";

    fn decoded_spawn_spec(json: &str) -> cas_mux::WorkerSpec {
        serde_json::from_str(json).expect("valid WorkerSpec JSON")
    }

    /// Create a fake `~/.claude/projects/` layout in a tempdir and return
    /// the `projects` subdir path. `projects` is populated with `dirs`
    /// entries, each containing a `<session_id>.jsonl` for sessions in
    /// that dir's `contains_sessions` list.
    fn fake_projects_dir(dirs: &[(&str, &[&str])]) -> (tempfile::TempDir, std::path::PathBuf) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let projects = tmp.path().join("projects");
        std::fs::create_dir_all(&projects).unwrap();
        for (dir_name, sessions) in dirs {
            let d = projects.join(dir_name);
            std::fs::create_dir_all(&d).unwrap();
            for s in *sessions {
                std::fs::write(d.join(format!("{s}.jsonl")), b"").unwrap();
            }
        }
        (tmp, projects)
    }

    #[test]
    fn opencode_spawn_does_not_inherit_codex_worker_role_defaults() {
        let mut env = TestEnvGuard::temp_home();
        env.remove(OPENCODE_ACCEPTED_EFFORTS_ENV);
        std::fs::write(
            env.home().join(".cas/config.toml"),
            "[llm.worker]\nharness = \"codex\"\nmodel = \"gpt-6.1-sol\"\nreasoning_effort = \"high\"\n",
        ).unwrap();
        // Cover explicit, model-inferred and per-slot harness selection. The
        // real user config exists here deliberately, inside the isolated HOME.
        for (cli, model, workers, expected_model) in [
            (Some("opencode"), None, None, "qwencloud/qwen3.8-max"),
            (
                Some("opencode"),
                Some("local/qwen3.8"),
                None,
                "local/qwen3.8",
            ),
            (None, Some("local/qwen3.8"), None, "local/qwen3.8"),
            (
                None,
                None,
                Some(r#"[{"cli":"opencode"}]"#),
                "qwencloud/qwen3.8-max",
            ),
        ] {
            let (specs, sources, _) =
                resolve_spawn_specs_with_project_config(1, cli, model, None, None, workers, None)
                    .unwrap();
            assert_eq!(specs[0].cli, cas_mux::SupervisorCli::OpenCode);
            assert_eq!(specs[0].model.as_deref(), Some(expected_model));
            assert_eq!(specs[0].effort, None, "{sources}");
            assert!(sources.contains("effort=registry"), "{sources}");
            assert!(!sources.contains("llm config"), "{sources}");
        }
        let project = tempfile::tempdir().unwrap();
        let config = project.path().join("config.toml");
        std::fs::write(
            &config,
            "[factory.defaults]\ncli = \"opencode\"\nmodel = \"local/qwen3.8\"\n",
        )
        .unwrap();
        let (specs, sources, _) =
            resolve_spawn_specs_with_project_config(1, None, None, None, None, None, Some(config))
                .unwrap();
        assert_eq!(specs[0].cli, cas_mux::SupervisorCli::OpenCode);
        assert_eq!(specs[0].model.as_deref(), Some("local/qwen3.8"));
        assert_eq!(specs[0].effort, None);
        assert!(
            sources.contains("cli=factory config, model=factory config, effort=registry"),
            "{sources}"
        );
    }

    #[test]
    fn opencode_inherits_worker_role_defaults_for_matching_or_unset_harness() {
        let mut env = TestEnvGuard::temp_home();
        env.set(OPENCODE_ACCEPTED_EFFORTS_ENV, "low");
        for harness in ["harness = \"opencode\"\n", ""] {
            std::fs::write(
                env.home().join(".cas/config.toml"),
                format!(
                    "[llm.worker]\n{harness}model = \"local/qwen3.8\"\nreasoning_effort = \"low\"\n"
                ),
            )
            .unwrap();
            let (specs, sources, _) = resolve_spawn_specs_with_project_config(
                1,
                Some("opencode"),
                None,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            assert_eq!(specs[0].model.as_deref(), Some("local/qwen3.8"));
            assert_eq!(specs[0].effort, Some(cas_mux::Effort::Low));
            assert!(
                sources.contains("cli=explicit, model=llm config, effort=llm config"),
                "{sources}"
            );
        }
    }

    #[test]
    fn spawn_defaults_honor_worker_llm_config_and_report_actual_sources() {
        let _home = TestEnvGuard::temp_home();
        let project = tempfile::tempdir().unwrap();
        let config = project.path().join("config.toml");
        for (section, harness, model, effort) in [
            ("llm", "codex", "gpt-6.1-sol", "high"),
            ("llm.worker", "codex", "gpt-6.1-sol", "high"),
            ("llm.worker", "codex", "gpt-6-sol", "low"),
            ("llm.worker", "claude", "opus", "high"),
        ] {
            std::fs::write(&config, format!(
                "[{section}]\nharness = \"{harness}\"\nmodel = \"{model}\"\nreasoning_effort = \"{effort}\"\n",
            )).unwrap();
            let (specs, sources, _) = resolve_spawn_specs_with_project_config(
                1,
                None,
                None,
                None,
                None,
                None,
                Some(config.clone()),
            )
            .unwrap();
            assert_eq!(specs[0].cli, parse_spawn_cli(Some(harness)).unwrap().unwrap());
            assert_eq!(specs[0].model.as_deref(), Some(model));
            assert_eq!(specs[0].effort, Some(effort.parse().unwrap()));
            // Same as stock is still configured; re-reading a changed file
            // must affect the very next request, without a daemon restart.
            assert!(
                sources.contains("cli=llm config, model=llm config, effort=llm config"),
                "{sources}"
            );
        }
        std::fs::write(&config, "").unwrap();
        let (specs, sources, _) =
            resolve_spawn_specs_with_project_config(1, None, None, None, None, None, Some(config))
                .unwrap();
        assert_eq!(specs[0].model.as_deref(), Some("gpt-6.1-sol"));
        assert_eq!(specs[0].effort, Some(cas_mux::Effort::High));
        assert!(
            sources.contains("cli=registry, model=registry, effort=registry"),
            "{sources}"
        );
    }

    #[test]
    fn spawn_factory_and_explicit_recipes_override_worker_llm_defaults() {
        let _home = TestEnvGuard::temp_home();
        let project = tempfile::tempdir().unwrap();
        let config = project.path().join("config.toml");
        std::fs::write(&config,
            "[llm.worker]\nharness = \"codex\"\nmodel = \"gpt-6.1-sol\"\nreasoning_effort = \"high\"\n[factory.defaults]\ncli = \"codex\"\nmodel = \"gpt-6-sol\"\neffort = \"medium\"\n",
        ).unwrap();
        let (specs, sources, _) = resolve_spawn_specs_with_project_config(
            1,
            None,
            None,
            None,
            None,
            None,
            Some(config.clone()),
        )
        .unwrap();
        assert_eq!(specs[0].model.as_deref(), Some("gpt-6-sol"));
        assert_eq!(specs[0].effort, Some(cas_mux::Effort::Medium));
        assert!(
            sources.contains("cli=factory config, model=factory config, effort=factory config"),
            "{sources}"
        );
        let (specs, sources, _) = resolve_spawn_specs_with_project_config(
            2,
            Some("codex"),
            Some("gpt-6.1-sol"),
            Some("low"),
            None,
            Some(r#"[{"cli":"claude","model":"opus","effort":"high"}]"#),
            Some(config),
        )
        .unwrap();
        assert_eq!(specs[0].cli, cas_mux::SupervisorCli::Claude);
        assert_eq!(specs[0].model.as_deref(), Some("opus"));
        assert_eq!(specs[0].effort, Some(cas_mux::Effort::High));
        assert_eq!(specs[1].model.as_deref(), Some("gpt-6.1-sol"));
        assert_eq!(specs[1].effort, Some(cas_mux::Effort::Low));
        assert!(
            sources.contains("slot 1: cli=explicit, model=explicit, effort=explicit"),
            "{sources}"
        );
        assert!(
            sources.contains("slot 2: cli=explicit, model=explicit, effort=explicit"),
            "{sources}"
        );
    }

    // --- cas-e728 (GH #105): STALLED is only honest when silence is evidence.

    /// An inbox with nothing but plain unread mail — no reminder in play.
    fn inbox(unread: usize, oldest_unread_secs: Option<i64>) -> WorkerInbox {
        WorkerInbox {
            unread,
            oldest_unread_secs,
            reminder_wait: None,
        }
    }

    // --- cas-f08d (GH #147): the mandated wait pattern is not a wedge.

    fn at(offset_secs: i64) -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::parse_from_rfc3339("2026-08-07T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc)
            + chrono::Duration::seconds(offset_secs)
    }

    fn reminder_row(created_offset: i64) -> UnseenDelivery {
        UnseenDelivery {
            is_reminder_delivery: true,
            created_at: at(created_offset),
        }
    }

    fn work_row(created_offset: i64) -> UnseenDelivery {
        UnseenDelivery {
            is_reminder_delivery: false,
            created_at: at(created_offset),
        }
    }

    // --- cas-86c5: last_worker_activity_secs helper -------------------------

    fn make_event(
        event_type: cas_types::EventType,
        session_id: &str,
        age_secs: i64,
    ) -> cas_types::Event {
        let mut e = cas_types::Event::new(
            event_type,
            cas_types::EventEntityType::Agent,
            session_id,
            "test summary",
        )
        .with_session(session_id);
        // Back-date `created_at` by `age_secs` seconds to simulate historical events.
        e.created_at = chrono::Utc::now() - chrono::Duration::seconds(age_secs);
        e
    }

    // --- cas-058f (EPIC cas-8888 Phase 4): Grok transcript resolution --------

    /// Build `<tmp>/sessions/<cwd-dir-name>/<session-uuid>/{updates.jsonl,
    /// chat_history.jsonl, signals.json}` — Grok's directory-per-session
    /// layout, structurally different from `fake_projects_dir`'s flat
    /// `<dir>/<session>.jsonl`. `cwd_dir_name` is whatever the caller wants
    /// on disk (tests pin exact encoding separately); `sessions` is a list
    /// of session-uuid directories to create under it, each populated with
    /// all three Grok files (empty).
    fn fake_grok_sessions_dir(dirs: &[(&str, &[&str])]) -> (tempfile::TempDir, std::path::PathBuf) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let sessions = tmp.path().join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        for (cwd_dir_name, session_uuids) in dirs {
            let cwd_dir = sessions.join(cwd_dir_name);
            for uuid in *session_uuids {
                let session_dir = cwd_dir.join(uuid);
                std::fs::create_dir_all(&session_dir).unwrap();
                std::fs::write(session_dir.join("updates.jsonl"), b"").unwrap();
                std::fs::write(session_dir.join("chat_history.jsonl"), b"").unwrap();
                std::fs::write(session_dir.join("signals.json"), b"{}").unwrap();
            }
        }
        (tmp, sessions)
    }

    #[test]
    fn resolve_grok_transcript_returns_resolved_on_unique_match() {
        let session = "grok-session-0000-0000-000000000000";
        let (_tmp, sessions) =
            fake_grok_sessions_dir(&[("%2Fhome%2Falice%2Fworkspace", &[session])]);
        let got = resolve_transcript(
            Some(&sessions),
            Some("/home/alice/workspace"),
            session,
            cas_mux::SupervisorCli::Grok,
        );
        let expected_path = sessions
            .join("%2Fhome%2Falice%2Fworkspace")
            .join(session)
            .join("updates.jsonl");
        assert_eq!(got, TranscriptResolution::Resolved(expected_path));
    }

    // --- cas-c655: Codex rollout resolution ---------------------------------

    /// Build `sessions/YYYY/MM/DD/rollout-...jsonl` with a `session_meta`
    /// first line carrying `cwd` — matches Codex CLI's on-disk layout.
    fn fake_codex_sessions_dir(
        rollouts: &[(
            &str, /* relative path under sessions */
            &str, /* cwd */
        )],
    ) -> (tempfile::TempDir, std::path::PathBuf) {
        let rollouts = rollouts
            .iter()
            .map(|(rel, cwd)| (*rel, *cwd, "codex-tui", "cli"))
            .collect::<Vec<_>>();
        fake_codex_sessions_dir_with_metadata(&rollouts)
    }

    fn fake_codex_sessions_dir_with_metadata(
        rollouts: &[(
            &str, /* relative path under sessions */
            &str, /* cwd */
            &str, /* originator */
            &str, /* source */
        )],
    ) -> (tempfile::TempDir, std::path::PathBuf) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let sessions = tmp.path().join("sessions");
        for (rel, cwd, originator, source) in rollouts {
            let path = sessions.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            let meta = serde_json::json!({
                "timestamp": "2026-07-21T12:00:00.000Z",
                "type": "session_meta",
                "payload": {
                    "session_id": "019f84af-3121-7950-ba14-b01db2dad6c7",
                    "cwd": cwd,
                    "originator": originator,
                    "source": source
                }
            });
            std::fs::write(&path, format!("{meta}\n")).unwrap();
        }
        (tmp, sessions)
    }

    #[test]
    fn resolve_codex_transcript_matches_by_cwd() {
        let clone = "/home/pippenz/Petrastella/ozer/.cas/worktrees/worker-android";
        let rel =
            "2026/07/21/rollout-2026-07-21T08-38-21-019f84af-3121-7950-ba14-b01db2dad6c7.jsonl";
        let (_tmp, sessions) = fake_codex_sessions_dir(&[(rel, clone)]);
        // Cassy session id is NOT the rollout UUID — resolution must use cwd.
        let cas_session = "codex-worker-android-2f828ac6-deadbeefcafe";
        let got = resolve_transcript(
            Some(&sessions),
            Some(clone),
            cas_session,
            cas_mux::SupervisorCli::Codex,
        );
        let expected = sessions.join(rel);
        assert_eq!(got, TranscriptResolution::Resolved(expected));
    }

    // ---- cas-844bf: worker_status git introspection -------------------------

    /// Helper: create a minimal git repo in a temp dir and return the TempDir.
    /// Initialises `main`, adds an initial commit, then creates and checks out
    /// `factory/<worker>` with one additional commit.
    fn setup_git_repo_with_factory_branch(worker: &str) -> (tempfile::TempDir, String) {
        use crate::bounded_process::Command;
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let dir = tmp.path();

        // Init
        Command::new("git")
            .args(["init", "-b", "main"])
            .current_dir(dir)
            .output()
            .unwrap();
        Command::new("git")
            .args(["config", "user.email", "test@cas"])
            .current_dir(dir)
            .output()
            .unwrap();
        Command::new("git")
            .args(["config", "user.name", "Cassy Test"])
            .current_dir(dir)
            .output()
            .unwrap();

        // Initial commit on main
        std::fs::write(dir.join("README"), "init").unwrap();
        Command::new("git")
            .args(["add", "README"])
            .current_dir(dir)
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-m", "init"])
            .current_dir(dir)
            .output()
            .unwrap();

        // Create factory branch and make one commit
        let branch = format!("factory/{worker}");
        Command::new("git")
            .args(["checkout", "-b", &branch])
            .current_dir(dir)
            .output()
            .unwrap();
        std::fs::write(dir.join("work.rs"), "// task").unwrap();
        Command::new("git")
            .args(["add", "work.rs"])
            .current_dir(dir)
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-m", "feat: worker work"])
            .current_dir(dir)
            .output()
            .unwrap();

        // Get the short SHA for assertions
        let sha_out = Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(dir)
            .output()
            .unwrap();
        let sha = String::from_utf8_lossy(&sha_out.stdout).trim().to_string();

        (tmp, sha)
    }

    fn setup_git_repo_with_pushed_factory_branch(worker: &str) -> tempfile::TempDir {
        let (tmp, _expected_sha) = setup_git_repo_with_factory_branch(worker);
        let remote_ref = format!("refs/remotes/origin/factory/{worker}");
        run_git_ok(tmp.path(), &["update-ref", remote_ref.as_str(), "HEAD"]);
        tmp
    }

    #[cfg(unix)]
    fn write_gh_stub(dir: &std::path::Path, script: &str) -> std::path::PathBuf {
        let path = dir.join("gh-stub");
        crate::test_paths::warm_stub(&path, script);
        path
    }

    fn setup_factory_project_with_worker_worktrees(
        workers: &[&str],
    ) -> (tempfile::TempDir, std::path::PathBuf) {
        use crate::bounded_process::Command;

        let tmp = tempfile::TempDir::new().expect("tempdir");
        let project = tmp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();

        Command::new("git")
            .args(["init", "-b", "main"])
            .current_dir(&project)
            .output()
            .unwrap();
        Command::new("git")
            .args(["config", "user.email", "test@cas"])
            .current_dir(&project)
            .output()
            .unwrap();
        Command::new("git")
            .args(["config", "user.name", "Cassy Test"])
            .current_dir(&project)
            .output()
            .unwrap();

        std::fs::write(project.join("README"), "init").unwrap();
        Command::new("git")
            .args(["add", "README"])
            .current_dir(&project)
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-m", "init"])
            .current_dir(&project)
            .output()
            .unwrap();

        let cas_root = project.join(".cas");
        let worktree_root = cas_root.join("worktrees");
        std::fs::create_dir_all(&worktree_root).unwrap();

        for worker in workers {
            let branch = format!("factory/{worker}");
            let worktree_path = worktree_root.join(worker);
            let status = Command::new("git")
                .args([
                    "worktree",
                    "add",
                    "-b",
                    &branch,
                    worktree_path.to_str().unwrap(),
                    "HEAD",
                ])
                .current_dir(&project)
                .status()
                .unwrap();
            assert!(
                status.success(),
                "git worktree add must succeed for {worker}"
            );
        }

        (tmp, project)
    }

    fn setup_mid_merge_with_incoming_and_worker_contributions() -> tempfile::TempDir {
        let repo = tempfile::TempDir::new().expect("tempdir");
        let path = repo.path();
        run_git_ok(path, &["init", "-b", "main"]);
        run_git_ok(path, &["config", "user.email", "test@cas"]);
        run_git_ok(path, &["config", "user.name", "Cassy Test"]);

        std::fs::write(path.join("shared.txt"), "base\n").unwrap();
        run_git_ok(path, &["add", "."]);
        run_git_ok(path, &["commit", "-m", "base"]);

        run_git_ok(path, &["checkout", "-b", "factory/m1"]);
        std::fs::write(path.join("worker-only.rs"), "// m1 contribution\n").unwrap();
        std::fs::write(path.join("shared.txt"), "m1 side\n").unwrap();
        run_git_ok(path, &["add", "."]);
        run_git_ok(path, &["commit", "-m", "m1 contribution"]);

        run_git_ok(path, &["checkout", "main"]);
        std::fs::write(path.join("incoming-m2.rs"), "// m2 incoming\n").unwrap();
        std::fs::write(path.join("shared.txt"), "m2 side\n").unwrap();
        run_git_ok(path, &["add", "."]);
        run_git_ok(path, &["commit", "-m", "m2 contribution"]);

        run_git_ok(path, &["checkout", "factory/m1"]);
        let merge = crate::bounded_process::Command::new("git")
            .args(["merge", "main"])
            .current_dir(path)
            .output()
            .expect("start conflicting merge");
        assert!(!merge.status.success(), "fixture merge must conflict");
        assert!(
            run_git(path, &["rev-parse", "--verify", "-q", "MERGE_HEAD"]).is_ok(),
            "fixture must retain MERGE_HEAD"
        );
        repo
    }

    fn run_git_ok(dir: &std::path::Path, args: &[&str]) {
        let out = crate::bounded_process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// A committed git repo at `<tempdir>/repo`, so a linked worktree can be
    /// added as a sibling inside the same temp dir.
    fn make_git_repo_for_status() -> tempfile::TempDir {
        let outer = tempfile::TempDir::new().expect("tempdir");
        let repo = outer.path().join("repo");
        std::fs::create_dir(&repo).expect("mkdir repo");
        run_git_ok(&repo, &["init", "-b", "main"]);
        run_git_ok(&repo, &["config", "user.email", "t@example.com"]);
        run_git_ok(&repo, &["config", "user.name", "t"]);
        std::fs::write(repo.join("f.txt"), "x").expect("write");
        run_git_ok(&repo, &["add", "."]);
        run_git_ok(&repo, &["commit", "-m", "init"]);
        outer
    }
}

#[cfg(test)]
mod sync_safety_tests;

#[cfg(test)]
mod artifact_project_scope_tests;
