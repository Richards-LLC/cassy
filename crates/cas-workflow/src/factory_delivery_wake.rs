//! Supervisor-owned completion edges for parked deliveries. The existing
//! reminder observers own probing/firing; this module only persists watches.
use crate::landing_line::ProvenCandidate;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use cas_repo_facts::release_train::is_release_train;
use cas_repo_facts::repo_context::{repo_answers_to, resolve_repo_context};
use cas_store::{AgentStore, ReminderStatus, ReminderTriggerType, TaskStore};
use cas_types::{Agent, Task, TaskStatus, WorkTarget};
use fs2::FileExt;
use serde_json::{Value, json};

use crate::factory_worker_check::TestTarget;
use crate::git_evidence::landed;

pub use crate::host::Application;

pub trait DeliveryWakeHooks {
    fn worker_supervisor_id(&self, agents: &dyn AgentStore, session: Option<&str>) -> Option<String>;
    fn live_session_supervisors(&self, agents: &dyn AgentStore, session: &str) -> Vec<String>;
    fn notice_recipient_id(&self, agents: &dyn AgentStore, session: Option<&str>) -> String;

    fn normalize_target(&self, target: &str) -> String;
    fn local_workflow_defined(&self, project: &Path, selector: &str) -> bool;
    fn git_probe(&self, project: &Path, args: &[&str]) -> Option<GitProbe>;
    /// Offer parked deliveries to the target's landing queue for review checks.
    /// A no-op unless the target lands on receipts.
    fn stage_landing_candidates(
        &self, root: &Path, project: &Path, target: &str, parked: &[Parked], tried: &[String],
    ) -> Result<Option<ProvenCandidate>, String>;
    /// A reconciler acting as `agent`.
    fn reconciler(&self, root: &Path, agent: &Agent) -> Result<Box<dyn DeliveryReconciler>>;
}

/// cas-dab0755f: whether the G-95 hold `refusal` recorded on `task_id`'s
/// merge still stands for `supervisor_id`: `(root, supervisor_id, task_id,
/// refusal)`. The delivery gate's own read, without Cloud or notices.
pub type PeerAskHoldStands = fn(&Path, &str, &str, &str) -> bool;

pub struct GitProbe {
    pub success: bool,
    pub stdout: String,
}

pub struct CloseObservation {
    pub followup: String,
    pub held_gate: Option<String>,
}

pub trait DeliveryReconciler {
    fn park_observed_delivery(
        &self, writer: &dyn TaskStore, task: &Task, landed: &str, branch: &str, tip: &str,
    ) -> Result<(), String>;
    fn close_contained(
        &self, task_id: &str, landed: &str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = CloseObservation> + Send + '_>>;
    /// `supervisor` is a reconciler from the same [`DeliveryWakeHooks::reconciler`].
    fn follow_parked_push(
        &self, supervisor: &dyn DeliveryReconciler, writer: &dyn TaskStore, task: &Task, project: &Path,
        target: &str, branch: &str, tip: &str,
    ) -> bool;
    /// The application's own reconciler, for `follow_parked_push`'s `supervisor`.
    fn as_any(&self) -> &dyn std::any::Any;
}

pub trait CiRunEvidence {
    fn delivery_evidence(&self) -> DeliveryCiRun<'_>;
}

pub struct DeliveryCiRun<'a> {
    pub id: u64,
    pub run_attempt: u64,
    pub name: &'a str,
    pub event: &'a str,
    pub head_branch: &'a str,
    pub head_sha: &'a str,
    pub conclusion: Option<&'a str>,
    pub updated_at: Option<chrono::DateTime<chrono::Utc>>,
}

pub const MISSING_WAKE: &str = "DELIVERY_WAKE_MISSING";

pub fn full_sha(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn park_origin_machine(task: &Task) -> Option<&str> {
    use cas_project::task_audit::{PARKED, PARKED_STATE};

    task.notes.rsplit("\n\n").find_map(|block| {
        let (_, event) = crate::cloud::syncer::pull::lifecycle_audit_note(block)?;
        let (_, state) = event.strip_prefix(PARKED)?.rsplit_once(PARKED_STATE)?;
        let (_, park) = state.split_once("[CAS_PARK origin_machine=")?;
        park.split(|ch: char| ch.is_whitespace() || ch == ']').next().filter(|host| !host.is_empty())
    })
}

fn local_assignee<'a>(registered: &'a [Agent], task: &Task, fallback: Option<&str>) -> Option<&'a Agent> {
    let assignee = task.assignee.as_deref().or(fallback)?;
    let machine = Agent::get_or_generate_machine_id();
    if park_origin_machine(task).is_some_and(|host| host != machine) { return None; }
    registered.iter().find(|agent| cas_types::task_assignee_matches(Some(assignee), &agent.id, &agent.name)
        && agent.machine_id.as_ref().is_none_or(|id| id == &machine))
}

fn target_recovery_recipient(
    root: &Path,
    tasks: &dyn TaskStore,
    task: &Task,
    supervisor: &Agent,
    recovery: &TargetRecovery,
) -> Option<crate::supervisor_notices::Recipient> {
    let machine = Agent::get_or_generate_machine_id();
    let park_origin = park_origin_machine(task);
    let peer_parked = park_origin.is_some_and(|host| host != machine);
    let local_parked = park_origin.is_some_and(|host| host == machine);
    let epic_owner = match tasks.get_parent_epic(&task.id) {
        Ok(epic) => epic
            .and_then(|epic| epic.epic_verification_owner)
            .filter(|owner| !owner.trim().is_empty()),
        Err(error) => {
            tracing::warn!(task_id = %task.id, %error, "parent epic unavailable for target recovery");
            return None;
        }
    };
    if epic_owner.is_none() && peer_parked {
        return None;
    }
    let routed = match crate::supervisor_notices::delivery_recovery_recipient(
        root, task, supervisor.factory_session.as_deref(),
    ) {
        Ok(recipient) => recipient,
        Err(error) => {
            tracing::warn!(task_id = %task.id, %error, "target recovery recipient unavailable");
            return None;
        }
    };
    match recovery {
        TargetRecovery::Retired { .. } => {
            routed.or_else(|| (!peer_parked).then(|| crate::supervisor_notices::Recipient::agent(supervisor)))
        }
        TargetRecovery::MissingOpenEpicRef { .. } => routed.or_else(|| {
            (epic_owner.is_none() && local_parked)
                .then(|| crate::supervisor_notices::Recipient::agent(supervisor))
        }),
    }
}

