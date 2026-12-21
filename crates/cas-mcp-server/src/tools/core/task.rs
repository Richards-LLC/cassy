pub mod audit;
pub(crate) mod integration_batch;
pub use integration_batch::tag_ships_delivery;
pub mod block_hold;
pub mod close_refusal;
pub mod repair_class;
mod dependencies;
pub mod lifecycle;
pub mod notes;
pub use notes::compact_task_notes;
pub use notes::{supervisor_decisions};
pub use notes::{note_notification_ids};
pub mod proposals;
mod query;
pub mod rebind;
mod recover_delivery;
pub mod repo_context;
pub mod retired_trains;
pub mod repeat_review;
pub mod source_claim;
mod update;

/// Caller text appended to the task timeline cannot forge the marker lines
/// emitted by artifact publication or server-attested proposal sync.
/// Each message ends with the `[G-19]` code token (static text, so the token is
/// literal rather than appended by `crate::gates::tag`).
// gate[G-19 park integrity]: Caller note-marker injection rejection
pub(crate) fn caller_note_marker_rejection(text: &str) -> Option<&'static str> {
    if crate::cloud::syncer::contains_proposal_provenance_marker(text) {
        Some("Task notes cannot contain the proposal provenance markers; Cassy renders that block itself from the server-attested proposal (cas-3556).\n\n[G-19]")
    } else if crate::artifacts::proof::contains_proof_marker(text) {
        Some("Task notes cannot contain ARTIFACT_PROOF: markers; artifact action=publish writes verified proof references.\n\n[G-19]")
    } else if text.lines().any(|line| line.starts_with("QA_PASS_PROOF:") || line.starts_with("QA_EVIDENCE_PROOF:") || line.starts_with("QA_BATCH_RECEIPT_PROOF:") || line.starts_with("RELEASE_VERDICT_PROOF:")) {
        Some("Task notes cannot contain QA proof markers; Cassy records QA verdicts and published evidence itself.\n\n[G-19]")
    } else if text.lines().any(|line| line.starts_with(crate::fast_lane::PROOF)) {
        Some("Task notes cannot contain FAST_LANE_PROOF: markers; Cassy records fast-lane merges, reruns, reverts and follow-ups itself.\n\n[G-19]")
    } else if text.lines().any(|line| line.starts_with("COMPACTED_BLOCKS:")) {
        Some("Task notes cannot contain compaction control lines; use task note_type=compact_notes.\n\n[G-19]")
    } else {
        None
    }
}

/// Return the canonical identity of the project represented by a Cassy root.
pub(crate) fn current_project_id(cas_root: &std::path::Path) -> Option<String> {
    crate::cloud::resolve_canonical_id(cas_root)
}

pub(crate) fn task_belongs_to_project(task: &cas_types::Task, project_id: Option<&str>) -> bool {
    project_id.is_some_and(|project_id| task.origin_project.as_deref() == Some(project_id))
}

/// cas-3556: an accepted cross-project proposal belongs to the project that
/// accepted it, while `origin_project` keeps naming the proposer. Only the
/// local acceptance record, written by the accept path and the sync pull of a
/// server-attested proposal, says so; free-text notes never do.
pub(crate) fn task_accepted_into_project(
    task: &cas_types::Task,
    cas_root: &std::path::Path,
    project_id: Option<&str>,
) -> bool {
    let Some(project) = project_id.and_then(crate::cloud::canonical_project_id) else {
        return false;
    };
    cas_store::accepted_proposal_target(cas_root, &task.id)
        .ok()
        .flatten()
        .and_then(|target| crate::cloud::canonical_project_id(&target))
        .is_some_and(|target| target == project)
}

/// Whether `task` is this project's own work for an ownership check such as
/// the QA batch: its origin is this project, or it is a proposal accepted here.
pub fn task_owned_by_project(
    task: &cas_types::Task,
    cas_root: &std::path::Path,
    project_id: Option<&str>,
) -> bool {
    task_belongs_to_project(task, project_id) || task_accepted_into_project(task, cas_root, project_id)
}

