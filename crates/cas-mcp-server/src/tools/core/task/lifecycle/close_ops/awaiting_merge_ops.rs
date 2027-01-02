//! Parking at AwaitingMerge, anchor advances and direct-update close guards.
use super::*;
use crate::tools::core::workflow::premerge_verification::{git, review_target_for_mode};
use crate::git_evidence::git_merge_base;
use cas_landing::repeat_review_refusal::VersionSize;
use cas_review_facts::rejections::{grew_after_simplify, growth_warning};

/// The commit a landed delivery forked from: the newest target state known to
/// predate the landing, never the parent order of the delivered tip.
fn landed_fork(
    repo: &std::path::Path, task: &Task, target: &str, landed: &str, before: Option<&str>, tip: &str,
) -> Option<String> {
    let start = task.deliverables.factory_branch_start.as_ref().map(|start| start.base_sha.as_str());
    if start == Some(tip) {
        return Some(tip.to_string());
    }
    let fork = |state: &str| (!git_commit_is_ancestor(repo, tip, state))
        .then(|| git_merge_base(repo, state, tip)).flatten();
    let integrated = || crate::qa_evidence::delivery_range(repo, tip, landed, start)
        .filter(|(_, merge)| merge != tip)
        .and_then(|(base, _)| fork(&base));
    let moved = || {
        let refs = [format!("refs/remotes/origin/{target}"), format!("refs/heads/{target}")];
        let published = task.delivery_mode != cas_types::DeliveryMode::LocalMerge;
        let name = refs.iter().skip(usize::from(!published))
            .find(|name| resolve_branch_sha(repo, name).is_some())?;
        git(repo, &["rev-list", "--walk-reflogs", "--max-count=500", name]).ok()?
            .lines().find_map(&fork)
    };
    before.and_then(&fork).or_else(integrated).or_else(moved)
        .or_else(|| start.filter(|start| git_commit_is_ancestor(repo, start, tip)).map(str::to_string))
        .or_else(|| resolve_branch_sha(repo, &format!("{tip}^2")).is_none()
            .then(|| resolve_branch_sha(repo, &format!("{tip}^1"))).flatten())
}

/// Measure what `tip` delivers to `target` and record the fork it was measured
/// from, so a later measurement after the target absorbed `tip` still holds.
pub(crate) fn record_delivery_boundary(
    repo: &std::path::Path, task: &mut Task, target: &str, target_head: &str, before: Option<&str>, tip: &str,
) -> Result<(), String> {
    let recorded = || task.deliverables.delivery_boundary.as_ref()
        .filter(|known| known.target_branch == target && known.tip == tip)
        .map(|known| known.base.clone());
    let base = if git_commit_is_ancestor(repo, tip, target_head) {
        recorded().or_else(|| landed_fork(repo, task, target, target_head, before, tip))
    } else {
        git_merge_base(repo, target_head, tip)
    };
    let (base, mut paths) = base
        .and_then(|base| crate::delivery_identity::changed_paths(repo, &base, tip).map(|paths| (base, paths)))
        .ok_or_else(|| format!("could not measure delivery paths for {tip} against {target}"))?;
    paths.sort_unstable();
    task.deliverables.files_changed = paths;
    task.deliverables.delivery_boundary = Some(cas_types::DeliveryBoundary {
        target_branch: target.to_string(), base, tip: tip.to_string(),
    });
    Ok(())
}

fn record_parked_boundary(repo: &std::path::Path, task: &mut Task, target: &str, tip: &str) -> cas_store::Result<()> {
    review_target_for_mode(repo, target, task.delivery_mode)
        .and_then(|head| record_delivery_boundary(repo, task, target, &head, None, tip))
        .map_err(cas_store::StoreError::Other)
}

impl CasCore {
    // gate[G-87 close-after-merge integrity]: Task cancel supervisor authority (TASK CANCEL REJECTED)
    pub(super) fn cancellation_supervisor(&self) -> Result<cas_types::Agent, String> {
        self.resolve_live_supervisor_authority()
            .map_err(|error| crate::gates::tag("G-87", match error {
                SupervisorAuthorityError::Identity(error) => format!(
                    "TASK CANCEL REJECTED: cancel requires an authenticated registered supervisor; caller identity could not be resolved ({error})."
                ),
                SupervisorAuthorityError::Store(error) | SupervisorAuthorityError::StoreBusy(error) => format!(
                    "TASK CANCEL REJECTED: supervisor authority could not be checked ({error})."
                ),
                SupervisorAuthorityError::NotRegistered { caller_id, error } => format!(
                    "TASK CANCEL REJECTED: caller `{caller_id}` is not a registered supervisor ({error})."
                ),
                SupervisorAuthorityError::NotLive(caller) => format!(
                    "TASK CANCEL REJECTED: only a live registered supervisor may cancel or reopen cancelled work. Caller `{}` has role {}.",
                    caller.name, caller.role
                ),
            }))
    }