/// CI and landing reminders stay on the assignee's host, even when
/// another host holds the crown for the merge.
pub fn owner(root: &Path, task: &Task, actor: &str) -> Result<Option<Agent>> {
    let agents = crate::store::open_agent_store(root)?;
    let registered = agents.list(None)?;
    let Some(actor) = local_assignee(&registered, task, Some(actor))
        else { return Ok(None) };
    if let Some((holder, _)) = crown_merge(root, task)
        && let Some(lead) = registered.iter().find(|agent| agent.id == holder.agent_id
            && agent.role == cas_types::AgentRole::Supervisor && agent.status != cas_types::AgentStatus::Shutdown)
    {
        return Ok(Some(lead.clone()));
    }
    let supervisor = match crate::factory_session_scope::adopted_worker_supervisor(root, actor) {
        Some(supervisor) => supervisor,
        None => {
            let Some(supervisor) = Application.worker_supervisor_id(
                agents.as_ref(), actor.factory_session.as_deref(),
            ) else { return Ok(None) };
            agents.get(&supervisor)?
        }
    };
    Ok(Some(supervisor))
}

/// cas-25ad: the unexpired crown holder and the default branch `task` merges
/// into, when that merge is lead-only (G-177).
pub fn crown_merge(root: &Path, task: &Task) -> Option<(crate::cloud::crown::Holder, String)> {
    let holder = crate::cloud::crown::snapshot(root)?.holder;
    if holder.expires_at <= chrono::Utc::now() {
        return None;
    }
    let tasks = crate::store::open_task_store(root).ok()?;
    Some((holder, cas_landing::merge_target::lead_only_merge_target(root, tasks.as_ref(), task)?))
}

/// Serialize competing park/message/CI observations before pending-row dedup.
pub fn arm_event(
    root: &Path, supervisor: &Agent, task: &str, event: &str, filter: &Value, rearm: bool,
) -> Result<()> {
    match crate::store::open_task_store_local(root)?.get(task) {
        Ok(delivery) => {
            if local_assignee(&crate::store::open_agent_store(root)?.list(None)?, &delivery, None).is_none() {
                return Ok(());
            }
        }
        Err(cas_store::StoreError::TaskNotFound(_)) => {
            if !task.strip_prefix("merge-").is_some_and(full_sha) { return Ok(()) }
        }
        Err(error) => return Err(error.into()),
    }
    let mut filter = filter.clone();
    filter["delivery_wake"] = Value::Bool(true);
    let lock = std::fs::OpenOptions::new().create(true).truncate(false)
        .read(true).write(true).open(root.join("delivery-wakes.lock"))?;
    lock.lock_exclusive()?;
    let reminders = crate::store::open_reminder_store(root)?;
    // cas-3e412: keyed on (task, event, sha) only. A restarted supervisor has
    // a new id; reminder delivery already hands a dead target's row to the
    // live supervisor, so an owner-keyed check re-armed a duplicate.
    if reminders.list_for_task(task)?.iter().any(|row| {
        row.trigger_event.as_deref() == Some(event)
            && row.trigger_filter.as_ref() == Some(&filter)
            && (row.status == ReminderStatus::Pending || (!rearm && row.observed_completion()))
    }) { return Ok(()); }
    reminders.create_with_scope(
        &supervisor.id, None,
        &format!("Delivery completion for {task}: {event} {filter}. Inspect the authoritative delivery and act on this result."),
        ReminderTriggerType::Event, None, Some(event), Some(&filter), 0,
        supervisor.factory_session.as_deref(), Some(&supervisor.id), true, Some(task),
    )?;
    Ok(())
}

/// cas-e37f: a parked delivery's completion edges, decided from store reads
/// and git; [`arm_plan`] only persists them, so a caller on the store writer
/// can decide off it.
#[derive(Debug, Clone)]
pub struct ArmPlan {
    supervisor: Agent,
    pub task: String,
    sha: String,
    target: String,
    ci: bool,
    pub ci_state: Option<&'static str>,
}

pub fn published(task: &Task) -> bool {
    let delivery = &task.deliverables;
    delivery.green_merge_commit.is_some()
        || (delivery.delivery_pr_merge_commit.is_some() && delivery.delivery_pr_merged_at.is_some())
}

pub fn plan_task(root: &Path, task: &Task, actor: &str) -> Result<Option<ArmPlan>> {
    if task.status != TaskStatus::AwaitingMerge { return Ok(None); }
    let Some(supervisor) = owner(root, task, actor)? else { return Ok(None) };
    let sha = task.deliverables.factory_branch_anchor.as_deref()
        .filter(|sha| full_sha(sha)).context("parked delivery has no full commit SHA")?;
    let tasks = crate::store::open_task_store_local(root)?;
    let (target, _) = delivery_target(root, tasks.as_ref(), task)?;
    let target = Application.normalize_target(&target);
    // cas-be96: a CI watch on a commit already in its target, or for a
    // workflow the repository does not define, polls GitHub forever. The
    // containment watch still reports the landing.
    let project = delivery_context(root, tasks.as_ref(), task)
        .map(|(project, _)| project)
        .unwrap_or_else(|_| root.parent().unwrap_or(root).to_path_buf());
    let has_ci_workflow = !published(task) && landed(&project, sha, &target).is_none()
        && Application.local_workflow_defined(&project, "CI");
    let ci_state = (has_ci_workflow && task.delivery_mode == cas_types::DeliveryMode::PushBranch)
        .then(|| tip_ci_state(&project, sha));
    let ci = has_ci_workflow
        && !cas_factory::task_merge_in_flight(root, task)
        && !matches!(ci_state, Some("success" | "failure"));
    Ok(Some(ArmPlan { supervisor, task: task.id.clone(), sha: sha.to_string(), target, ci, ci_state }))
}

/// Current CI conclusion for a delivery tip (`"success"`, `"failure"`, `"pending"`, `"unknown"`).
fn tip_ci_state(project: &Path, sha: &str) -> &'static str {
    cas_landing::branch_ci::standing_ci_reads(|| cas_landing::branch_ci::delivery_tip_ci_conclusion(sha, project))
}