/// The current project as board reads see it (cas-11ba): its identity plus
/// the tasks accepted into it from cross-project proposals, loaded once per
/// read so a listing needs no per-task query.
pub struct ProjectScope {
    project_id: Option<String>,
    accepted: std::collections::HashSet<String>,
}

impl ProjectScope {
    pub fn current(cas_root: &std::path::Path) -> Self {
        let project_id = current_project_id(cas_root);
        let project = project_id.as_deref().and_then(crate::cloud::canonical_project_id);
        let accepted = match project {
            Some(project) => cas_store::accepted_proposal_targets(cas_root)
                .unwrap_or_default()
                .into_iter()
                .filter(|(_, target)| {
                    crate::cloud::canonical_project_id(target).is_some_and(|target| target == project)
                })
                .map(|(task_id, _)| task_id)
                .collect(),
            None => Default::default(),
        };
        Self { project_id, accepted }
    }

    pub(crate) fn project_id(&self) -> Option<&str> {
        self.project_id.as_deref()
    }

    /// Task board reads retain legacy rows that have no origin attribution.
    /// Rows with an origin are local when that origin matches the current
    /// project, or when the task is a proposal accepted into it.
    pub fn shows(&self, task: &cas_types::Task) -> bool {
        task.origin_project.is_none()
            || task_belongs_to_project(task, self.project_id.as_deref())
            || self.accepted.contains(&task.id)
    }
}

pub fn list_ready_tasks(
    cas_root: &std::path::Path,
    store: &dyn cas_store::TaskStore,
) -> cas_store::Result<(Vec<cas_types::Task>, Vec<(cas_types::Task, String)>)> {
    let mut tasks = store.list_ready()?;
    tasks.retain(|task| {
        !crate::factory_delivery_wake::ready_delivery_contained(cas_root, store, task)
            && crate::pending_delivery::pending_branch(cas_root, store, task).is_none()
    });
    let mut unstaffable = crate::pinned_lane::unstaffable(cas_root, store, &tasks);
    let (staffable, pinned): (Vec<_>, Vec<_>) =
        tasks.into_iter().partition(|task| !unstaffable.contains_key(&task.id));
    let pinned = pinned
        .into_iter()
        .filter_map(|task| {
            let why = unstaffable.remove(&task.id)?;
            Some((task, why))
        })
        .collect();
    Ok((staffable, pinned))
}

/// Unassigned work a worker of this project could start now (cas-2f10):
/// [`list_ready_tasks`]'s staffable tasks that [`ProjectScope`] shows, less
/// epics, gates and work awaiting a decision, as the idle-factory wake gates it.
pub fn has_staffable_ready_work(cas_root: &std::path::Path) -> bool {
    let Ok(store) = crate::store::open_task_store(cas_root) else { return false };
    let scope = ProjectScope::current(cas_root);
    list_ready_tasks(cas_root, store.as_ref()).is_ok_and(|(tasks, _)| {
        tasks.iter().any(|task| {
            task.assignee.is_none()
                && !matches!(task.task_type, cas_types::TaskType::Epic | cas_types::TaskType::Gate)
                && scope.shows(task)
                && !cas_delivery::decision_wait::awaits_decision(
                    task,
                    store.get_parent_epic(&task.id).ok().flatten().as_ref(),
                )
        })
    })
}

/// Resolve one task assignee/caller token to the registered agent it names.
///
/// Task rows historically stored display names, while newer assignment paths
/// can store the opaque agent id. `AgentStore::get` only accepts the latter, so
/// lifecycle code must resolve both forms through the registry before making
/// an ownership decision.
pub fn resolve_agent_identity(
    agent_store: &dyn cas_store::AgentStore,
    token: &str,
) -> Option<cas_types::Agent> {
    let token = token.trim();
    if token.is_empty() {
        return None;
    }
    let agents = agent_store.list(None).ok()?;
    agents
        .iter()
        .find(|agent| agent.id.eq_ignore_ascii_case(token))
        .or_else(|| {
            agents
                .iter()
                .find(|agent| agent.name.eq_ignore_ascii_case(token))
        })
        .cloned()
}