    pub(crate) fn verification_dispatch_owner(&self, requester_id: &str) -> Result<String, McpError> {
        let agent_store = self.open_agent_store()?;
        let requester = agent_store.get(requester_id).map_err(|_| McpError {
            code: ErrorCode::INVALID_REQUEST,
            message: Cow::from(
                "Verification dispatch requires an authenticated registered Cassy session.",
            ),
            data: None,
        })?;
        if requester.role == cas_types::AgentRole::Worker
            && (requester.metadata.contains_key("train_owner")
                || crate::factory_session_scope::WorkerHost::current(&self.cas_root, requester.factory_session.as_deref())
                    .map_err(|error| Self::error(ErrorCode::INVALID_REQUEST, error))?.is_some())
        {
            return Err(Self::error(ErrorCode::INVALID_REQUEST,
                "Worker hosts cannot issue verification; park the delivery for its train owner."));
        }
        if requester.role != cas_types::AgentRole::Worker || requester.factory_session.is_none() {
            return Ok(requester.id);
        }
        let owner_id = super::super::supervisor_push::resolve_worker_supervisor(
            agent_store.as_ref(),
            requester.factory_session.as_deref(),
        )
        .map(|supervisor| supervisor.agent_id)
        // A registered worker may own issuance when no live supervisor is
        // registered. This does not grant verdict authority: the worker must
        // still mint, bind, and present the one-time capability to a distinct
        // registered task-verifier child.
        .unwrap_or(requester.id);
        Ok(owner_id)
    }

    pub(super) fn record_close_rejection_activity(&self, task_id: &str, reason: &str, message: &str) {
        let Ok(agent_id) = self.get_agent_id() else {
            return;
        };
        let Ok(event_store) = cas_store::SqliteEventStore::open(&self.cas_root) else {
            return;
        };
        use cas_store::EventStore;
        use cas_types::{Event, EventEntityType, EventType};

        let event = Event::new(
            EventType::WorkerVerificationBlocked,
            EventEntityType::Agent,
            &agent_id,
            format!("task close rejected: {task_id} {reason}"),
        )
        .with_session(agent_id)
        .with_metadata(serde_json::json!({
            "task_id": task_id,
            "close_rejected": true,
            "reason": reason,
            "message": message,
        }));
        if let Err(e) = event_store.record(&event) {
            tracing::warn!(task_id = %task_id, error = %e, "failed to record close rejection activity");
        }
    }

    pub(super) fn retire_delivered_worker_cache(&self, task: &Task) {
        let Some(assignee) = task.assignee.as_deref() else {
            return;
        };
        let Ok(store) = self.open_agent_store() else {
            return;
        };
        let Ok(agents) = store.list(None) else {
            return;
        };
        let Some(agent) = agents
            .into_iter()
            .find(|agent| cas_types::task_assignee_matches(Some(assignee), &agent.id, &agent.name))
        else {
            return;
        };
        // Legacy multi-task ownership cannot retire another active delivery's
        // cache. Store errors fail closed; only a known parked/closed worker runs.
        let Ok(task_store) = crate::store::open_task_store(&self.cas_root) else {
            return;
        };
        let Ok(tasks) = task_store.list(None) else {
            return;
        };
        if tasks.iter().any(|other| {
            other.id != task.id
                && other.status == TaskStatus::InProgress
                && cas_types::task_assignee_matches(other.assignee.as_deref(), &agent.id, &agent.name)
        }) {
            return;
        }
        let Some(worktree) = agent
            .metadata
            .get("clone_path")
            .map(std::path::PathBuf::from)
        else {
            return;
        };
        // A cacheless delivery has nothing to retire. Do not launch a writer
        // that can outlive its checkout/store (including temporary fixtures).
        if !crate::factory_scratch::worker_target_dir(&worktree)
            .join("debug")
            .is_dir()
        {
            return;
        }
        let Ok(head) = crate::bounded_process::Command::new("git")
            .arg("-C")
            .arg(&worktree)
            .args(["rev-parse", "HEAD"])
            .output()
        else {
            return;
        };
        if !head.status.success() {
            return;
        }
        let Ok(head) = String::from_utf8(head.stdout) else {
            return;
        };
        let expected_head = head.trim().to_string();
        let task_id = task.id.clone();
        let root = self.cas_root.clone();
        let retention = self.load_config().factory().target_cache_retention_count;
        // Recursive unlinking must not hold the MCP task mutation budget.
        // Failure leaves regenerable outputs for later GC; delivery is durable.
        std::thread::spawn(move || {
            let Ok(store) = crate::store::open_task_store(&root) else {
                return;
            };
            let Ok(tasks) = store.list(None) else {
                return;
            };
            if !tasks.iter().any(|current| {
                current.id == task_id
                    && matches!(
                        current.status,
                        TaskStatus::AwaitingMerge | TaskStatus::Closed
                    )
            }) || tasks.iter().any(|other| {
                other.id != task_id
                    && other.status == TaskStatus::InProgress
                    && cas_types::task_assignee_matches(other.assignee.as_deref(), &agent.id, &agent.name)
            }) {
                return;
            }
            if let Err(error) = crate::factory_target_cache::parked::park(
                &root,
                &worktree,
                retention,
                Some(&expected_head),
            ) {
                tracing::warn!(%error, worktree = %worktree.display(), "parked worker cache retirement deferred");
            }
        });
    }

