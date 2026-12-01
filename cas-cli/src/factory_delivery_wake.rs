//! Supervisor-owned completion edges for parked deliveries. The existing
//! reminder observers own probing/firing; this module only persists watches.
use std::path::Path;

use anyhow::{Context, Result};
use cas_store::{ReminderStatus, ReminderTriggerType};
use cas_types::{Agent, Task, TaskStatus};
use fs2::FileExt;
use serde_json::{Value, json};

use crate::mcp::tools::core::task::lifecycle::{close_ops, supervisor_push};
use crate::ui::factory::daemon::runtime::ci_watch;

pub(crate) const MISSING_WAKE: &str = "DELIVERY_WAKE_MISSING";

pub(crate) fn full_sha(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(crate) fn owner(root: &Path, task: &Task, actor: &str) -> Result<Option<Agent>> {
    let agents = crate::store::open_agent_store(root)?;
    let registered = agents.list(None)?;
    let actor = task.assignee.as_deref().and_then(|assignee| registered.iter()
        .find(|agent| agent.id == assignee || agent.name == assignee))
        .or_else(|| registered.iter().find(|agent| agent.id == actor || agent.name == actor));
    let Some(actor) = actor else { return Ok(None) };
    if let Some(supervisor) = crate::factory_session_scope::adopted_worker_supervisor(root, actor) {
        return Ok(Some(supervisor));
    }
    let Some(supervisor) = supervisor_push::resolve_worker_supervisor(
        agents.as_ref(), actor.factory_session.as_deref(),
    ) else { return Ok(None) };
    Ok(Some(agents.get(&supervisor.agent_id)?))
}

/// Serialize competing park/message/CI observations before pending-row dedup.
pub(crate) fn arm_event(
    root: &Path, supervisor: &Agent, task: &str, event: &str, filter: &Value, rearm: bool,
) -> Result<()> {
    let mut filter = filter.clone();
    filter["delivery_wake"] = Value::Bool(true);
    let lock = std::fs::OpenOptions::new().create(true).truncate(false)
        .read(true).write(true).open(root.join("delivery-wakes.lock"))?;
    lock.lock_exclusive()?;
    let reminders = crate::store::open_reminder_store(root)?;
    if reminders.list_for_task(task)?.iter().any(|row| {
        row.owner_id == supervisor.id && row.target_id == supervisor.id
            && row.trigger_event.as_deref() == Some(event)
            && row.trigger_filter.as_ref() == Some(&filter)
            && (row.status == ReminderStatus::Pending || (!rearm && row.status == ReminderStatus::Fired))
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
pub(crate) struct ArmPlan {
    supervisor: Agent,
    pub(crate) task: String,
    sha: String,
    target: String,
    ci: bool,
}

pub(crate) fn plan_task(root: &Path, task: &Task, actor: &str) -> Result<Option<ArmPlan>> {
    if task.status != TaskStatus::AwaitingMerge { return Ok(None); }
    let Some(supervisor) = owner(root, task, actor)? else { return Ok(None) };
    let sha = task.deliverables.factory_branch_anchor.as_deref()
        .filter(|sha| full_sha(sha)).context("parked delivery has no full commit SHA")?;
    let target = delivery_target(root, task)?;
    // cas-be96: a CI watch on a commit already in its target, or for a
    // workflow the repository does not define, polls GitHub forever. The
    // containment watch still reports the landing.
    let project = root.parent().unwrap_or(root);
    let ci = !contained(project, sha, &target) && ci_watch::local_workflow_defined(project, "CI");
    Ok(Some(ArmPlan { supervisor, task: task.id.clone(), sha: sha.to_string(), target, ci }))
}

/// The branch a parked delivery closes against, as close resolves it.
fn delivery_target(root: &Path, task: &Task) -> Result<String> {
    let tasks = crate::store::open_task_store_local(root)?;
    let epic = tasks.get_parent_epic(&task.id)?;
    let target = if let Some(target) = close_ops::effective_close_work_target(task, epic.as_ref()) {
        target.target_branch
    } else {
        let worktree_parent = task.worktree_id.as_deref().and_then(|id|
            crate::store::open_worktree_store(root).ok()?.get(id).ok().map(|worktree| worktree.parent_branch));
        close_ops::resolve_close_parent_branch(
            worktree_parent, epic.as_ref().and_then(|parent| parent.branch.clone()),
            epic.as_ref().and_then(|parent| parent.deliverables.work_target.as_ref().map(|target| target.target_branch.clone())),
            root.parent().unwrap_or(root),
        ).map_err(anyhow::Error::msg)?
    };
    Ok(ci_watch::normalize_external_target_branch(&target).to_string())
}

pub(crate) fn arm_plan(root: &Path, plan: &ArmPlan) -> Result<()> {
    arm_event(root, &plan.supervisor, &plan.task, "branch_contained_in",
        &json!({"commit": plan.sha, "target_branch": plan.target}), false)?;
    if !plan.ci { return Ok(()); }
    arm_event(root, &plan.supervisor, &plan.task, "ci_completed",
        &json!({"sha": plan.sha, "workflow": "CI"}), false)
}

pub(crate) fn arm_task(root: &Path, task: &Task, actor: &str) -> Result<()> {
    match plan_task(root, task, actor)? {
        Some(plan) => arm_plan(root, &plan),
        None => Ok(()),
    }
}

/// The commit is already on the target, locally or on its fetched remote.
fn contained(project: &Path, sha: &str, target: &str) -> bool {
    contained_tip(project, sha, target).is_some()
}

/// The target tip (fetched remote first, then local) that contains `sha`.
fn contained_tip(project: &Path, sha: &str, target: &str) -> Option<String> {
    [format!("refs/remotes/origin/{target}"), format!("refs/heads/{target}")].into_iter().find_map(|reference| {
        let args = ["merge-base", "--is-ancestor", sha, reference.as_str()].map(String::from);
        if !ci_watch::run_external_git_command(project, &args).is_ok_and(|output| output.success) {
            return None;
        }
        let args = ["rev-parse", "--verify", reference.as_str()].map(String::from);
        let output = ci_watch::run_external_git_command(project, &args).ok().filter(|output| output.success)?;
        Some(output.stdout.trim().to_string()).filter(|tip| full_sha(tip))
    })
}

pub(crate) const SUBMITTED: &str = "DELIVERY_ALREADY_SUBMITTED";

struct DeliveryTip<'a> {
    branch: Option<&'a str>,
    sha: String,
}

fn dispatch_tip<'a>(root: &Path, task: &'a Task) -> Option<DeliveryTip<'a>> {
    use crate::git_evidence::{git_commit_is_ancestor, resolve_branch_sha};

    if task.is_terminal() || task.task_type == cas_types::TaskType::Epic {
        return None;
    }
    let delivery = &task.deliverables;
    let start = delivery.factory_branch_start.as_ref().filter(|start| {
        delivery.work_target.as_ref() == Some(&start.work_target)
            && task.assignee.as_deref().is_none_or(|assignee| assignee == start.assignee)
    });
    if delivery.factory_branch_anchor.is_none() && start.is_none() {
        return None;
    }
    let project = root.parent().unwrap_or(root);
    if delivery.work_target.as_ref().is_some_and(|target| {
        !crate::mcp::tools::core::task::repo_context::repo_answers_to(project, &target.repo_selector)
    }) {
        return None;
    }
    if let Some(sha) = delivery.factory_branch_anchor.as_deref() {
        let branch = delivery.parked_branch.as_deref().or(start.map(|start| start.branch.as_str()))
            .or(task.branch.as_deref());
        return full_sha(sha).then(|| DeliveryTip { branch, sha: sha.to_string() });
    }
    let start = start?;
    let branch = start.branch.as_str();
    if !crate::mcp::tools::core::workflow::task_delivery_branch_matches(branch, &start.assignee, &task.id)
        || !full_sha(&start.base_sha)
    {
        return None;
    }
    let sha = resolve_branch_sha(project, &format!("refs/remotes/origin/{branch}^{{commit}}"))?;
    if !full_sha(&sha) || sha == start.base_sha || !git_commit_is_ancestor(project, &start.base_sha, &sha)
        || delivery.historical_factory_branch_anchors.iter().any(|old| {
            full_sha(old) && git_commit_is_ancestor(project, &sha, old)
        })
        || close_ops::task_attribution::commit_claims_another_task(
            project, &sha, &close_ops::task_commit_identity(task, None),
        )
    {
        return None;
    }
    Some(DeliveryTip { branch: Some(branch), sha })
}

pub(crate) struct DispatchDeliveries<'a> {
    root: &'a Path,
    prs: Vec<crate::cloud::peers_detail::PeerPr>,
}

