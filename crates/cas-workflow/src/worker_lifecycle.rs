use std::fs::File;
use std::path::{Path, PathBuf};

use cas_types::{Agent, AgentRole, Task, TaskStatus, TaskType};

/// Application bindings for worker and supervisor workflows.
pub use crate::host::Application;

pub trait WorkerHooks {
    fn try_shutdown_guard(&self, root: &Path, worker: &str) -> Result<Option<File>, String>;
    fn transcript_path(&self, root: &Path, worker: &Agent) -> Option<PathBuf>;
    fn worker_cli(&self, worker: &Agent) -> cas_mux::SupervisorCli;
    fn input_tokens(&self, root: &Path, worker: &Agent, path: &Path) -> Option<u64>;
    fn relaunch_spec(&self, worker: &Agent) -> Result<cas_mux::WorkerSpec, cas_factory::RoutingError>;
}

pub const INPUT_LIMIT: u64 = 200_000;
const TASK_BINDING: &str = "worker_task_id";
pub const CHECKPOINT_REQUEST: &str = "worker_checkpoint_requested_at";
/// The checkpoint's queue row carries no origin; the turn ledger names its wake
/// by this fixed text in the durable row.
pub const CHECKPOINT_NUDGE: &str = "latest-call input tokens (worker limit";
/// A checkpoint whose recycle never came must not hold the worker's close forever.
pub const CHECKPOINT_HOLD_MINUTES: i64 = 30;

/// Cassy asked this worker to checkpoint recently. Its close would park partial
/// work as `awaiting_merge`; the recycle keeps the task `in_progress` instead.
pub fn checkpoint_in_flight(worker: &Agent) -> bool {
    worker
        .metadata
        .get(CHECKPOINT_REQUEST)
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
        .is_some_and(|requested| {
            chrono::Utc::now().signed_duration_since(requested)
                < chrono::Duration::minutes(CHECKPOINT_HOLD_MINUTES)
        })
}

pub fn ensure_assignment(
    tasks: &dyn cas_store::TaskStore,
    worker: &Agent,
    task: &Task,
) -> Result<(), String> {
    if worker.role != AgentRole::Worker {
        return Ok(());
    }
    crate::task_assignment::ensure_worker_staffing(task)?;
    let task_id = task.id.as_str();
    if task.labels.iter().any(|label| label == cas_store::FIXY_DRAFT_HOLD) {
        return Err(format!(
            "Task {task_id} is held as a Fixy Draft and is neither ready nor startable; \
             move its Fixy item out of Draft and run `cas fixy sync` to lift the hold"
        ));
    }
    let previous = worker
        .metadata
        .get(TASK_BINDING)
        .filter(|id| id.as_str() != task_id)
        .cloned();
    let previous = match previous {
        Some(id) => Some(id),
        None => tasks
            .list(None)
            .map_err(|error| error.to_string())?
            .into_iter()
            .find(|task| {
                task.id != task_id
                    && !matches!(task.task_type, TaskType::Epic | TaskType::Gate)
                    && owns(worker, task)
            })
            .map(|task| task.id),
    };
    if let Some(previous) = previous {
        return Err(format!(
            "Worker {} belongs to task {previous}; spawn a fresh worker for {task_id}",
            worker.name
        ));
    }
    if worker.metadata.contains_key("worker_retired_task") {
        return Err(format!(
            "Worker {} is retired; spawn a fresh worker for {task_id}",
            worker.name
        ));
    }
    Ok(())
}

/// Whether `task` is this worker's assignment. A start binds the worker to its
/// task, so a bound worker owns that task alone. Assignees are display names a
/// later worker can reuse: a name match on a task that had already ended when
/// this worker registered belongs to an earlier worker with that name (cas-fe39).
/// A terminal row without `closed_at` could have ended any time after it was
/// created, and a note moves `updated_at`, so only creation after registration
/// proves it ended in this worker's lifetime.
fn owns(worker: &Agent, task: &Task) -> bool {
    if let Some(bound) = worker.metadata.get(TASK_BINDING) {
        return bound == &task.id;
    }
    task.assignee
        .as_deref()
        .is_some_and(|a| a == worker.name || a == worker.id)
        && !(task.is_terminal() && task.closed_at.unwrap_or(task.created_at) < worker.registered_at)
}

pub fn bind_task(root: &Path, worker_id: &str, task_id: &str) -> crate::Result<()> {
    let agents = crate::store::open_agent_store(root)?;
    let mut worker = agents.get(worker_id)?;
    if worker.role == AgentRole::Worker {
        let read = worker.clone();
        worker.metadata.insert(TASK_BINDING.into(), task_id.into());
        agents.update_if_current(&read, &worker)?;
    }
    Ok(())
}