    pub fn park_task_awaiting_merge(
        &self,
        task_store: &dyn cas_store::TaskStore,
        task: &Task,
        expected: &Task,
        loaded: &Task,
        reason: &str,
        message: &str,
        factory_branch_anchor: Option<String>,
        merge_conflicted: bool,
        measured_branch: Option<String>,
        close_reason: Option<&str>,
        park_source: ParkSource<'_>,
    ) -> cas_store::Result<Option<(VersionSize, VersionSize)>> {
        let grew = factory_branch_anchor.as_deref()
            .and_then(|head| grew_after_simplify(&self.cas_root, task, head).ok().flatten());
        let mut parked = task.clone();
        let now = chrono::Utc::now();
        parked.status = TaskStatus::AwaitingMerge;
        parked.deliverables.parked_close_reason = close_reason
            .map(str::trim)
            .filter(|reason| !reason.is_empty())
            .map(str::to_string);
        parked.deliverables.merge_conflicted = merge_conflicted;
        // gate-audit[park_source]: selector Measured absence selects a source-free owner review; it does not waive delivery validation or authority.
        match park_source {
            ParkSource::Branch { .. } | ParkSource::Delivery if task.execution_note.as_deref() != Some("no-code")
                || measured_branch.is_some() || factory_branch_anchor.is_some() => {
                if let Some(tip) = factory_branch_anchor.as_deref() {
                    if let Some(previous) = parked.deliverables.factory_branch_anchor.as_ref()
                        && previous != tip
                        && !parked.deliverables.historical_factory_branch_anchors.contains(previous)
                    {
                        parked.deliverables.historical_factory_branch_anchors.push(previous.clone());
                    }
                    parked.deliverables.mint_or_append(tip);
                }
                parked.deliverables.record_park(
                    measured_branch.as_deref(),
                    factory_branch_anchor.as_deref(),
                    task.assignee.as_deref(),
                );
            }
            ParkSource::Branch { .. } | ParkSource::Delivery | ParkSource::NoDelivery => {}
        }
        let repo = match park_source {
            ParkSource::Branch { repo, target } => {
                if let Some(tip) = parked.deliverables.factory_branch_anchor.clone() {
                    record_parked_boundary(repo, &mut parked, target, &tip)?;
                }
                Some(repo)
            }
            ParkSource::Delivery | ParkSource::NoDelivery => None,
        };
        self.refresh_delivery_publication(task_store, &mut parked, repo);
        // Parking precedes verification dispatch. Clear only this task's
        // pending flag so the next close attempt can create a fresh typed
        // dispatch after the merge gate succeeds.
        parked.pending_verification = false;
        parked.pending_worktree_merge = false;
        parked.updated_at = now;

        let mut audit = audit::parked_note(now, reason);
        // Snapshot the same authenticated owner used for delivery dispatch.
        // Measurement is best effort and never changes park admission.
        let owner_machine = (|| {
            let agents = self.open_agent_store().ok()?;
            let worker = agents.get(&self.get_registered_agent_id_read_only().ok()?).ok()?;
            let owner = super::super::supervisor_push::resolve_worker_supervisor(
                agents.as_ref(), worker.factory_session.as_deref())?;
            agents.get(&owner.agent_id).ok()?.machine_id
        })();
        if let Some(machine) = owner_machine { audit.push_str(&format!(" merge_owner_machine={machine}")); }
        parked.notes = if parked.notes.is_empty() {
            audit
        } else {
            format!("{}\n\n{}", parked.notes, audit)
        };

        match update_close_snapshot_preserving_notes(task_store, &mut parked, expected, loaded) {
            Err(e) => {
                tracing::warn!(
                    task_id = %task.id,
                    error = %e,
                    "failed to park task awaiting merge after close rejection"
                );
                return Err(e);
            }
            Ok(persisted_at) => {
                crate::tools::service::mutation_receipt::task_disposition_committed(
                    &task.id,
                    &format!("task `{}` parked awaiting_merge on {} at {}{}", task.id,
                        parked.deliverables.parked_branch.as_deref().unwrap_or("recorded delivery branch"),
                        parked.deliverables.factory_branch_anchor.as_deref().unwrap_or("recorded delivery tip"),
                        growth_warning(&grew)),
                );
                #[cfg(any(test, feature = "test-support"))]
                lifecycle_race_hook::fire_after_park(&task.id);
                if let Err(error) = crate::cloud::syncer::publish_task(&self.cas_root, &task.id) {
                    tracing::warn!(task_id = %task.id, %error, "park not published to Cloud; the next sync tick retries");
                }
                self.retire_delivered_worker_cache(&parked);
                let actor = self.get_agent_id().unwrap_or_else(|_| "unknown".into());
                let config = self.current_verification_config();
                if config.verification_enabled() && config.verification_advisory_only()
                    && parked.task_type != TaskType::Epic && parked.deliverables.factory_branch_anchor.is_some()
                {
                    let core = self.clone();
                    let delivery = parked.clone();
                    let requester = actor.clone();
                    let spawn = std::thread::Builder::new().name("advisory-review".into()).spawn(move || {
                        if let Err(error) = core.advisory_dispatch(&delivery, &requester)
                            .and_then(|dispatch| core.emit_premerge_review_handoff(&delivery, &dispatch))
                        {
                            tracing::warn!(task_id = %delivery.id, %error, "could not start advisory review");
                        }
                    });
                    if let Err(error) = spawn { tracing::warn!(task_id = %parked.id, %error, "could not schedule advisory review"); }
                }
                let ci_state = match crate::factory_delivery_wake::arm_task_with_ci_state(&self.cas_root, &parked, &actor) {
                    Ok(state) => state,
                    Err(error) => {
                        tracing::error!(task_id = %task.id, %error, "park committed without completion wake");
                        None
                    }
                };
                let actor_name = self
                    .open_agent_store()
                    .ok()
                    .and_then(|s| s.get(&actor).ok())
                    .map(|a| a.name)
                    .unwrap_or_else(|| actor.clone());
                let occurrence = super::super::supervisor_push::occurrence_from_updated_at(persisted_at);
                if let Err(e) = self.push_task_lifecycle_with_branch_tip(
                    &task.id,
                    &task.title,
                    task.status,
                    TaskStatus::AwaitingMerge,
                    &actor_name,
                    Some(reason),
                    super::super::supervisor_push::LifecycleTransition::AwaitingMerge,
                    &occurrence,
                    parked.deliverables.factory_branch_anchor.as_deref(),
                    ci_state,
                ) {
                    tracing::error!(
                        task_id = %task.id,
                        error = %e,
                        "supervisor lifecycle push failed after AwaitingMerge park (task remains AwaitingMerge; replay outbox)"
                    );
                }
            }
        }

        if let Ok(agent_store) = self.open_agent_store() {
            if let Err(e) = agent_store
                .release_lease_for_task(&task.id, "MERGE REQUIRED: parked awaiting_merge")
            {
                tracing::warn!(
                    task_id = %task.id,
                    error = %e,
                    "failed to release task lease after merge-gated close rejection"
                );
            }
        }
        crate::cloud::peer_claims::release_task_claim_in_background(&self.cas_root, &task.id);
        crate::cloud::file_leases::release_for_task(&self.cas_root, &task.id);

        self.record_close_rejection_activity(&task.id, reason, message);
        Ok(grew)
    }