pub(crate) enum SubmittedDelivery<'a> {
    Landed { sha: String, target: String },
    PullRequest(&'a crate::cloud::peers_detail::PeerPr),
}

impl SubmittedDelivery<'_> {
    pub(crate) fn refusal(&self, task_id: &str) -> String {
        match self {
            Self::Landed { sha, target } => format!(
                "{SUBMITTED}: {task_id} already landed at {sha} on {target}; reconcile the delivery instead of spawning."
            ),
            Self::PullRequest(pr) => {
                let state = if pr.in_merge_queue { "queued" } else { "open" };
                format!("{SUBMITTED}: {task_id} already has {state} PR #{} for {} at {}; nothing was reassigned.",
                    pr.number, pr.branch, pr.head_sha)
            }
        }
    }

    pub(crate) fn data(&self, task_id: &str) -> Value {
        match self {
            Self::Landed { sha, target } => json!({"code": SUBMITTED, "task_id": task_id, "commit": sha, "target": target}),
            Self::PullRequest(pr) => json!({"code": SUBMITTED, "task_id": task_id, "pr_number": pr.number, "commit": pr.head_sha}),
        }
    }
}

impl<'a> DispatchDeliveries<'a> {
    pub(crate) fn load(root: &'a Path) -> Self {
        Self { root, prs: crate::cloud::peers_detail::local_open_prs(root) }
    }