pub fn retire_after_delivery(root: &Path, task_id: &str) -> crate::Result<()> {
    let tasks = crate::store::open_task_store(root)?;
    let task = tasks.get(task_id)?;
    if !task.is_terminal() {
        return Ok(());
    }
    let agents = crate::store::open_agent_store(root)?;
    for worker in agents
        .list(None)?
        .into_iter()
        .filter(|agent| agent.role == AgentRole::Worker && agent.is_alive() && owns(agent, &task))
    {
        retire(root, &worker, &task)?;
    }
    Ok(())
}

fn lifecycle_pending(root: &Path, worker: &Agent) -> crate::Result<bool> {
    let queue = crate::store::open_spawn_queue_store(root)?;
    Ok(
        queue.has_pending_spawn(&worker.name, worker.factory_session.as_deref())?
            || queue.peek(1000)?.iter().any(|request| {
                request.action == cas_store::SpawnAction::Shutdown
                    && request.factory_session.as_deref() == worker.factory_session.as_deref()
                    && (request.worker_names.contains(&worker.name)
                        || request.worker_names.is_empty())
            }),
    )
}

fn retire(root: &Path, worker: &Agent, task: &Task) -> crate::Result<()> {
    let Some(session) = worker.factory_session.as_deref() else {
        return Ok(());
    };
    let _lock = crate::worker_task_queue::worker_lock(root, worker, "lifecycle")
        .map_err(|e| crate::error::CasError::Other(e.to_string()))?;
    let agents = crate::store::open_agent_store(root)?;
    let mut current = agents.get(&worker.id)?;
    let read = current.clone();
    if current.metadata.contains_key("worker_retirement_request") {
        return Ok(());
    }
    if !current.metadata.contains_key("worker_retired_task") {
        current.metadata.insert("worker_retired_task".into(), task.id.clone());
        agents.update_if_current(&read, &current)?;
    }
    let Some(_close_guard) = Application.try_shutdown_guard(root, &worker.id)
        .map_err(crate::error::CasError::Other)? else { return Ok(()) };
    let queue = crate::store::open_spawn_queue_store(root)?;
    let pending = queue.peek(1000)?.into_iter().find(|request| {
        request.action == cas_store::SpawnAction::Shutdown
            && request.factory_session.as_deref() == Some(session)
            && (request.worker_names.contains(&worker.name) || request.worker_names.is_empty())
    });
    let request_id = if let Some(request) = pending {
        request.id
    } else {
        let id = queue.enqueue_shutdown(
            None,
            std::slice::from_ref(&worker.name),
            false,
            Some(session),
        )?;
        let _ = cas_factory::notify_daemon(root);
        id
    };
    current.metadata.insert("worker_retirement_request".into(), request_id.to_string());
    agents.update_if_current(&read, &current)?;
    Ok(())
}

pub fn reconcile(root: &Path, session: &str) -> crate::Result<()> {
    let agents = crate::store::open_agent_store(root)?;
    let workers: Vec<_> = agents
        .list(None)?
        .into_iter()
        .filter(|agent| {
            agent.role == AgentRole::Worker
                && agent.factory_session.as_deref() == Some(session)
                && agent.is_alive()
        })
        .collect();
    if workers.is_empty() {
        return Ok(());
    }
    let store = crate::store::open_task_store_cached(root)?;
    let mut owners: Vec<&str> = workers.iter().flat_map(|w| [w.name.as_str(), w.id.as_str()]).collect();
    owners.sort_unstable();
    owners.dedup();
    let mut ids = store.ids_by_assignees_and_statuses(
        &owners,
        &[TaskStatus::Closed, TaskStatus::Cancelled, TaskStatus::InProgress, TaskStatus::Blocked],
    )?;
    ids.extend(workers.iter().filter_map(|w| w.metadata.get(TASK_BINDING).cloned()));
    let mut seen = std::collections::HashSet::new();
    ids.retain(|id| seen.insert(id.clone()));
    let mut tasks = Vec::with_capacity(ids.len());
    for id in ids {
        match store.get(&id) {
            Ok(task) => tasks.push(task),
            Err(cas_store::StoreError::TaskNotFound(_) | cas_store::StoreError::NotFound(_)) => {}
            Err(error) => return Err(error.into()),
        }
    }
    tasks.sort_by(|a, b| a.priority.cmp(&b.priority).then(b.created_at.cmp(&a.created_at)));
    for worker in workers {
        let assigned: Vec<_> = tasks
            .iter()
            .filter(|task| {
                !matches!(task.task_type, TaskType::Epic | TaskType::Gate) && owns(&worker, task)
            })
            .collect();
        if let Some(task) = assigned.iter().find(|task| task.is_terminal()) {
            retire(root, &worker, task)?;
            continue;
        }
        let path = Application.transcript_path(root, &worker);
        if let Some(task) = assigned
            .iter()
            .find(|task| matches!(task.status, TaskStatus::InProgress | TaskStatus::Blocked))
        {
            reconcile_context(root, &worker, task, path.as_deref())?;
        }
    }
    Ok(())
}