/// Whether a task's assignee belongs to the supplied registered caller.
///
/// Both sides are resolved to canonical agent ids. The raw-token fallback
/// preserves legacy behavior when the registry is temporarily unavailable,
/// while still accepting either the caller's id or display name.
pub fn task_assignee_matches_agent(
    agent_store: &dyn cas_store::AgentStore,
    assignee: Option<&str>,
    caller: &cas_types::Agent,
) -> bool {
    let Some(assignee) = assignee.map(str::trim).filter(|value| !value.is_empty()) else {
        return false;
    };
    let assigned = resolve_agent_identity(agent_store, assignee);
    let caller_identity = resolve_agent_identity(agent_store, &caller.id)
        .or_else(|| resolve_agent_identity(agent_store, &caller.name));
    match (assigned, caller_identity) {
        (Some(assigned), Some(caller)) => assigned.id.eq_ignore_ascii_case(&caller.id),
        _ => {
            assignee.eq_ignore_ascii_case(caller.id.trim())
                || assignee.eq_ignore_ascii_case(caller.name.trim())
        }
    }
}

/// Render a registered agent token with both the display name and canonical id
/// so ownership errors are actionable regardless of which form was supplied.
pub(crate) fn agent_identity_label(agent_store: &dyn cas_store::AgentStore, token: &str) -> String {
    resolve_agent_identity(agent_store, token)
        .map(|agent| format!("{} ({})", agent.name, agent.id))
        .unwrap_or_else(|| token.trim().to_string())
}

pub(crate) fn foreign_tasks_hidden_footer(hidden: usize) -> Option<String> {
    (hidden > 0)
        .then(|| format!("{hidden} foreign-origin tasks hidden (include_foreign=true to show)"))
}

#[cfg(test)]
mod origin_project_tests {
    use super::task_belongs_to_project;
    use cas_types::Task;

    #[test]
    fn ownership_filter_accepts_only_exact_current_project() {
        let mut local = Task::new("local".to_string(), "Local".to_string());
        local.origin_project = Some("acme/accounting".to_string());
        assert!(task_belongs_to_project(&local, Some("acme/accounting")));

        local.origin_project = Some("acme/other".to_string());
        assert!(!task_belongs_to_project(&local, Some("acme/accounting")));

        local.origin_project = None;
        assert!(!task_belongs_to_project(&local, Some("acme/accounting")));
        assert!(!task_belongs_to_project(&local, None));
    }
}

#[cfg(test)]
mod assignee_identity_tests {
    use super::{agent_identity_label, task_assignee_matches_agent};
    use cas_store::{AgentStore, SqliteAgentStore};
    use cas_types::{Agent, AgentRole};
    use tempfile::TempDir;

    fn registered_agents() -> (TempDir, SqliteAgentStore, Agent, Agent) {
        let temp = TempDir::new().expect("temp dir");
        let store = SqliteAgentStore::open(temp.path()).expect("agent store");
        store.init().expect("agent store schema");

        let caller = Agent::new_with_role(
            "caller-uuid".to_string(),
            "caller-name".to_string(),
            AgentRole::Worker,
        );
        let other = Agent::new_with_role(
            "other-uuid".to_string(),
            "other-name".to_string(),
            AgentRole::Worker,
        );
        store.register(&caller).expect("register caller");
        store.register(&other).expect("register other");
        (temp, store, caller, other)
    }

    #[test]
    fn uuid_assignee_matches_caller_name() {
        let (_temp, store, caller, _other) = registered_agents();

        assert!(task_assignee_matches_agent(
            &store,
            Some(caller.id.as_str()),
            &caller,
        ));
    }

    #[test]
    fn name_assignee_matches_caller_uuid() {
        let (_temp, store, caller, _other) = registered_agents();

        assert!(task_assignee_matches_agent(
            &store,
            Some(caller.name.as_str()),
            &caller,
        ));
    }