    pub(crate) fn submitted(&self, task: &Task) -> Option<SubmittedDelivery<'_>> {
        let tip = dispatch_tip(self.root, task)?;
        let project = self.root.parent().unwrap_or(self.root);
        if let Ok(target) = delivery_target(self.root, task)
            && contained(project, &tip.sha, &target)
        {
            return Some(SubmittedDelivery::Landed { sha: tip.sha, target });
        }
        self.prs.iter().find(|pr| {
            pr.state == "OPEN" && pr.head_sha == tip.sha && match tip.branch {
                Some(branch) => pr.branch == branch.strip_prefix("origin/").unwrap_or(branch),
                None => task.assignee.as_deref().is_some_and(|worker| {
                    crate::mcp::tools::core::workflow::task_delivery_branch_matches(&pr.branch, worker, &task.id)
                }),
            }
        }).map(SubmittedDelivery::PullRequest)
    }
}

/// Automatic post-merge verifiers the reconcile pass keeps running at once.
const RECONCILE_IN_FLIGHT: usize = 4;

/// GH #2282: close deliveries that already landed on their recorded
/// target outside `worktree_merge`: a PR into any branch, a manual merge or a
/// promotion. The ordinary close reuses an approval; with no verdict it
/// dispatches the post-merge verifier, at most [`RECONCILE_IN_FLIGHT`] at
/// once, and that approval closes the task. A recorded landing is attempted
/// once; a gate that holds it goes to the supervisor. Uncontained deliveries
/// are left to G-70 and the ordinary merge path.
pub(crate) async fn reconcile_contained(root: &Path, session: &str) -> Result<()> {
    use cas_types::VerificationDispatchState;
    let agents = crate::store::open_agent_store(root)?;
    let Some(supervisor) = crate::mcp::tools::service::orphan_recovery::live_session_supervisors(agents.as_ref(), session)
        .into_iter().find_map(|id| agents.get(&id).ok().filter(|agent| agent.role == cas_types::AgentRole::Supervisor))
    else { return Ok(()) };
    let project_id = crate::cloud::resolve_canonical_id(root);
    let project = root.parent().unwrap_or(root);
    let active = |id: &str| cas_store::get_latest_verification_dispatch(root, id).ok().flatten().is_some_and(|dispatch|
        matches!(dispatch.state, VerificationDispatchState::Pending | VerificationDispatchState::Claimed)
            && dispatch.deadline_at > chrono::Utc::now());
    let tasks = crate::store::open_task_store_local(root)?;
    let parked = tasks.list(Some(TaskStatus::AwaitingMerge))?;
    let mut in_flight = parked.iter().filter(|task| active(&task.id)).count();
    let verifications = crate::store::open_verification_store(root)?;
    let mut core = None;
    let mut stranded = Vec::new();
    for task in parked.into_iter().chain(tasks.list(Some(TaskStatus::Open))?) {
        let open = task.status == TaskStatus::Open;
        if task.task_type == cas_types::TaskType::Epic || task.deliverables.merge_conflicted
            || task.deliverables.green_merge_commit.is_some()
        {
            continue;
        }
        let Some(tip) = (if open { dispatch_tip(root, &task) } else {
            task.deliverables.factory_branch_anchor.as_deref().filter(|sha| full_sha(sha))
                .map(|sha| DeliveryTip { branch: None, sha: sha.to_string() })
        }) else { continue };
        if active(&task.id) || !crate::mcp::tools::core::task::task_owned_by_project(&task, root, project_id.as_deref()) {
            continue;
        }
        let anchor = tip.sha.as_str();
        let Ok(target) = delivery_target(root, &task) else { continue };
        let Some(landed) = contained_tip(project, anchor, &target) else {
            if !open && let Some((trunk, why)) = retired_target(root, project, &task, &target) {
                stranded.push((task.id.clone(), anchor.to_string(), target, trunk, why));
            }
            continue
        };
        let approved = close_ops::close_cycle_verdict(
            root,
            cas_store::get_latest_verification_dispatch(root, &task.id)?.as_ref(),
            verifications.get_latest_for_task(&task.id)?.as_ref(),
        )?.is_some_and(|verdict| verdict.status == cas_types::VerificationStatus::Approved);
        if !approved && in_flight >= RECONCILE_IN_FLIGHT { continue }
        let core = match &core {
            Some(core) => core,
            None => core.insert(reconcile_core(root, &supervisor)?),
        };
        if open {
            let mut parked = task.clone();
            parked.status = TaskStatus::AwaitingMerge;
            parked.deliverables.mint_or_append(anchor);
            parked.deliverables.parked_branch = tip.branch.map(str::to_string);
            parked.pending_verification = false;
            parked.pending_worktree_merge = false;
            parked.updated_at = chrono::Utc::now();
            if let Err(error) = crate::store::open_task_store(root)?.update_if_current(&parked, &task) {
                tracing::debug!(task_id = %task.id, %error, "contained delivery park deferred");
                continue;
            }
        }
        let outcome = close_ops::as_contained_reconcile_close(core.close_after_published_merge(
            &task.id, &landed, cas_types::MergeCiAdmission::Advisory, None,
        )).await;
        if active(&task.id) {
            in_flight += 1;
        }
        tracing::info!(task_id = %task.id, %target, %landed, outcome = %outcome.followup(&task.id), "reconciled contained delivery");
        let crate::mcp::tools::core::task::lifecycle::merge_close::CassyMergeClose::Held(gate) = outcome else { continue };
        if active(&task.id) { continue }
        let detail = format!("Delivery {anchor} for {} is on {target} at {landed}, but Cassy's close is held. The supervisor owns this gate; the delivery remains parked.\n{gate}", task.id);
        crate::supervisor_notices::enqueue_with_context(
            root, &crate::supervisor_notices::Recipient::agent(&supervisor), "post_merge_close_recovery", &detail,
            &format!("{}:{anchor}:{landed}", task.id),
            Some(json!({"task_id": task.id, "delivery": anchor, "merge": landed, "target": target, "owner": "supervisor"})),
        )?;
    }
    if stranded.is_empty() { return Ok(()) }
    stranded.sort();
    let prefix = crate::mcp::tools::core::guidance::supervisor_prefix();
    let detail = stranded.iter().map(|(id, _, target, trunk, why)| format!(
        "- {id}: {target} {why}. Retarget: {prefix}task action=update id={id} proof_scope_fix=true target_branch={trunk} reason=\"{target} {why}\""
    )).collect::<Vec<_>>().join("\n");
    crate::supervisor_notices::enqueue_with_context(
        root, &crate::supervisor_notices::Recipient::agent(&supervisor), "retired_epic_target",
        &format!("{} parked deliveries target a branch that can no longer take them:\n{detail}", stranded.len()),
        &stranded.iter().map(|(id, anchor, ..)| format!("{id}@{anchor}")).collect::<Vec<_>>().join(","),
        Some(json!({"task_ids": stranded.iter().map(|(id, ..)| id).collect::<Vec<_>>()})),
    )?;
    Ok(())
}