pub fn reconcile_context(
    root: &Path,
    worker: &Agent,
    task: &Task,
    transcript: Option<&Path>,
) -> crate::Result<()> {
    let cli = Application.worker_cli(worker);
    if !matches!(
        cli,
        cas_mux::SupervisorCli::Claude | cas_mux::SupervisorCli::Codex
    ) {
        return Ok(());
    }
    let Some(input_tokens) = transcript.and_then(|path| Application.input_tokens(root, worker, path)) else {
        return Ok(());
    };
    if input_tokens < INPUT_LIMIT {
        return Ok(());
    }
    let Some(session) = worker.factory_session.as_deref() else {
        return Ok(());
    };
    let _lock = crate::worker_task_queue::worker_lock(root, worker, "lifecycle")
        .map_err(|e| crate::error::CasError::Other(e.to_string()))?;
    if lifecycle_pending(root, worker)? {
        return Ok(());
    }
    let config = crate::config::Config::load(root)?;
    let artifacts =
        crate::config::resolved_factory_artifacts_root(config.factory().artifacts_root.as_deref());
    let handoffs = crate::config::factory_task_artifact_dirs(root, &artifacts, &task.id)
        .map(|dir| dir.join("HANDOFF.md"));
    let agents = crate::store::open_agent_store(root)?;
    let mut current = agents.get(&worker.id)?;
    let requested = current
        .metadata
        .get(CHECKPOINT_REQUEST)
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok());
    if let Some(requested) = requested {
        let checkpointed = handoffs.iter().any(|path| {
            std::fs::metadata(path)
                .ok()
                .filter(|metadata| metadata.len() > 0)
                .and_then(|metadata| metadata.modified().ok())
                .is_some_and(|modified| {
                    chrono::DateTime::<chrono::Utc>::from(modified) >= requested
                })
        });
        let clean = worker.metadata.get("clone_path").is_some_and(|path| {
            crate::bounded_process::Command::new("git")
                .current_dir(path)
                .args(["status", "--porcelain"])
                .output()
                .is_ok_and(|output| output.status.success() && output.stdout.is_empty())
        });
        if checkpointed && clean {
            // A pending close or a live detached run refuses the recycle, and
            // every refusal used to queue the next request from here. Hold
            // until that owner finishes, then queue once.
            let Some(_close_guard) = Application.try_shutdown_guard(root, &worker.id)
                .map_err(crate::error::CasError::Other)? else { return Ok(()) };
            if crate::factory_worker_runs::snapshot(root, &worker.name, None, chrono::Utc::now())
                .is_ok_and(|runs| runs.running)
            {
                return Ok(());
            }
            let spec = Application.relaunch_spec(worker)
                .map_err(|error| crate::error::CasError::Other(error.to_string()))?;
            let recipe = serde_json::to_string(&spec)?;
            crate::store::open_spawn_queue_store(root)?.enqueue_recycle(
                &worker.name,
                Some(&recipe),
                Some(session),
            )?;
            let _ = cas_factory::notify_daemon(root);
        }
        return Ok(());
    }
    let prefix = cli.backend().capabilities().tool_prefix;
    let prompt = format!(
        "Cassy measured {} {CHECKPOINT_NUDGE} {INPUT_LIMIT}). Checkpoint task {} now: commit your work, push unless local_merge, write the current state and next steps to {}, then send {prefix}coordination action=message target=supervisor kind=respawn task_id={} summary=Checkpoint message=<return-contract>. Do not close or park the task. End the turn. Cassy will restart this worker on the same task after the checkpoint; your worktree stays intact.",
        input_tokens,
        task.id,
        handoffs[0].display(),
        task.id,
    );
    crate::store::open_prompt_queue_store(root)?.enqueue_urgent(
        "director",
        &worker.name,
        &prompt,
        Some(session),
        Some("Worker context checkpoint"),
        Some(cas_store::NotificationPriority::High),
        true,
    )?;
    current
        .metadata
        .insert(CHECKPOINT_REQUEST.into(), chrono::Utc::now().to_rfc3339());
    agents.update(&current)?;
    let _ = cas_factory::notify_daemon(root);
    Ok(())
}
