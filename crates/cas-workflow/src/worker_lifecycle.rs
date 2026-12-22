use std::fs::File;
use std::path::{Path, PathBuf};

use cas_types::{Agent, AgentRole, Task, TaskStatus, TaskType};

/// Application bindings for worker and supervisor workflows.
pub use crate::host::Application;

pub trait WorkerHooks {
    fn try_shutdown_guard(&self, root: &Path, worker: &str) -> Result<Option<File>, String>;
    fn transcript_path(&self, root: &Path, worker: &Agent) -> Option<PathBuf>;
    fn worker_cli(&self, worker: &Agent) -> cas_mux::SupervisorCli;
    /// The worker's latest-call occupancy and, when the harness reports it,
    /// its model window (the same accounting as the worker's MCP notice).
    fn context_usage(
        &self,
        root: &Path,
        worker: &Agent,
        path: &Path,
    ) -> Option<crate::supervisor_auto_clear::ContextOccupancy>;
    fn relaunch_spec(&self, worker: &Agent) -> Result<cas_mux::WorkerSpec, cas_factory::RoutingError>;
}

/// cas-f030: the checkpoint limit when the harness reports no model window.
/// With a window, the limit is `factory.context_recycle_threshold_percent` of it.
pub const UNKNOWN_WINDOW_LIMIT: u64 = 200_000;
/// cas-36ded6aa: Claude reports a 1M window but compacts inside the one its
/// launch pins, so a percent of the reported window was never reached.
const CLAUDE_CHECKPOINT_CEILING: u64 = cas_pty::CLAUDE_AUTOCOMPACT_WINDOW * 80 / 100;
const TASK_BINDING: &str = "worker_task_id";
pub const CHECKPOINT_REQUEST: &str = "worker_checkpoint_requested_at";
/// The turn ledger names the checkpoint's wake by this fixed text in the
/// durable row; rows written before cas-f030 carry no origin.
pub const CHECKPOINT_NUDGE: &str = "latest-call input tokens (worker limit";
/// cas-f030: after a checkpoint, the restarted worker on the same task is not
/// asked again until its context grows this share of the limit past the
/// context it restarted with. A restart that lands near the limit was a loss;
/// repeating it every 10 to 60 minutes cost 25% of all input.
const REARM_MARGIN_PERCENT: u64 = 50;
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