/// cas-2ec7: a parked target that is gone from origin, or a release train
/// already landed on the trunk, never merges; returns the trunk and why.
fn retired_target(root: &Path, project: &Path, task: &Task, target: &str) -> Option<(String, &'static str)> {
    if task.delivery_mode == cas_types::DeliveryMode::LocalMerge { return None }
    let git = |args: &[&str]| ci_watch::run_external_git_command(project, &args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>())
        .ok().map(|output| output.success);
    let trunk = crate::mcp::tools::core::task::repo_context::resolve_default_branch(project).ok()?;
    let origin = |branch: &str| format!("refs/remotes/origin/{branch}");
    if !git(&["rev-parse", "--verify", "--quiet", &origin(&trunk)])? { return None }
    if !git(&["rev-parse", "--verify", "--quiet", &origin(target)])? { return Some((trunk, "is gone from origin")) }
    let epic = crate::store::open_task_store_local(root).ok()?.get_parent_epic(&task.id).ok()??;
    (crate::mcp::tools::core::task::retired_trains::is_release_train(&epic) && epic.effective_epic_branch() == Some(target)
        && git(&["merge-base", "--is-ancestor", &origin(target), &origin(&trunk)])?)
        .then_some((trunk, "is a release train already landed on the trunk"))
}

/// The session supervisor's server-internal identity, with a daemon so a
/// dispatched verifier is Cassy's automatic one.
fn reconcile_core(root: &Path, supervisor: &Agent) -> Result<crate::mcp::CasCore> {
    let daemon = crate::mcp::daemon::EmbeddedDaemon::new(crate::mcp::daemon::EmbeddedDaemonConfig {
        cas_root: root.to_path_buf(),
        cloud_sync_enabled: false,
        ..Default::default()
    });
    let core = crate::mcp::CasCore::with_daemon(root.to_path_buf(), None, Some(std::sync::Arc::new(daemon)));
    core.bind_agent_identity(supervisor.id.clone(), crate::mcp::AgentIdentitySource::ServerInternal)
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    Ok(core)
}