    #[test]
    fn different_agent_does_not_match_and_labels_both_forms() {
        let (_temp, store, caller, other) = registered_agents();

        assert!(!task_assignee_matches_agent(
            &store,
            Some(other.id.as_str()),
            &caller,
        ));
        assert_eq!(
            agent_identity_label(&store, &other.id),
            "other-name (other-uuid)"
        );
        assert_eq!(
            agent_identity_label(&store, &caller.name),
            "caller-name (caller-uuid)"
        );
    }
}

/// Gate a lifecycle action on task ownership.
///
/// Returns `Ok(Some(project_id))` when the row carries **no** origin at all and
/// the caller should adopt it into the current project before proceeding; the
/// caller owns that write so the repair is durable (see `cas_task_start`).
///
/// cas-a0d2 / GH #690: refusing an unattributed row here contradicted
/// [`ProjectScope::shows`], which lists exactly those rows as this
/// project's work. A task created by any client that does not stamp
/// `origin_project` — an older `cas serve` still running after an upgrade, a
/// pre-m241 database, a hand-inserted row — therefore appeared on the board,
/// on `task ready`, and in `task show`, but could never be started or claimed,
/// and no MCP-exposed field let a worker fix it. An unattributed row cannot be
/// owned by anyone else, so the current project adopts it instead. Rows naming
/// a *different* project are still refused.
pub(crate) fn ensure_task_origin(
    task: &cas_types::Task,
    cas_root: &std::path::Path,
    action: &str,
) -> Result<Option<String>, rmcp::ErrorData> {
    let project_id = current_project_id(cas_root);
    if task_owned_by_project(task, cas_root, project_id.as_deref()) {
        return Ok(None);
    }

    if task.origin_project.is_none() {
        // Adopt when this project has an identity to stamp; when it has none
        // either, there is still no competing owner to protect, so proceed
        // without a write rather than wedging local work.
        return Ok(project_id);
    }

    let origin = task
        .origin_project
        .as_deref()
        .unwrap_or("unassigned legacy row");
    let current = project_id
        .as_deref()
        .unwrap_or("unresolved current project");
    // gate[G-03 start]: Origin project mismatch
    Err(rmcp::ErrorData {
        code: rmcp::model::ErrorCode::INVALID_PARAMS,
        message: std::borrow::Cow::from(crate::gates::tag("G-03", format!(
            "Cannot {action} task {}: origin project `{origin}` does not match current project `{current}`. This row is owned by another project; use an authorized supervisor `task action=update id={} origin_project=<canonical id>` to reassign it explicitly.",
            task.id, task.id
        ))),
        data: None,
    })
}

/// Return the ids of open local `blocks` dependencies for a task.
pub fn open_blocker_ids(
    task_store: &dyn cas_store::TaskStore,
    task_id: &str,
) -> Result<Vec<String>, rmcp::ErrorData> {
    let mut blocker_ids = task_store
        .get_blockers(task_id)
        .map_err(|error| rmcp::ErrorData {
            code: rmcp::model::ErrorCode::INTERNAL_ERROR,
            message: std::borrow::Cow::from(format!(
                "Failed to check blocking dependencies for task {task_id}: {error}"
            )),
            data: None,
        })?
        .into_iter()
        .map(|task| task.id)
        .collect::<Vec<_>>();

    blocker_ids.sort();
    blocker_ids.dedup();
    Ok(blocker_ids)
}

/// Reject lifecycle actions while a task still has open `blocks` dependencies.
///
/// `TaskStore::get_blockers` deliberately filters to `dep_type = 'blocks'`, so
/// parent-child, requires-start, related, discovered-from, and extracted-from
/// edges never enter this gate. Keep this shared with manual `claim`, whose
/// lease acquisition still remains hard-blocked by a `blocks` edge.
pub(crate) fn ensure_no_open_blockers(
    task_store: &dyn cas_store::TaskStore,
    task_id: &str,
    action: &str,
) -> Result<(), rmcp::ErrorData> {
    let blocker_ids = open_blocker_ids(task_store, task_id)?;
    if blocker_ids.is_empty() {
        return Ok(());
    }

    Err(rmcp::ErrorData {
        code: rmcp::model::ErrorCode::INVALID_PARAMS,
        message: std::borrow::Cow::from(format!(
            "Cannot {action} task {task_id}: blocking dependencies are still open: {}. \
             Close those blocker tasks first, or remove an incorrect `blocks` dependency \
             with `task action=dep_remove id={task_id} to_id=<blocker-id> dep_type=blocks`.",
            blocker_ids.join(", ")
        )),
        data: None,
    })
}