    /// Refresh historical publication evidence at a delivery mutation, never from cached refs.
    fn refresh_delivery_publication(
        &self,
        task_store: &dyn cas_store::TaskStore,
        task: &mut Task,
        repo_path: Option<&std::path::Path>,
    ) {
        task.deliverables.published_delivery = None;
        if task.delivery_mode != cas_types::DeliveryMode::PushBranch {
            return;
        }
        let Ok(parent) = task_store.get_parent_epic(&task.id) else { return };
        let target = effective_close_work_target(task, parent.as_ref());
        let repo = repo_path.map(|path| Ok(path.to_path_buf())).unwrap_or_else(|| {
            match target.as_ref() {
                Some(target) => crate::tools::core::task::repo_context::resolve_repo_context(
                    &self.cas_root, target,
                ).map(|context| context.repo_root),
                None => resolve_close_gate_repo_root(&self.cas_root),
            }
        });
        let (Ok(repo), Some(branch), Some(tip)) = (
            repo, task.deliverables.parked_branch.as_deref(),
            task.deliverables.factory_branch_anchor.as_deref(),
        ) else { return };
        let remote_ref = format!("refs/heads/{branch}");
        let timeout = std::time::Duration::from_secs(10);
        let mut command = crate::bounded_process::Command::new("git");
        command.current_dir(repo).env("GIT_TERMINAL_PROMPT", "0")
            .args(["ls-remote", "--heads", "--refs", "origin", &remote_ref]);
        if let Ok(output) = crate::bounded_process::run_command(
            &mut command, crate::bounded_process::Deadline::after(timeout), timeout,
        ) && output.status.success()
            && String::from_utf8_lossy(&output.stdout).split_whitespace()
                .eq([tip, remote_ref.as_str()])
        {
            task.deliverables.published_delivery = Some(cas_types::PublishedDelivery {
                branch: branch.to_string(), commit: tip.to_string(), work_target: target,
                delivery_cycle: task.deliverables.delivery_cycle,
                observed_at: chrono::Utc::now(),
            });
        }
    }

    /// Advance a parked task's delivery boundary when its worker continues
    /// the same unmerged delivery after the first AwaitingMerge park (GH #744 /
    /// #743). The first anchor remains in `notes` for auditability. A later
    /// task on the mutable factory branch must not change this task's anchor.
    /// cas-ba4a: the live factory tip when it may become `task`'s parked
    /// delivery anchor on a close retry (GH #744: the worker pushed a fix
    /// after parking). The tip must strictly descend from the recorded anchor
    /// and every commit between them must be this task's: none names another
    /// task, and none postdates a sibling task's lease on the same worker.
    /// Anything else is a later task's work on the same lane and the parked
    /// anchor stands.
    pub(crate) fn eligible_awaiting_merge_advance(
        &self,
        task: &Task,
        repo_path: &std::path::Path,
        candidate: Option<&str>,
    ) -> Option<String> {
        if task.status != TaskStatus::AwaitingMerge {
            return None;
        }
        let branch = task_delivery_branch(repo_path, task)?;
        let pushed = delivery_branch_tip(repo_path, task, &branch)?;
        let candidate = resolve_branch_sha(repo_path, candidate?)?;
        (candidate == pushed).then_some(candidate)
    }


    /// cas-ba4a: the first lease another unclosed task of the same worker
    /// took after this task's own latest lease. Commits from then on belong
    /// to that task, whatever its status (Open, Blocked, InProgress, ...).
    pub(super) fn sibling_lease_boundary(
        &self,
        task_store: &dyn cas_store::TaskStore,
        task: &Task,
    ) -> Option<i64> {
        self.sibling_lease_start(task_store, task).map(|(_, claimed)| claimed.timestamp())
    }