fn owns(worker: &Agent, task: &Task) -> bool {
    if let Some(bound) = worker.metadata.get(TASK_BINDING) {
        return bound == &task.id;
    }
    let ended_before_registration =
        task.is_terminal() && task.closed_at.unwrap_or(task.created_at) < worker.registered_at;
    cas_types::task_assignee_matches(task.assignee.as_deref(), &worker.id, &worker.name)
        && !ended_before_registration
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
    let launch = serde_json::json!({
        "name": worker.name,
        "process_group_id": null,
        "harness_session_id": worker.id,
    });
    let request_id = crate::store::open_spawn_queue_store(root)?.enqueue_launch_shutdown(
        &worker.name,
        &launch.to_string(),
        session,
    )?;
    let _ = cas_factory::notify_daemon(root);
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
            // cas-f030: one worker's failure never stops the pass for the others.
            if let Err(error) = reconcile_context(root, &worker, task, path.as_deref()) {
                tracing::warn!(%error, worker = %worker.name, task = %task.id, "context checkpoint skipped this pass");
            }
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
    let cli = cas_factory_ops::worker_cli::worker_cli_from_agent(worker);
    if !matches!(
        cli,
        cas_mux::SupervisorCli::Claude | cas_mux::SupervisorCli::Codex
    ) {
        return Ok(());
    }
    let Some(usage) = transcript.and_then(|path| Application.context_usage(root, worker, path)) else {
        return Ok(());
    };
    let input_tokens = usage.input_tokens;
    let Some(session) = worker.factory_session.as_deref() else {
        return Ok(());
    };
    let config = crate::config::Config::load(root)?;
    let percent = config.factory().worker_context_checkpoint_percent();
    let window = usage.model_context_window.filter(|window| *window > 0);
    let record_path = checkpoint_record_path(root, session, &task.id);
    // A requested checkpoint runs to its handoff and restart whatever a later
    // window report does to the limit.
    if matches!(
        checkpoint_decision(root, worker, Some(&task.id), &usage, percent),
        CheckpointDecision::Hold { .. }
    ) && !worker.metadata.contains_key(CHECKPOINT_REQUEST)
    {
        return Ok(());
    }
    // cas-f030: the record is decided and written only under this lock.
    let _lock = crate::worker_task_queue::worker_lock(root, worker, "lifecycle")
        .map_err(|e| crate::error::CasError::Other(e.to_string()))?;
    if lifecycle_pending(root, worker)? {
        return Ok(());
    }
    let threshold = match checkpoint_decision(root, worker, Some(&task.id), &usage, percent) {
        CheckpointDecision::Checkpoint { threshold } => Some(threshold),
        CheckpointDecision::Hold { .. } => None,
        CheckpointDecision::Unarmed => {
            // The restart's first measurement is the context it restarted
            // with; it is asked again only after growing past it.
            write_checkpoint_record(
                &record_path,
                &CheckpointRecord { agent: worker.id.clone(), baseline: Some(input_tokens) },
            )?;
            None
        }
    };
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
    let Some(threshold) = threshold else {
        return Ok(());
    };
    let prefix = cli.backend().capabilities().tool_prefix;
    let basis = match window {
        Some(window) if threshold < checkpoint_limit(percent, Some(window)) => format!(
            "; 80% of the {}-token window Claude compacts in", cas_pty::CLAUDE_AUTOCOMPACT_WINDOW
        ),
        Some(window) => format!("; {percent}% of the {window}-token model window"),
        None => "; model window unknown".to_string(),
    };
    let prompt = format!(
        "Cassy measured {} {CHECKPOINT_NUDGE} {threshold}{basis}). Checkpoint task {} now: commit your work, push unless local_merge, write the current state and next steps to {}, then send {prefix}coordination action=message target=supervisor kind=respawn task_id={} summary=Checkpoint message=<return-contract>. Do not close or park the task. End the turn. Cassy will restart this worker on the same task after the checkpoint; your worktree stays intact.",
        input_tokens,
        task.id,
        handoffs[0].display(),
        task.id,
    );
    // cas-f030: the task's record and the in-flight marker are durable before
    // the urgent row. Unrecorded, the next agent on the task would be asked
    // again at once, so nothing is asked.
    // A restart keeps its own baseline; a first checkpoint has none.
    let baseline = read_checkpoint_record(&record_path)
        .ok()
        .flatten()
        .filter(|record| record.agent == worker.id)
        .and_then(|record| record.baseline);
    write_checkpoint_record(
        &record_path,
        &CheckpointRecord { agent: worker.id.clone(), baseline },
    )?;
    current
        .metadata
        .insert(CHECKPOINT_REQUEST.into(), chrono::Utc::now().to_rfc3339());
    agents.update(&current)?;
    // Stamped, so the turn ledger attributes the wake to this row.
    let queued: crate::Result<_> = crate::store::open_prompt_queue_store(root).and_then(|queue| {
        Ok(queue.enqueue_urgent_with_outcome(
            "director",
            &worker.name,
            &prompt,
            Some(session),
            Some("Worker context checkpoint"),
            Some(cas_store::NotificationPriority::High),
            true,
            Some(&cas_store::QueueOrigin::Daemon),
        )?)
    });
    if let Err(error) = queued {
        // Nothing was asked: drop the marker so the next tick asks.
        current.metadata.remove(CHECKPOINT_REQUEST);
        let _ = agents.update(&current);
        return Err(error);
    }
    let _ = cas_factory::notify_daemon(root);
    Ok(())
}

/// cas-f030: may Cassy ask this worker to checkpoint now? The daemon's
/// request and the worker's MCP notice both decide here, so a restart held by
/// its margin is never told to checkpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckpointDecision {
    /// At or past `threshold` input tokens: checkpoint now.
    Checkpoint { threshold: u64 },
    /// Below the threshold; checkpoint once input reaches `until`.
    Hold { until: u64 },
    /// A restart the daemon has not measured yet: hold until it records the
    /// restart's threshold.
    Unarmed,
}