/// A retried close has committed a new delivery boundary. Establish its
/// watches before retiring automatic watches for the superseded boundary;
/// explicit manual reminders keep their own lifecycle.
pub(crate) fn advance_task(root: &Path, task: &Task, actor: &str, previous: Option<&str>) -> Result<()> {
    arm_task(root, task, actor)?;
    let Some(previous) = previous.filter(|old| Some(*old) != task.deliverables.factory_branch_anchor.as_deref()) else { return Ok(()) };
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
    Ok(())
}

pub(crate) fn arm_task_id(root: &Path, task: &str, actor: &str) {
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
pub(crate) fn watched(root: &Path, task: &Task, supervisor: &Agent) -> Result<bool> {
    let Some(sha) = task.deliverables.factory_branch_anchor.as_deref() else { return Ok(false) };
    let agents = crate::store::open_agent_store(root)?;
    Ok(crate::store::open_reminder_store(root)?.list_for_task(&task.id)?.iter().any(|row| {
        row.owner_id == row.target_id && row.cross_session
            && (row.owner_id == supervisor.id || (agents.get(&row.owner_id).is_ok_and(|owner| owner.role == cas_types::AgentRole::Supervisor)
                && supervisor_push::resolve_notice_recipient(agents.as_ref(), row.session_id.as_deref()).id == supervisor.id))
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