    // Retain the exact claim and task identity for diagnostics; second-rounded
    // attribution cutoffs cannot distinguish two successive leases that second.
    pub(super) fn sibling_lease_start(
        &self,
        task_store: &dyn cas_store::TaskStore,
        task: &Task,
    ) -> Option<(String, chrono::DateTime<chrono::Utc>)> {
        let assignee = task.assignee.as_deref()?;
        let agent_store = self.open_agent_store().ok()?;
        let claims = |task_id: &str| -> Vec<chrono::DateTime<chrono::Utc>> {
            agent_store
                .get_lease_history(task_id, None)
                .unwrap_or_default()
                .into_iter()
                .filter(|entry| entry.event_type == "claimed")
                .map(|entry| entry.timestamp)
                .collect()
        };
        let own_latest = claims(&task.id).into_iter().max();
        task_store
            .list(None)
            .ok()?
            .into_iter()
            .filter(|other| {
                other.id != task.id
                    && other.status != TaskStatus::Closed
                    && other
                        .assignee
                        .as_deref()
                        // not ownership: two tasks' stored assignees
                        .is_some_and(|name| name.eq_ignore_ascii_case(assignee))
            })
            .flat_map(|other| claims(&other.id).into_iter().map(move |claimed| (other.id.clone(), claimed)))
            .filter(|(_, claimed)| own_latest.is_none_or(|own| *claimed > own))
            .min_by_key(|(_, claimed)| *claimed)
    }


    /// cas-00eb (cas-f1f4 regression): a recorded anchor may only move along
    /// this task's own lineage. Commit messages alone cannot tell (cas-ba4a
    /// catches only messages that name another task), so two structural
    /// stops apply:
    /// - the measured branch must be this task's per-task branch
    ///   (`factory/<assignee>-<task>`), or its active assignee's plain lane
    ///   with every authored continuation commit explicitly claiming this task;
    /// - no other open task's anchor may sit between the recorded anchor and
    ///   the tip, because that commit is another delivery's boundary.
    pub(crate) fn tip_is_own_task_lineage(
        &self,
        task_store: &dyn cas_store::TaskStore,
        task: &Task,
        repo_path: &std::path::Path,
        measured_branch: Option<&str>,
        recorded: &str,
        tip: Option<&str>,
    ) -> bool {
        self.tip_is_own_task_lineage_with_receipt(
            task_store, task, repo_path, measured_branch, recorded, tip, false,
        )
    }

    pub(super) fn tip_is_own_task_lineage_with_receipt(
        &self,
        task_store: &dyn cas_store::TaskStore,
        task: &Task,
        repo_path: &std::path::Path,
        measured_branch: Option<&str>,
        recorded: &str,
        tip: Option<&str>,
        explicit_final_tip: bool,
    ) -> bool {
        let (Some(branch), Some(tip)) = (measured_branch, tip) else {
            return false;
        };
        let branch = branch.strip_prefix("origin/").unwrap_or(branch);
        let own_task_branch = match task.assignee.as_deref() {
            Some(assignee) => branch == crate::factory_isolation::worker_task_branch(assignee, &task.id),
            // A released per-task branch still identifies the task. Keep the
            // recorded-branch and per-task-shape checks: a plain shared lane
            // must never advance its prior task's anchor to later work.
            None => task_delivery_branch_candidates(task).iter().any(|known| known == branch)
                && branch.strip_prefix("factory/")
                    .and_then(|name| name.strip_suffix(&format!("-{}", task.id)))
                    .is_some_and(|holder| !holder.is_empty()),
        };
        let plain_lane = task.assignee.as_deref().is_some_and(|assignee| {
            branch == crate::factory_isolation::expected_worker_branch(assignee)
                && matches!(task.status, TaskStatus::InProgress | TaskStatus::Blocked)
        });
        if !own_task_branch && !plain_lane {
            return false;
        }
        let Ok(others) = task_store.list(None) else {
            return false;
        };
        let own_active_lane = plain_lane && task.assignee.as_deref().is_some_and(|assignee| {
            !others.iter().any(|other| {
                    other.id != task.id
                        && other.status == TaskStatus::InProgress
                        && other.assignee.as_deref()
                            // not ownership: two tasks' stored assignees
                            .is_some_and(|name| name.eq_ignore_ascii_case(assignee))
                })
                && git_commit_is_ancestor(repo_path, recorded, tip)
                && own_lane_subjects(repo_path, task, recorded, tip).is_ok_and(|subjects| {
                    // A target-sync merge can leave no authored subjects.
                    // Anchor advances still check target imports, first-parent
                    // continuity and the sibling lease boundary separately.
                    subjects.iter().all(|subject| {
                            message_references_task(subject, &task.id)
                                || (explicit_final_tip
                                    && !message_claims_other_task(subject, Some(&task.id)))
                    })
                })
        });
        if !own_task_branch && !own_active_lane {
            return false;
        }
        !others.iter().any(|other| {
            other.id != task.id
                && other.status != TaskStatus::Closed
                && other
                    .deliverables
                    .factory_branch_anchor
                    .as_deref()
                    .is_some_and(|anchor| {
                        !commit_ids_match(anchor, recorded)
                            && git_commit_is_ancestor(repo_path, recorded, anchor)
                            && git_commit_is_ancestor(repo_path, anchor, tip)
                    })
        })
    }