fn delivery_target(root: &Path, tasks: &dyn TaskStore, task: &Task) -> Result<(String, Option<WorkTarget>)> {
    let epic = tasks.get_parent_epic(&task.id)?;
    if let Some(target) = cas_landing::close_target::effective_close_work_target(task, epic.as_ref()) {
        return Ok((target.target_branch.clone(), Some(target)));
    }
    let worktree_parent = task.worktree_id.as_deref().and_then(|id|
        crate::store::open_worktree_store(root).ok()?.get(id).ok().map(|worktree| worktree.parent_branch));
    let target = cas_landing::close_target::resolve_close_parent_branch(
        worktree_parent, epic.as_ref().and_then(|parent| parent.branch.clone()),
        epic.as_ref().and_then(|parent| parent.deliverables.work_target.as_ref().map(|target| target.target_branch.clone())),
        root.parent().unwrap_or(root),
    ).map_err(anyhow::Error::msg)?;
    Ok((target, None))
}

fn delivery_context(root: &Path, tasks: &dyn TaskStore, task: &Task) -> Result<(PathBuf, String)> {
    let (target, declared) = delivery_target(root, tasks, task)?;
    let (project, target) = match declared {
        Some(declared) => {
            let context = resolve_repo_context(root, &declared).map_err(anyhow::Error::msg)?;
            (context.repo_root, context.target_branch)
        }
        None => (root.parent().unwrap_or(root).to_path_buf(), target),
    };
    Ok((project, Application.normalize_target(&target)))
}

/// The repository and branch `task` is delivered to.
pub fn task_context(root: &Path, task: &str) -> Result<(PathBuf, String)> {
    let tasks = crate::store::open_task_store_local(root)?;
    delivery_context(root, tasks.as_ref(), &tasks.get(task)?)
}

pub fn arm_plan(root: &Path, plan: &ArmPlan) -> Result<()> {
    arm_event(root, &plan.supervisor, &plan.task, "branch_contained_in",
        &json!({"commit": plan.sha, "target_branch": plan.target}), false)?;
    if !plan.ci { return Ok(()); }
    arm_event(root, &plan.supervisor, &plan.task, "ci_completed",
        &json!({"sha": plan.sha, "workflow": "CI"}), false)
}

pub fn arm_task(root: &Path, task: &Task, actor: &str) -> Result<()> {
    arm_task_with_ci_state(root, task, actor).map(|_| ())
}

/// Arm completion edges for a parked delivery and return the CI state observed for its tip.
pub fn arm_task_with_ci_state(root: &Path, task: &Task, actor: &str) -> Result<Option<&'static str>> {
    match plan_task(root, task, actor)? {
        Some(plan) => {
            let ci_state = plan.ci_state;
            arm_plan(root, &plan)?;
            Ok(ci_state)
        }
        None => Ok(None),
    }
}

/// Branch and tip of an Open task's own delivery when only its start was
/// recorded (no anchor or merge commit), read from the local origin ref so no
/// network call joins a hot path. `None` unless the branch is the task's,
/// strictly ahead of its start base, and not another task's work.
pub fn start_only_tip<'a>(root: &Path, task: &'a Task) -> Option<(&'a str, String)> {
    use crate::git_evidence::{git_commit_is_ancestor, resolve_branch_sha};

    let delivery = &task.deliverables;
    if task.is_terminal() || task.task_type == cas_types::TaskType::Epic
        || delivery.factory_branch_anchor.is_some()
    {
        return None;
    }
    let start = delivery.factory_branch_start.as_ref().filter(|start| {
        delivery.work_target.as_ref() == Some(&start.work_target)
            && task.assignee.as_deref().is_none_or(|assignee| assignee == start.assignee)
    })?;
    let project = root.parent().unwrap_or(root);
    let branch = start.branch.as_str();
    if !full_sha(&start.base_sha)
        || !cas_landing::delivery_branch::task_delivery_branch_matches(branch, &start.assignee, &task.id)
        || !repo_answers_to(project, &start.work_target.repo_selector)
    {
        return None;
    }
    let sha = resolve_branch_sha(project, &format!("refs/remotes/origin/{branch}^{{commit}}"))?;
    (full_sha(&sha) && sha != start.base_sha && git_commit_is_ancestor(project, &start.base_sha, &sha)
        && !delivery.historical_factory_branch_anchors.iter().any(|old| {
            full_sha(old) && git_commit_is_ancestor(project, &sha, old)
        })
        && !cas_landing::other_task::commit_claims_another_task(
            project, &sha, &cas_landing::commit_identity::task_commit_identity(task, None),
        )).then_some((branch, sha))
}

pub fn ready_delivery_contained(root: &Path, tasks: &dyn TaskStore, task: &Task) -> bool {
    let delivery = &task.deliverables;
    // A park at the branch's own start base holds no work: that commit belongs
    // to earlier landings, so its containment says nothing about this task.
    let start_base = delivery.factory_branch_start.as_ref().map(|start| start.base_sha.as_str());
    let start_only = start_only_tip(root, task).map(|(_, sha)| sha);
    let commits: Vec<_> = [
        delivery.delivery_pr_merge_commit.as_deref(),
        delivery.merge_commit.as_deref(),
        delivery.factory_branch_anchor.as_deref().filter(|sha| Some(*sha) != start_base),
        delivery.commit_hash.as_deref(),
        start_only.as_deref(),
    ].into_iter().flatten().filter(|sha| full_sha(sha)).collect();
    if commits.is_empty() { return false }

    let Ok((repo, target)) = delivery_context(root, tasks, task) else { return false };
    let integration = crate::config::Config::configured_epic_base_branch(&repo);
    let trunk = cas_landing::task_target::resolve_default_branch(&repo).ok();
    let mut seen = std::collections::HashSet::new();
    [Some(target.as_str()), integration.as_deref(), trunk.as_deref()]
        .into_iter().flatten().map(|target| Application.normalize_target(target))
        .filter(|branch| seen.insert(branch.clone()))
        .any(|branch| commits.iter().any(|sha| landed(&repo, sha, &branch).is_some()))
}

/// Automatic post-merge verifiers the reconcile pass keeps running at once.
const RECONCILE_IN_FLIGHT: usize = 4;