/// Return the ids of unresolved explicit `requires_start` dependencies.
pub(crate) fn open_start_gate_ids(
    task_store: &dyn cas_store::TaskStore,
    task_id: &str,
) -> Result<Vec<String>, rmcp::ErrorData> {
    let dependencies = task_store
        .get_dependencies(task_id)
        .map_err(|error| rmcp::ErrorData {
            code: rmcp::model::ErrorCode::INTERNAL_ERROR,
            message: std::borrow::Cow::from(format!(
                "Failed to check explicit start gates for task {task_id}: {error}"
            )),
            data: None,
        })?;
    let mut gate_ids = Vec::new();
    for dependency in dependencies {
        if dependency.dep_type != cas_types::DependencyType::RequiresStart {
            continue;
        }
        let prerequisite = task_store
            .get(&dependency.to_id)
            .map_err(|error| rmcp::ErrorData {
                code: rmcp::model::ErrorCode::INTERNAL_ERROR,
                message: std::borrow::Cow::from(format!(
                    "Failed to check explicit start gate {} for task {task_id}: {error}",
                    dependency.to_id
                )),
                data: None,
            })?;
        if !prerequisite.is_terminal() {
            gate_ids.push(prerequisite.id);
        }
    }
    gate_ids.sort();
    gate_ids.dedup();
    Ok(gate_ids)
}

/// Reject `start` while an explicit `requires_start` prerequisite is open.
pub(crate) fn ensure_no_start_gates(
    task_store: &dyn cas_store::TaskStore,
    task_id: &str,
) -> Result<(), rmcp::ErrorData> {
    let gate_ids = open_start_gate_ids(task_store, task_id)?;
    if gate_ids.is_empty() {
        return Ok(());
    }

    // gate[G-01 start]: Explicit requires_start prerequisite still open
    Err(rmcp::ErrorData {
        code: rmcp::model::ErrorCode::INVALID_PARAMS,
        message: std::borrow::Cow::from(crate::gates::tag("G-01", format!(
            "Cannot start task {task_id}: explicit requires_start dependencies are still open: {}. Close those prerequisite tasks first, or remove an incorrect `requires_start` dependency with `task action=dep_remove id={task_id} to_id=<prerequisite-id> dep_type=requires_start`.",
            gate_ids.join(", ")
        ))),
        data: None,
    })
}

pub(crate) fn ensure_no_external_blockers(
    cas_root: &std::path::Path,
    task_id: &str,
    action: &str,
) -> Result<(), rmcp::ErrorData> {
    let blockers = cas_store::ExternalTaskDependencyStore::open(cas_root)
        .and_then(|store| store.list_blocking_for_task(task_id))
        .map_err(|error| rmcp::ErrorData {
            code: rmcp::model::ErrorCode::INTERNAL_ERROR,
            message: std::borrow::Cow::from(format!(
                "Failed to check external blocking dependencies for task {task_id}: {error}"
            )),
            data: None,
        })?;
    if blockers.is_empty() {
        return Ok(());
    }
    let rendered = blockers
        .iter()
        .map(|blocker| {
            format!(
                "{} ({}, proposal {})",
                blocker.target_task_id, blocker.resolution_state, blocker.proposal_id
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    // gate[G-02 start]: External cross-project blocking dependency
    Err(rmcp::ErrorData {
        code: rmcp::model::ErrorCode::INVALID_PARAMS,
        message: std::borrow::Cow::from(crate::gates::tag("G-02", format!(
            "Cannot {action} task {task_id}: cross-project blockers are unresolved: {rendered}. Reconcile after the target closes; a rejected handoff remains blocking until an operator removes or replaces it."
        ))),
        data: None,
    })
}