    pub fn advance_awaiting_merge_anchor(
        &self,
        task_store: &dyn cas_store::TaskStore,
        task: &Task,
        repo_path: &std::path::Path,
        parent_branch: &str,
        factory_branch_anchor: Option<&str>,
    ) -> cas_store::Result<()> {
        let Some(factory_branch_anchor) = factory_branch_anchor else {
            return Ok(());
        };
        let Some(factory_branch_anchor) = self.eligible_awaiting_merge_advance(
            task,
            repo_path,
            Some(factory_branch_anchor),
        ) else {
            return Ok(());
        };
        let factory_branch_anchor = factory_branch_anchor.as_str();
        let mut advanced = task.clone();
        let now = chrono::Utc::now();
        let Some(audit) = Self::apply_awaiting_merge_anchor_advance(
            &mut advanced,
            factory_branch_anchor,
            now,
            Some(repo_path),
            Some(parent_branch),
        )
        else {
            return Ok(());
        };
        record_parked_boundary(repo_path, &mut advanced, parent_branch, factory_branch_anchor)?;
        self.refresh_delivery_publication(task_store, &mut advanced, Some(repo_path));
        match task_store.update_if_current(&advanced, task) {
            Err(error) => {
                tracing::warn!(
                    task_id = %task.id,
                    error = %error,
                    "failed to advance parked task delivery anchor after close retry"
                );
                return Err(error);
            }
            Ok(persisted_at) => {
                let actor = self.get_agent_id().unwrap_or_else(|_| "unknown".into());
                let ci_state = match crate::factory_delivery_wake::advance_task(
                    &self.cas_root, &advanced, &actor, task.deliverables.factory_branch_anchor.as_deref(),
                ) {
                    Ok(state) => state,
                    Err(error) => {
                        tracing::error!(task_id=%task.id, %error, "advanced delivery completion wakes not refreshed");
                        None
                    }
                };
                let actor_name = self
                    .open_agent_store()
                    .ok()
                    .and_then(|store| store.get(&actor).ok())
                    .map(|agent| agent.name)
                    .unwrap_or_else(|| actor.clone());
                let occurrence =
                    super::super::supervisor_push::occurrence_from_updated_at(persisted_at);
                if let Err(error) = self.push_task_lifecycle_with_branch_tip(
                    &task.id,
                    &task.title,
                    TaskStatus::AwaitingMerge,
                    TaskStatus::AwaitingMerge,
                    &actor_name,
                    Some(&audit),
                    super::super::supervisor_push::LifecycleTransition::AwaitingMerge,
                    &occurrence,
                    advanced.deliverables.factory_branch_anchor.as_deref(),
                    ci_state,
                ) {
                    tracing::error!(
                        task_id = %task.id,
                        error = %error,
                        "supervisor lifecycle push failed after AwaitingMerge anchor advance (task remains updated; replay outbox)"
                    );
                }
            }
        }
        Ok(())
    }

    pub fn apply_awaiting_merge_anchor_advance(
        task: &mut Task,
        factory_branch_anchor: &str,
        now: chrono::DateTime<chrono::Utc>,
        repo_path: Option<&std::path::Path>,
        parent_branch: Option<&str>,
    ) -> Option<String> {
        if task.status != TaskStatus::AwaitingMerge
            || task.deliverables.factory_branch_anchor.as_deref()
                == Some(factory_branch_anchor)
        {
            return None;
        }

        if let (Some(repo_path), Some(parent_branch)) = (repo_path, parent_branch) {
            let integrated = if task.delivery_mode == cas_types::DeliveryMode::LocalMerge {
                git_commit_is_ancestor(repo_path, factory_branch_anchor, parent_branch)
            } else {
                commit_is_merged_into_parent(repo_path, factory_branch_anchor, parent_branch)
            };
            if integrated {
                return None;
            }
        }
        // Once the recorded task delivery has landed, a later mutable
        // factory-branch tip cannot become this task's new delivery boundary.
        if let (Some(repo_path), Some(parent_branch), Some(recorded_anchor)) = (
            repo_path,
            parent_branch,
            task.deliverables.factory_branch_anchor.as_deref(),
        ) && matches!(
            crate::prompt_revalidation::revalidate_merge_request(
                repo_path,
                recorded_anchor,
                parent_branch,
            ),
            crate::prompt_revalidation::MergeRequestDecision::AlreadyIntegrated { .. }
        ) {
            return None;
        }

        let previous_anchor = task
            .deliverables
            .factory_branch_anchor
            .as_deref()
            .unwrap_or("none")
            .to_string();
        task.deliverables.mint_or_append(factory_branch_anchor);
        task.deliverables.published_delivery = None;
        task.updated_at = now;
        let timestamp = now.format("%Y-%m-%d %H:%M");
        let audit = format!(
            "[{timestamp}] AwaitingMerge delivery anchor advanced from `{previous_anchor}` to `{factory_branch_anchor}`; this tip is the current merge-request boundary. The prior anchor remains in this audit history."
        );
        task.notes = if task.notes.is_empty() {
            audit.clone()
        } else {
            format!("{}\n\n{}", task.notes, audit)
        };
        Some(audit)
    }