/// GH #2282: close parked deliveries that already landed on their recorded
/// target outside `worktree_merge`: a PR into any branch, a manual merge or a
/// promotion. The ordinary close reuses an approval; with no verdict it
/// dispatches the post-merge verifier, at most [`RECONCILE_IN_FLIGHT`] at
/// once, and that approval closes the task. A recorded landing is attempted
/// once; a gate that holds it goes to the supervisor. Uncontained deliveries
/// are left to G-70 and the ordinary merge path.
pub async fn reconcile_contained(root: &Path, session: &str) -> Result<()> {
    use cas_types::VerificationDispatchState;
    let Some(supervisor) = session_supervisor(root, session)? else { return Ok(()) };
    let project_id = crate::cloud::resolve_canonical_id(root);
    let holds_crown = crate::cloud::crown::snapshot(root)
        .is_some_and(|snapshot| snapshot.holder.agent_id == supervisor.id && snapshot.holder.expires_at > chrono::Utc::now());
    let active = |id: &str| cas_store::get_latest_verification_dispatch(root, id).ok().flatten().is_some_and(|dispatch|
        matches!(dispatch.state, VerificationDispatchState::Pending | VerificationDispatchState::Claimed)
            && dispatch.deadline_at > chrono::Utc::now());
    let tasks = crate::store::open_task_store_local(root)?;
    let parked = tasks.list(Some(TaskStatus::AwaitingMerge))?;
    let mut in_flight = parked.iter().filter(|task| active(&task.id)).count();
    let verifications = crate::store::open_verification_store(root)?;
    let mut core = None;
    let mut recoveries: std::collections::BTreeMap<
        (String, &'static str),
        (crate::supervisor_notices::Recipient, &'static str, Vec<StrandedDelivery>),
    > = std::collections::BTreeMap::new();
    for task in parked.into_iter().chain(tasks.list(Some(TaskStatus::Open))?) {
        if task.task_type == cas_types::TaskType::Epic || task.deliverables.merge_conflicted
            || task.deliverables.green_merge_commit.is_some()
        {
            continue;
        }
        let start_only = if task.status == TaskStatus::Open {
            let Some(tip) = start_only_tip(root, &task) else { continue };
            Some(tip)
        } else { None };
        let Some(anchor) = start_only.as_ref().map(|(_, tip)| tip.as_str())
            .or_else(|| task.deliverables.factory_branch_anchor.as_deref().filter(|sha| full_sha(sha)))
        else { continue };
        let verification_active = active(&task.id);
        if (verification_active && !holds_crown)
            || !cas_landing::project_ownership::task_owned_by_project(&task, root, project_id.as_deref())
        {
            continue;
        }
        let Ok((project, target)) = delivery_context(root, tasks.as_ref(), &task) else { continue };
        let landed = landed(&project, anchor, &target).map(|(_, tip)| tip);
        if task.status == TaskStatus::AwaitingMerge && holds_crown && crown_merge(root, &task).is_some() {
            let result = (|| -> Result<()> {
                if !watched(root, &task, &supervisor)? {
                    let has_ci_workflow = !published(&task) && landed.is_none()
                        && Application.local_workflow_defined(&project, "CI");
                    let ci_state = (has_ci_workflow && task.delivery_mode == cas_types::DeliveryMode::PushBranch)
                        .then(|| tip_ci_state(&project, anchor));
                    arm_plan(root, &ArmPlan {
                        supervisor: supervisor.clone(),
                        task: task.id.clone(),
                        sha: anchor.to_string(),
                        target: target.clone(),
                        ci: has_ci_workflow
                            && !cas_factory::task_merge_in_flight(root, &task)
                            && !matches!(ci_state, Some("success" | "failure")),
                        ci_state,
                    })?;
                }
                Ok(())
            })();
            if let Err(error) = result {
                tracing::warn!(task_id = %task.id, %error, "crown delivery watches unavailable");
            }
        }
        if verification_active { continue }
        let Some(landed) = landed else {
            if task.status == TaskStatus::AwaitingMerge
                && !task.pending_verification
                && let Some(recovery) = retired_target(tasks.as_ref(), &project, &task, &target)
                && let Some(recipient) = target_recovery_recipient(
                    root, tasks.as_ref(), &task, &supervisor, &recovery,
                )
            {
                recoveries
                    .entry((recipient.id.clone(), recovery.notice_kind()))
                    .or_insert_with(|| (recipient, recovery.notice_action(), Vec::new()))
                    .2
                    .push(StrandedDelivery {
                        task_id: task.id.clone(),
                        anchor: anchor.to_string(),
                        target,
                        recovery,
                    });
            }
            continue
        };
        if task.delivery_mode != cas_types::DeliveryMode::LocalMerge
            && let Some(branch) = task.deliverables.parked_branch.as_deref()
            && crate::git_evidence::git_commit_is_ancestor(&project, anchor, &format!("refs/remotes/origin/{target}"))
        {
            crate::factory_ci_retry::clean_landed_candidate_ci(&project, branch, anchor);
        }
        crate::deterministic_red::release_fix(root, anchor);
        let approved = cas_landing::verification_cycle::close_cycle_verdict(
            root,
            cas_store::get_latest_verification_dispatch(root, &task.id)?.as_ref(),
            verifications.get_latest_for_task(&task.id)?.as_ref(),
        )?
        .is_some_and(|verdict| verdict.status == cas_types::VerificationStatus::Approved);
        if !approved && in_flight >= RECONCILE_IN_FLIGHT { continue }
        let core = match &core {
            Some(core) => core,
            None => core.insert(Application.reconciler(root, &supervisor)?),
        };
        if let Some((branch, tip)) = start_only.as_ref() {
            let writer = crate::store::open_task_store(root)?;
            if let Err(error) = core.park_observed_delivery(writer.as_ref(), &task, &landed, branch, tip) {
                tracing::debug!(task_id = %task.id, %error, "contained delivery park deferred");
                continue;
            }
        }
        let outcome = core.close_contained(&task.id, &landed).await;
        if active(&task.id) {
            in_flight += 1;
        }
        tracing::info!(task_id = %task.id, %target, %landed, outcome = %outcome.followup, "reconciled contained delivery");
        let Some(gate) = outcome.held_gate else { continue };
        if active(&task.id) { continue }
        // GH #2485: this pass adopts any project delivery, but only the
        // delivery's own supervisor is told; a peer's machine tells its owner.
        let Some(recipient) = crate::supervisor_notices::delivery_recovery_recipient(root, &task, supervisor.factory_session.as_deref())? else { continue };
        let detail = format!("Delivery {anchor} for {} is on {target} at {landed}, but Cassy's close is held. The supervisor owns this gate; the delivery remains parked.\n{gate}", task.id);
        crate::supervisor_notices::enqueue_with_context(
            root, &recipient, "post_merge_close_recovery", &detail,
            &format!("{}:{anchor}:{landed}", task.id),
            Some(json!({"task_id": task.id, "delivery": anchor, "merge": landed, "target": target, "owner": "supervisor"})),
        )?;
    }
    if recoveries.is_empty() { return Ok(()) }
    let prefix = cas_factory_ops::tool_prefix::supervisor_prefix();
    for ((_, kind), (recipient, action, mut entries)) in recoveries {
        entries.sort();
        let detail = entries.iter().map(|entry| match &entry.recovery {
            TargetRecovery::Retired { trunk, why } => format!(
                "- {id}: {target} {why}. Retarget: {prefix}task action=update id={id} proof_scope_fix=true target_branch={trunk} reason=\"{target} {why}\"",
                id = entry.task_id, target = entry.target,
            ),
            TargetRecovery::MissingOpenEpicRef { epic_id, local_ref_exists: true } => format!(
                "- {id}: {target} for open epic {epic_id} is absent on origin (local ref exists). Verify the ref and publish `git push origin {target}` if live, or confirm epic {epic_id} status before changing {id}'s target.",
                id = entry.task_id, target = entry.target,
            ),
            TargetRecovery::MissingOpenEpicRef { epic_id, local_ref_exists: false } => format!(
                "- {id}: {target} for open epic {epic_id} is absent locally and on origin. Verify the ref on origin or its originating host and publish or restore {target}, or confirm epic {epic_id} status before changing {id}'s target.",
                id = entry.task_id, target = entry.target,
            ),
        }).collect::<Vec<_>>().join("\n");
        let heading = match kind {
            "retired_epic_target" => format!(
                "{} parked deliveries target a branch that can no longer take them:\n{detail}",
                entries.len(),
            ),
            _ => format!(
                "{} parked deliveries target an open epic branch missing on origin (not treated as retired):\n{detail}",
                entries.len(),
            ),
        };
        let occurrence = entries.iter()
            .map(|entry| format!("{}@{}", entry.task_id, entry.anchor))
            .collect::<Vec<_>>()
            .join(",");
        let task_ids: Vec<&str> = entries.iter().map(|entry| entry.task_id.as_str()).collect();
        crate::supervisor_notices::enqueue_with_context(
            root, &recipient, kind, &heading, &occurrence,
            Some(json!({"task_ids": task_ids, "action": action})),
        )?;
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum TargetRecovery {
    Retired {
        trunk: String,
        why: &'static str,
    },
    MissingOpenEpicRef {
        epic_id: String,
        local_ref_exists: bool,
    },
}

impl TargetRecovery {
    fn notice_kind(&self) -> &'static str {
        match self {
            Self::Retired { .. } => "retired_epic_target",
            Self::MissingOpenEpicRef { .. } => "missing_epic_target",
        }
    }

    fn notice_action(&self) -> &'static str {
        match self {
            Self::Retired { .. } => "retarget_to_trunk",
            Self::MissingOpenEpicRef { .. } => "verify_epic_ref",
        }
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct StrandedDelivery {
    task_id: String,
    anchor: String,
    target: String,
    recovery: TargetRecovery,
}

fn retired_target(
    tasks: &dyn TaskStore,
    project: &Path,
    task: &Task,
    target: &str,
) -> Option<TargetRecovery> {
    if task.delivery_mode == cas_types::DeliveryMode::LocalMerge { return None }
    let git = |args: &[&str]| Application.git_probe(project, args);
    let trunk = Application.normalize_target(&cas_landing::task_target::resolve_default_branch(project).ok()?);
    let origin = |branch: &str| format!("refs/remotes/origin/{branch}");
    if !git(&["rev-parse", "--verify", "--quiet", &origin(&trunk)])?.success { return None }
    let epic = tasks.get_parent_epic(&task.id).ok()?;
    let epic_matches_target = |epic: &Task| {
        epic.effective_epic_branch()
            .map(|branch| Application.normalize_target(branch))
            .as_deref()
            == Some(target)
    };
    if !git(&["rev-parse", "--verify", "--quiet", &origin(target)])?.success {
        let live = git(&["ls-remote", "--heads", "--refs", "origin", &format!("refs/heads/{target}")])?;
        if !(live.success && live.stdout.is_empty()) {
            return None;
        }
        if let Some(epic) = epic.as_ref().filter(|epic| !epic.is_terminal() && epic_matches_target(epic)) {
            let local_ref_exists = git(&["rev-parse", "--verify", "--quiet", &format!("refs/heads/{target}")])
                .is_some_and(|output| output.success);
            return Some(TargetRecovery::MissingOpenEpicRef {
                epic_id: epic.id.clone(),
                local_ref_exists,
            });
        }
        return (target != trunk).then_some(TargetRecovery::Retired {
            trunk,
            why: "is gone from origin",
        });
    }
    let epic = epic?;
    (target != trunk
        && is_release_train(&epic)
        && epic_matches_target(&epic)
        && git(&["merge-base", "--is-ancestor", &origin(target), &origin(&trunk)])?.success)
        .then_some(TargetRecovery::Retired {
            trunk,
            why: "is a release train already landed on the trunk",
        })
}

/// The live supervisor the daemon pass of factory `session` acts for.
fn session_supervisor(root: &Path, session: &str) -> Result<Option<Agent>> {
    let agents = crate::store::open_agent_store(root)?;
    Ok(Application.live_session_supervisors(agents.as_ref(), session)
        .into_iter()
        .filter_map(|id| agents.get(&id).ok())
        .find(crate::supervisor_notices::is_live))
}

/// A parked delivery of this project whose branch tip a worker can still move.
fn parked_in_project(root: &Path, task: &Task, project_id: Option<&str>) -> bool {
    task.task_type != cas_types::TaskType::Epic
        && task.deliverables.green_merge_commit.is_none()
        && cas_landing::project_ownership::task_owned_by_project(task, root, project_id)
}

/// A local reminder does not confer merge authority on the worker's host.
fn owned_by(root: &Path, task: &Task, supervisor: &Agent) -> bool {
    if let Some((holder, _)) = crown_merge(root, task) {
        return holder.agent_id == supervisor.id;
    }
    owner(root, task, &supervisor.id).ok().flatten().is_some_and(|owner| owner.id == supervisor.id)
}

/// cas-30c2: a worker's push to the branch of a parked delivery moves the
/// delivery to that tip, so the supervisor hears of it from the daemon's pass
/// rather than from a close retry nobody makes. The CI and containment watches
/// follow the branch because the anchor does: advancing it re-arms them for
/// the new tip and retires the old tip's.
pub fn follow_parked_pushes(root: &Path, session: &str) -> Result<()> {
    let Some(supervisor) = session_supervisor(root, session)? else { return Ok(()) };
    let project_id = crate::cloud::resolve_canonical_id(root);
    let tasks = crate::store::open_task_store_local(root)?;
    let agents = crate::store::open_agent_store(root)?.list(None)?;
    let mut core = None;
    let mut writer = None;
    for task in tasks.list(Some(TaskStatus::AwaitingMerge))? {
        if !parked_in_project(root, &task, project_id.as_deref()) { continue }
        let Ok((project, target)) = delivery_context(root, tasks.as_ref(), &task) else { continue };
        let Some((branch, tip)) = cas_landing::delivery_branch::pushed_continuation(&project, &task) else { continue };
        if !owned_by(root, &task, &supervisor) { continue }
        // The push is the worker's act; the advance is made as the worker so
        // its lifecycle wake reaches the supervisor.
        let Some(worker) = task.assignee.as_deref().and_then(|assignee|
            agents.iter().find(|agent| cas_types::task_assignee_matches(Some(assignee), &agent.id, &agent.name))) else { continue };
        let core = match &core {
            Some(core) => core,
            None => core.insert(Application.reconciler(root, &supervisor)?),
        };
        let writer = match &writer {
            Some(writer) => writer,
            None => writer.insert(crate::store::open_task_store(root)?),
        };
        if Application.reconciler(root, worker)?.follow_parked_push(&**core, &**writer, &task, &project, &target, &branch, &tip) {
            tracing::info!(task_id = %task.id, %tip, "followed a push to a parked delivery");
        }
    }
    Ok(())
}

/// cas-8ac3: a parked pushed delivery as its target's landing queue takes it.
pub struct Parked {
    pub task: String,
    pub branch: String,
    pub sha: String,
}

/// Group parked pushes by target. The landing queue checks each delivery's
/// required approval before it publishes a candidate for full CI. Returns the
/// candidates that are proven and wait to land. One whose head is not yet in
/// `tried` lands before anything else of its target is staged.
pub fn stage_landing_candidates(root: &Path, session: &str, tried: &[String]) -> Result<Vec<ProvenCandidate>> {
    let Some(supervisor) = session_supervisor(root, session)? else { return Ok(Vec::new()) };
    let project_id = crate::cloud::resolve_canonical_id(root);
    let tasks = crate::store::open_task_store_local(root)?;
    let mut targets = std::collections::BTreeMap::<(PathBuf, String), Vec<Parked>>::new();
    for task in tasks.list(Some(TaskStatus::AwaitingMerge))? {
        if task.delivery_mode == cas_types::DeliveryMode::LocalMerge
            || task.deliverables.merge_conflicted || task.deliverables.delivery_pr_number.is_some()
            || !parked_in_project(root, &task, project_id.as_deref()) || !owned_by(root, &task, &supervisor)
        {
            continue;
        }
        let (Some(branch), Some(sha)) = (task.deliverables.parked_branch.clone(), task.deliverables.factory_branch_anchor.clone())
            else { continue };
        let Ok(context) = delivery_context(root, tasks.as_ref(), &task) else { continue };
        targets.entry(context).or_default().push(Parked {
            task: task.id.clone(), branch, sha,
        });
    }
    let mut proven = Vec::new();
    for ((project, target), parked) in targets {
        match Application.stage_landing_candidates(root, &project, &target, &parked, tried) {
            Ok(candidate) => proven.extend(candidate),
            Err(error) => tracing::warn!(%target, %error, "landing candidate pass deferred"),
        }
    }
    Ok(proven)
}

/// Minutes a parked tip may sit green with no active merge before the
/// supervisor is told.
const GREEN_UNMERGED_MINUTES: i64 = 5;

/// cas-dab0755f: the merge receipt that holds the published tip, read from
/// the gate's own outcome and cleared only by evidence that gate accepts.
struct TipHold {
    receipt: String,
    gate: HoldGate,
}

enum HoldGate {
    /// The suites the hold printed as `(package, target, filter)`; `None`
    /// when the receipt lacks a complete list, which never clears.
    TestsNotRun(Vec<String>, Option<Vec<(String, TestTarget, String)>>),
    PeerAsk(String),
    Other(String),
}

impl TipHold {
    /// `None` when the receipt does not hold `tip`: it names another commit,
    /// or it waited on CI that is now green there.
    fn read(hold: cas_factory::director::HeldMerge, tip: &str) -> Option<Self> {
        let data = &hold.data;
        if data["commit"].as_str().is_some_and(|commit| !commit.eq_ignore_ascii_case(tip)) {
            return None;
        }
        let reason = data["reason"].as_str().unwrap_or_default();
        let gate = match reason {
            crate::factory_ci_retry::CI_PENDING | cas_types::CI_PENDING_RETRY_ARMED => return None,
            "tests_not_run" => {
                let labels = data["suites"].as_array().into_iter().flatten()
                    .filter_map(|label| label.as_str().map(str::to_owned)).collect::<Vec<_>>();
                HoldGate::TestsNotRun(labels.clone(), printed_suites(data).filter(|suites| suites.len() == labels.len()))
            }
            _ if crate::gates::codes_in(&hold.message).contains(&"G-95") => HoldGate::PeerAsk(hold.message),
            "" => HoldGate::Other(crate::gates::codes_in(&hold.message).first().unwrap_or(&"a held merge").to_string()),
            reason => HoldGate::Other(reason.to_owned()),
        };
        Some(Self { receipt: hold.receipt, gate })
    }

    fn name(&self) -> String {
        match &self.gate {
            HoldGate::TestsNotRun(labels, _) => format!("tests_not_run ({})", labels.join(", ")),
            HoldGate::PeerAsk(_) => "G-95".into(),
            HoldGate::Other(gate) => gate.clone(),
        }
    }

    fn clears_when(&self) -> &'static str {
        match &self.gate {
            HoldGate::TestsNotRun(_, Some(_)) => "each listed suite passes on this tip",
            HoldGate::TestsNotRun(_, None) => "a new merge outcome lists its suites",
            HoldGate::PeerAsk(_) => "the peer ask is answered or overridden, or the operator decides",
            HoldGate::Other(_) => "a new merge outcome or tip",
        }
    }

    /// Whether the gate's own evidence now admits the merge it held.
    #[allow(clippy::too_many_arguments)]
    fn cleared(&self, root: &Path, project: &Path, target: &str, branch: &str, task: &Task, tip: &str, supervisor: &str,
        peer_ask_hold_stands: PeerAskHoldStands) -> bool {
        match &self.gate {
            HoldGate::TestsNotRun(_, Some(suites)) => {
                fn ran(suites: &[(String, TestTarget, String)], passed: &[(&str, TestTarget, &str)]) -> bool {
                    suites.iter().all(|(package, target, filter)|
                        crate::factory_worker_check::suite_ran(package, target, filter, passed.iter().cloned()))
                }
                // Unvalidated passes at this exact tip first, so a poll that
                // cannot clear the hold reads no logs and runs no Git.
                let local = crate::factory_worker_check::passes_at_head(root, project, tip);
                let candidates = crate::factory_worker_check::record_filters(&local)
                    .chain(task.deliverables.test_receipts.iter()
                        .filter(|receipt| receipt.head == tip && receipt.widened.is_none() && !receipt.package.is_empty())
                        .map(|receipt| (
                            receipt.package.as_str(),
                            receipt.harness.clone().map_or(TestTarget::Lib, TestTarget::Test),
                            receipt.filter.as_str(),
                        )))
                    .collect::<Vec<_>>();
                if !ran(suites, &candidates) { return false }
                // The gate's reader, from the checkout that ran the tests.
                let checkout = crate::worktree::GitOperations::new(project.to_path_buf()).list_worktrees().unwrap_or_default()
                    .into_iter().find(|worktree| worktree.branch.as_deref() == Some(branch))
                    .map_or_else(|| project.to_path_buf(), |worktree| worktree.path);
                let passing = crate::factory_worker_check::PassingTests::new(root, &checkout, tip).with_target(target)
                    .with_synced(&task.deliverables.test_receipts);
                ran(suites, &crate::factory_worker_check::record_filters(passing.records()).collect::<Vec<_>>())
            }
            HoldGate::PeerAsk(refusal) => !peer_ask_hold_stands(root, supervisor, &task.id, refusal),
            HoldGate::TestsNotRun(_, None) | HoldGate::Other(_) => false,
        }
    }
}

/// The structured suites a `tests_not_run` hold printed, or `None` when any
/// is missing a package or a named filter.
fn printed_suites(data: &serde_json::Value) -> Option<Vec<(String, TestTarget, String)>> {
    let suites = data["filters"].as_array().filter(|suites| !suites.is_empty())?;
    suites.iter().map(|suite| {
        let package = suite["package"].as_str().filter(|package| !package.is_empty())?;
        let filter = suite["filter"].as_str()
            .filter(|filter| filter.split('|').all(|name| !name.trim().is_empty()))?;
        let target = match &suite["harness"] {
            serde_json::Value::Null => TestTarget::Lib,
            harness => TestTarget::Test(harness.as_str().filter(|harness| !harness.is_empty())?.to_owned()),
        };
        Some((package.to_owned(), target, filter.to_owned()))
    }).collect()
}

/// cas-30c2: wake the supervisor once for a parked delivery whose tip's lane CI
/// went green more than [`GREEN_UNMERGED_MINUTES`] ago with no active merge
/// or recent review. A stalled preparation, a hold on this tip and a review
/// approved on another machine each get their own wake; the last two never
/// ask for the merge again. `runs` is the poll's completed-run read, so this
/// adds no GitHub request.
pub fn wake_green_unmerged(root: &Path, session: &str, runs: &[impl CiRunEvidence],
    peer_ask_hold_stands: PeerAskHoldStands) -> Result<()> {
    let Some(supervisor) = session_supervisor(root, session)? else { return Ok(()) };
    let project_id = crate::cloud::resolve_canonical_id(root);
    let tasks = crate::store::open_task_store_local(root)?;
    let now = chrono::Utc::now();
    for task in tasks.list(Some(TaskStatus::AwaitingMerge))? {
        if !parked_in_project(root, &task, project_id.as_deref())
            || task.deliverables.merge_conflicted || task.deliverables.delivery_pr_number.is_some()
        {
            continue;
        }
        let Ok((project, target)) = delivery_context(root, tasks.as_ref(), &task) else { continue };
        // The published tip, not the anchor: a push `follow_parked_pushes` refuses
        // to adopt leaves the anchor behind, and its green tip still wants a merge.
        let Some((branch, tip)) = cas_landing::delivery_branch::published_tip(&project, &task) else { continue };
        let Some(green_at) = runs.iter().map(CiRunEvidence::delivery_evidence)
            .filter(|run| run.name == "CI" && run.event == "push" && run.head_branch == branch && run.head_sha == tip)
            .max_by_key(|run| (run.id, run.run_attempt))
            .filter(|run| run.conclusion == Some("success"))
            .and_then(|run| run.updated_at)
        else { continue };
        let waited = now.signed_duration_since(green_at);
        if waited <= chrono::Duration::minutes(GREEN_UNMERGED_MINUTES) { continue }
        // Its closeout runs beside this poll.
        if landed(&project, &tip, &target).is_some() { continue }
        if root.join("merge-ci-retries").join(format!("{}.json", task.id)).exists()
            || cas_store::get_latest_verification_dispatch(root, &task.id)?
                .is_some_and(|dispatch| dispatch.requested_at >= green_at)
            || !owned_by(root, &task, &supervisor)
        { continue }
        use cas_factory::director::MergeActivity;
        let id = &task.id;
        let peer_review = task.deliverables.premerge_approval.as_ref().filter(|approval| {
            approval.approved_anchor.eq_ignore_ascii_case(&tip)
                && approval.delivery_cycle == task.deliverables.delivery_cycle
                && matches!(cas_store::get_verification_dispatch(root, &approval.dispatch_id),
                    Err(cas_store::StoreError::NotFound(_)))
        });
        let hold = match cas_factory::director::task_merge_activity_in_cycle(root, &task) {
            MergeActivity::InFlight => continue,
            MergeActivity::StalledPreparation(receipt)
                if task.deliverables.factory_branch_anchor.as_deref() == Some(tip.as_str()) => Err(receipt),
            MergeActivity::Held(hold) => Ok(TipHold::read(hold, &tip)),
            _ => Ok(None),
        };
        let hold = match hold {
            Ok(Some(hold)) => {
                let cleared = hold.cleared(root, &project, &target, &branch, &task, &tip, &supervisor.id, peer_ask_hold_stands);
                Ok(Some((hold, cleared)))
            }
            other => other.map(|_| None),
        };
        let (basis, state, reason, instead) = match (hold, peer_review) {
            (Err(receipt), _) => {
                let reason = format!("candidate preparation appears stalled (see merge-receipts/{receipt})");
                ("stalled_preparation", Some(receipt), reason, None)
            }
            (Ok(Some((hold, false))), _) => (
                "held", Some(format!("held:{}", hold.receipt)),
                format!("its merge is held on {} at this tip (receipt {})", hold.name(), hold.receipt),
                Some(format!("A retry returns the same hold until {}.", hold.clears_when())),
            ),
            (_, Some(approval)) => (
                "peer_approved", Some(format!("approved:{}", approval.dispatch_id)),
                format!("review {} from another machine approved it (verdict {})", approval.dispatch_id, approval.verdict_id),
                Some("Check that review's merge before merging here.".to_string()),
            ),
            (Ok(Some((hold, true))), _) => (
                "hold_cleared", Some(format!("cleared:{}", hold.receipt)),
                format!("the {} hold in receipt {} has cleared", hold.name(), hold.receipt), None,
            ),
            _ => ("unattempted", None, "no merge was attempted".into(), None),
        };
        let occurrence = match state {
            Some(state) => format!("{id}:{tip}:{state}"),
            None => format!("{id}:{tip}"),
        };
        let merge_requested = instead.is_none();
        let next = instead.unwrap_or_else(|| {
            let prefix = cas_factory_ops::tool_prefix::supervisor_prefix();
            format!("Merge it: {prefix}factory action=worktree_merge id={branch} task_id={id}.")
        });
        crate::supervisor_notices::enqueue_once(
            root, &crate::supervisor_notices::Recipient::agent(&supervisor), "green_unmerged_delivery",
            &format!(
                "Task {id}: lane CI has been green on {short} for {minutes} min and {reason}. {next}",
                short = &tip[..tip.len().min(12)], minutes = waited.num_minutes(),
            ),
            &occurrence,
            Some(json!({"task_id": task.id, "tip": tip, "branch": branch, "basis": basis, "merge_requested": merge_requested})),
        )?;
    }
    Ok(())
}

/// A retried close has committed a new delivery boundary. Establish its
/// watches before retiring automatic watches for the superseded boundary;
/// explicit manual reminders keep their own lifecycle. Returns the observed
/// tip CI state for the advanced delivery boundary.
pub fn advance_task(
    root: &Path, task: &Task, actor: &str, previous: Option<&str>,
) -> Result<Option<&'static str>> {
    let ci_state = arm_task_with_ci_state(root, task, actor)?;
    let Some(previous) = previous.filter(|old| Some(*old) != task.deliverables.factory_branch_anchor.as_deref()) else { return Ok(ci_state) };
    let lock = std::fs::OpenOptions::new().create(true).truncate(false)
        .read(true).write(true).open(root.join("delivery-wakes.lock"))?;
    lock.lock_exclusive()?;
    let reminders = crate::store::open_reminder_store(root)?;
    for row in reminders.list_for_task(&task.id)? {
        if matches!(row.status, ReminderStatus::Pending | ReminderStatus::Suspended)
            && matches!(row.trigger_event.as_deref(), Some("ci_completed" | "branch_contained_in"))
            && row.trigger_filter.as_ref().is_some_and(|filter| filter["delivery_wake"] == true
                && filter.get("sha").or_else(|| filter.get("commit")).and_then(Value::as_str) == Some(previous))
        {
            match reminders.cancel(row.id, &row.owner_id) {
                Ok(()) | Err(cas_store::StoreError::NotFound(_)) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(ci_state)
}

/// cas-33fb: a delivery watch whose commit its task has since replaced (a
/// conflict re-park or request-changes reopen). Explicit reminders carry no
/// `delivery_wake` flag and keep SHA-only meaning; an unreadable task keeps
/// the watch. Publication retires only the automatic CI subscription.
pub fn replaced(tasks: &dyn cas_store::TaskStore, row: &cas_store::Reminder) -> bool {
    let (Some(task), Some(filter)) = (row.task_id.as_deref(), row.trigger_filter.as_ref()) else { return false };
    let Some(sha) = filter.get("sha").or_else(|| filter.get("commit")).and_then(Value::as_str) else { return false };
    if filter["delivery_wake"] != true { return false }
    let Ok(task) = tasks.get(task) else { return false };
    if row.trigger_event.as_deref() == Some("ci_completed") && published(&task) { return true; }
    let deliverables = &task.deliverables;
    deliverables.factory_branch_anchor.as_deref().is_none_or(|anchor| !anchor.eq_ignore_ascii_case(sha))
        && deliverables.historical_factory_branch_anchors.iter().any(|old| old.eq_ignore_ascii_case(sha))
}

pub fn arm_task_id(root: &Path, task: &str, actor: &str) {
    let result = (|| -> Result<()> {
        let task = crate::store::open_task_store_local(root)?.get(task)?;
        arm_task(root, &task, actor)
    })();
    if let Err(error) = result {
        tracing::error!(%task, %error, "delivery completion wake not armed");
    }
}

/// A completion already observed on the target needs local follow-up, not a
/// new external edge. Pending CI or containment watches cover future work.
pub fn watched(root: &Path, task: &Task, supervisor: &Agent) -> Result<bool> {
    let Some(sha) = task.deliverables.factory_branch_anchor.as_deref() else { return Ok(false) };
    let agents = crate::store::open_agent_store(root)?;
    Ok(crate::store::open_reminder_store(root)?.list_for_task(&task.id)?.iter().any(|row| {
        row.owner_id == row.target_id && row.cross_session
            && (row.owner_id == supervisor.id || (agents.get(&row.owner_id).is_ok_and(|owner| owner.role == cas_types::AgentRole::Supervisor)
                && Application.notice_recipient_id(agents.as_ref(), row.session_id.as_deref()) == supervisor.id))
            && row.trigger_filter.as_ref().is_some_and(|filter| {
                filter.get("sha").or_else(|| filter.get("commit")).and_then(Value::as_str) == Some(sha)
            })
            && match row.trigger_event.as_deref() {
                Some("ci_completed" | "branch_contained_in") if row.status == ReminderStatus::Pending => true,
                Some("branch_contained_in") if row.status == ReminderStatus::Fired => true,
                _ => false,
            }
    }))
}