/// The checkpoint decision for `worker` on `task_id` (its bound or active task
/// when `None`) at `percent` of the measured model window, for Claude no later
/// than [`CLAUDE_CHECKPOINT_CEILING`]. A restart whose re-arm threshold lies past
/// Claude's compaction is not asked again; the PreCompact hook records it.
pub fn checkpoint_decision(
    root: &Path,
    worker: &Agent,
    task_id: Option<&str>,
    usage: &crate::supervisor_auto_clear::ContextOccupancy,
    percent: u8,
) -> CheckpointDecision {
    let mut limit = checkpoint_limit(percent, usage.model_context_window);
    if worker.metadata.get("worker_cli").is_none_or(|cli| cli == "claude") {
        limit = limit.min(CLAUDE_CHECKPOINT_CEILING);
    }
    let task = task_id.map(str::to_owned).or_else(|| active_task(root, worker));
    let record = worker
        .factory_session
        .as_deref()
        .zip(task.as_deref())
        .map(|(session, task)| read_checkpoint_record(&checkpoint_record_path(root, session, task)));
    let threshold = match record {
        None | Some(Ok(None)) => limit,
        // Derived on every read, so a window reported after the baseline
        // replaces the unknown-window fallback.
        Some(Ok(Some(record))) if record.agent == worker.id => {
            record.baseline.map_or(limit, |baseline| rearm_threshold(limit, baseline))
        }
        // Another agent's record on the task, or one that cannot be read.
        Some(_) => return CheckpointDecision::Unarmed,
    };
    if usage.input_tokens >= threshold {
        CheckpointDecision::Checkpoint { threshold }
    } else {
        CheckpointDecision::Hold { until: threshold }
    }
}

fn active_task(root: &Path, worker: &Agent) -> Option<String> {
    if let Some(bound) = worker.metadata.get(TASK_BINDING) {
        return Some(bound.clone());
    }
    crate::store::open_task_store_cached(root)
        .ok()?
        .ids_by_assignees_and_statuses(
            &[worker.name.as_str(), worker.id.as_str()],
            &[TaskStatus::InProgress, TaskStatus::Blocked],
        )
        .ok()?
        .into_iter()
        .next()
}

/// `percent` of a harness-reported model window; [`UNKNOWN_WINDOW_LIMIT`]
/// when the harness reports none.
pub fn checkpoint_limit(percent: u8, window: Option<u64>) -> u64 {
    window
        .filter(|window| *window > 0)
        .map_or(UNKNOWN_WINDOW_LIMIT, |window| window.saturating_mul(u64::from(percent)) / 100)
}

/// The next checkpoint on a task waits for the limit and for real growth past
/// the context the worker restarted with.
fn rearm_threshold(limit: u64, baseline: u64) -> u64 {
    limit.max(baseline.saturating_add(limit.saturating_mul(REARM_MARGIN_PERCENT) / 100))
}

/// The agent on the task the record belongs to and, for a restart, the context
/// it restarted with. Only inputs are stored; the threshold is derived from
/// them and the current window on every read. Only the daemon writes it,
/// under the worker's lifecycle lock.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct CheckpointRecord {
    agent: String,
    baseline: Option<u64>,
}

fn checkpoint_record_path(root: &Path, session: &str, task: &str) -> PathBuf {
    let safe = |value: &str| -> String {
        value
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' })
            .collect()
    };
    root.join("worker-checkpoints")
        .join(safe(session))
        .join(format!("{}.json", safe(task)))
}

/// `Ok(None)` when no record exists; `Err` when one exists but cannot be read.
fn read_checkpoint_record(path: &Path) -> Result<Option<CheckpointRecord>, ()> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(drop),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(()),
    }
}

/// Temp file and rename: a reader sees the old record or the new one, never a
/// truncated file.
fn write_checkpoint_record(path: &Path, record: &CheckpointRecord) -> crate::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    cas_runtime::fs_stamp::atomic_write(path, &serde_json::to_string(record)?)
        .map_err(|error| crate::error::CasError::Other(error.to_string()))
}