    /// cas-a844: refresh `merge_conflicted` on an already-parked task when a
    /// retried close now shows a genuine conflict that wasn't flagged (or
    /// didn't exist) at first park. Deliberately does NOT touch `notes` —
    /// the audit note is written once, at park time; this only keeps the
    /// status-output flag truthful on later retries. No-op if the task
    /// isn't (or is no longer) `AwaitingMerge`, or is already flagged.
    pub(super) fn mark_awaiting_merge_conflicted(&self, task_store: &dyn cas_store::TaskStore, task_id: &str) {
        let Ok(mut task) = task_store.get(task_id) else {
            return;
        };
        if task.status != TaskStatus::AwaitingMerge || task.deliverables.merge_conflicted {
            return;
        }
        let expected = task.clone();
        task.deliverables.merge_conflicted = true;
        task.updated_at = chrono::Utc::now();
        if let Err(e) = task_store.update_if_current(&task, &expected) {
            tracing::warn!(
                task_id = %task_id,
                error = %e,
                "failed to refresh merge_conflicted flag on retried awaiting_merge close"
            );
        }
    }

    /// Reject direct `task update status=closed` while an immutable delivery
    /// transaction still owns the task's close lifecycle.
    ///
    /// This is deliberately read-only: direct update may recognize an already
    /// Delivered transaction only while the task retains that exact cycle's
    /// commit anchor. Reopen clears the anchor, so terminal evidence cannot
    /// authorize a later cycle. This guard must not advance, repair, or fail a
    /// transaction; those transitions belong to the delivery path.
    // gate[G-86 close-after-merge integrity]: Direct update status=closed guards (delivery state, merge predicate)
    // gate-audit[forward]: G-86 Typed direct-close guard; task-update callers emit the refusal code.
    pub(crate) fn guard_direct_update_close_delivery_state(
        &self,
        task: &Task,
    ) -> Result<(), TaskLifecycleGateError> {
        let Some((receipt, transaction)) =
            cas_store::get_latest_worker_delivery(&self.cas_root, &task.id).map_err(|error| {
                TaskLifecycleGateError::DeliveryState { message: format!(
                    "DELIVERY CLOSE CHECK FAILED: could not inspect the task's immutable delivery state: {error}"
                ) }
            })?
        else {
            return Ok(());
        };

        if transaction.state == cas_types::WorkerDeliveryState::Delivered {
            if task.deliverables.factory_branch_anchor.as_deref()
                == Some(receipt.commit_sha.as_str())
            {
                return Ok(());
            }
            return Err(TaskLifecycleGateError::DeliveryState {
                message: format!(
                    "DELIVERY CLOSE BLOCKED\n\nTask {} was reopened after immutable delivery transaction {} reached Delivered. The terminal receipt belongs to the prior proof cycle and cannot authorize this close.\n\nRemediation: complete the reopened work and submit a fresh immutable completion receipt for the new cycle.",
                    task.id, transaction.id
                ),
            });
        }

        let remediation = match transaction.state {
            cas_types::WorkerDeliveryState::AwaitingVerification => {
                "Record the exact-task delivery verdict through verification, then resume delivery through supervisor worktree_merge."
            }
            cas_types::WorkerDeliveryState::AwaitingMerge
            | cas_types::WorkerDeliveryState::MergeAuthorized
            | cas_types::WorkerDeliveryState::Merged
            | cas_types::WorkerDeliveryState::CloseReady => {
                "A registered supervisor must resume this immutable delivery with worktree_merge and its task_id."
            }
            cas_types::WorkerDeliveryState::VerificationFailed
            | cas_types::WorkerDeliveryState::ChangesRequested
            | cas_types::WorkerDeliveryState::Conflict
            | cas_types::WorkerDeliveryState::Stale
            | cas_types::WorkerDeliveryState::RepoMismatch
            | cas_types::WorkerDeliveryState::TipChanged => {
                "Correct the recorded delivery failure, produce fresh proof, and submit a new immutable completion receipt."
            }
            cas_types::WorkerDeliveryState::Delivered => unreachable!(),
        };
        Err(TaskLifecycleGateError::DeliveryState {
            message: format!(
                "DELIVERY CLOSE BLOCKED\n\nTask {} has immutable delivery transaction {} in state {}. Direct task update cannot advance or bypass the delivery state machine.\n\nRemediation: {}",
                task.id, transaction.id, transaction.state, remediation
            ),
        })
    }

    /// Apply the normal task-close merge predicate to direct
    /// `task update status=closed` without performing close's parking,
    /// lifecycle-push, event, anchor, or lease side effects.
    ///
    /// The update handler resolves a declared RepoContext once and passes it
    /// here for both this gate and the later task-owned pre-close hook.
    pub fn guard_direct_update_close_merge_state(
        &self,
        task_store: &dyn cas_store::TaskStore,
        task: &Task,
        declared_repo_context: Option<&super::super::super::repo_context::RepoContext>,
    ) -> Result<(), TaskLifecycleGateError> {
        self.guard_close_merge_state_with_review(task_store, task, declared_repo_context, None)
    }

    pub(super) fn guard_close_merge_state_with_review(
        &self,
        task_store: &dyn cas_store::TaskStore,
        task: &Task,
        declared_repo_context: Option<&super::super::super::repo_context::RepoContext>,
        authenticated_review: Option<&str>,
    ) -> Result<(), TaskLifecycleGateError> {
        if task.task_type == TaskType::Epic || !has_delivery_to_measure(task) {
            return Ok(());
        }

        let has_recorded_merge_evidence = task.worktree_id.is_some()
            || task.deliverables.factory_branch_anchor.is_some()
            || task.deliverables.parked_branch.is_some()
            || task
                .assignee
                .as_deref()
                .and_then(|assignee| resolve_system_b_worktree_path(&self.cas_root, assignee))
                .is_some();
        let factory_merge_enforcement =
            std::env::var_os("CAS_FACTORY_MODE").is_some() && has_recorded_merge_evidence;
        let parent_epic = task_store.get_parent_epic(&task.id).ok().flatten();
        let close_work_target = effective_close_work_target(task, parent_epic.as_ref());
        let inherited_repo_context = close_work_target
            .as_ref()
            .map(|target| {
                crate::tools::core::task::repo_context::resolve_repo_context(
                    &self.cas_root,
                    target,
                )
            })
            .transpose()
            .map_err(|message| TaskLifecycleGateError::UnmergedChildBranch { message })?;
        let declared_repo_context = inherited_repo_context
            .as_ref()
            .or(declared_repo_context);
        let resolved_repo = declared_repo_context
            .map(|context| Ok(context.repo_root.clone()))
            .unwrap_or_else(|| resolve_close_gate_repo_root(&self.cas_root));
        let close_repo_verified = resolved_repo.is_ok();
        let close_project_root = match resolved_repo {
            Ok(repo_root) => repo_root,
            Err(message) if factory_merge_enforcement => {
                return Err(TaskLifecycleGateError::UnmergedChildBranch { message });
            }
            Err(_) => self
                .cas_root
                .parent()
                .unwrap_or(&self.cas_root)
                .to_path_buf(),
        };

        let standalone_worker_repo = if close_repo_verified {
            None
        } else {
            self.resolve_worker_worktree_path(task, None).ok().flatten()
        };
        let standalone_target_repo = standalone_worker_repo
            .clone()
            .unwrap_or_else(|| close_project_root.clone());

        let worktree_store_parent_branch = task.worktree_id.as_deref().and_then(|wt_id| {
            self.open_worktree_store()
                .ok()
                .and_then(|store| store.get(wt_id).ok())
                .map(|wt| wt.parent_branch.clone())
        });
        let epic_parent_branch = parent_epic.as_ref().and_then(|parent| parent.branch.clone());
        let epic_work_target_branch = parent_epic.as_ref().and_then(|parent| {
            parent
                .deliverables
                .work_target
                .as_ref()
                .map(|target| target.target_branch.clone())
        });
        let parent_branch_resolution = if let Some(context) = declared_repo_context {
            Ok(context.target_branch.clone())
        } else if close_repo_verified {
            resolve_close_parent_branch(
                worktree_store_parent_branch,
                epic_parent_branch,
                epic_work_target_branch,
                &close_project_root,
            )
        } else {
            resolve_close_parent_branch(
                worktree_store_parent_branch,
                epic_parent_branch,
                epic_work_target_branch,
                &standalone_target_repo,
            )
        };
        let resolved_parent_branch = match parent_branch_resolution {
            Ok(branch) => branch,
            // Non-factory lightweight stores may intentionally have neither a
            // Git repository nor a task-owned worker checkout. Their close
            // path has no branch-sensitive worker gate to run, so preserve
            // the historical verification flow without inventing a ref.
            Err(_) if !close_repo_verified && standalone_worker_repo.is_none() => String::new(),
            Err(message) => return Err(TaskLifecycleGateError::UnmergedChildBranch { message }),
        };
        if !close_repo_verified && standalone_worker_repo.is_none() {
            return Ok(());
        }
        let req = TaskCloseRequest {
            no_delivery: None,
            stranded_branch_override: None,
            id: task.id.clone(),
            reason: None,
            supervisor_override: None,
            search_manifest: None,
            commit_receipt: None,
        };
        let review_window = authenticated_review.map(|reason| TaskCommitReceiptWindow {
            supervisor_override_reason: Some(reason.to_string()),
            not_before: task.created_at,
            task_floor: task.created_at,
            basis: "authenticated close preflight",
            identity: task_commit_identity(task, None),
        });
        match run_factory_branch_merge_gate_with_attribution(
            task,
            &req,
            &resolved_parent_branch,
            &close_project_root,
            TaskCommitAttribution { receipt: None, window: review_window.as_ref() },
        ) {
            MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_) => Ok(()),
            // Non-handoff rejections carry their own code from their producer.
            MergeStateGateOutcome::Reject(message) if !gate_preflight::is_merge_handoff(&message) => {
                Err(TaskLifecycleGateError::UnmergedChildBranch { message })
            }
            MergeStateGateOutcome::Reject(message)
            | MergeStateGateOutcome::HistoricalDeliveryRejection(message)
            | MergeStateGateOutcome::Unresolved(message) => {
                Err(TaskLifecycleGateError::UnmergedChildBranch { message: crate::gates::tag("G-55", message) })
            }
        }
    }
}
