//! Queue policy and dispatch. Task start remains the owner of execution policy.
use std::{fs::File, path::Path, sync::Arc};

use cas_store::worker_task_queue_store::{SqliteWorkerTaskQueueStore, WorkerTaskQueue};
use cas_types::{Agent, AgentRole, TaskStatus, TaskType};
use fs2::FileExt;
use rmcp::ErrorData as McpError;

use crate::worker_lifecycle::{Application, WorkerHooks};

/// The future a queued start resolves to: whether the start committed.
pub type QueuedStart<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool, McpError>> + Send + 'a>>;

/// Keep the caller's authority and cached stores throughout a queue operation.
pub trait WorkflowContext {
    fn root(&self) -> &Path;
    fn agents(&self) -> Result<Arc<dyn cas_store::AgentStore>, McpError>;
    fn tasks(&self) -> Result<Arc<dyn cas_store::TaskStore>, McpError>;
    fn caller_id(&self) -> Result<String, McpError>;
    fn supervisor(&self) -> Option<Agent>;
    fn config(&self) -> crate::config::Config;
    fn validate_assignee(&self, tasks: &dyn cas_store::TaskStore, task: &cas_types::Task, worker: &str) -> Result<String, String>;
    fn spawn_ordered<'a>(&'a self, session: &'a str, id: &'a str) -> QueuedStart<'a>;
    fn start_queued<'a>(&'a self, id: &'a str, principal: QueueStartPrincipal<'a>) -> QueuedStart<'a>;
}

fn lease_claim_error(cause: cas_store::StoreError) -> McpError {
    cas_landing::repeat_review_refusal::lease_claim_error(cause, |e| McpError::invalid_params(e.to_string(), None))
}

pub trait QueueHooks {
    /// The application's workflow context for `root`, with no caller bound.
    fn queue_context(&self, root: &Path) -> Box<dyn WorkflowContext>;
    fn supervisor_id(&self, agents: &dyn cas_store::AgentStore, session: &str) -> Option<String>;
}

pub fn conversation_generation(worker: &Agent) -> String {
    format!("{}|{}", worker.id, worker.cc_session_id.as_deref().unwrap_or_default())
}

/// Terminal task state can reach this machine before its lease cleanup.
/// Reconcile only this worker's exact lease generation before WIP admission.
pub fn unfinished_worker_leases(
    tasks: &dyn cas_store::TaskStore,
    agents: &dyn cas_store::AgentStore,
    worker: &Agent,
) -> cas_store::Result<Vec<cas_types::TaskLease>> {
    let mut active = Vec::new();
    for lease in agents.list_active_leases()?.into_iter().filter(|lease| lease.agent_id == worker.id) {
        let terminal = match tasks.get(&lease.task_id) {
            Ok(task) => task.is_terminal(),
            // Unknown tasks remain ownership fences, as before.
            Err(cas_store::StoreError::NotFound(_) | cas_store::StoreError::TaskNotFound(_)) => false,
            Err(error) => return Err(error),
        };
        if terminal {
            agents.release_lease_if_owner_epoch(
                &lease.task_id, &worker.id, lease.epoch, "Terminal task no longer owns worker WIP",
            )?;
        } else {
            active.push(lease);
        }
    }
    Ok(active)
}

fn error(message: impl std::fmt::Display) -> McpError {
    McpError::invalid_params(message.to_string(), None)
}

fn worker_lock_file(root: &Path, worker: &Agent, operation: &str) -> Result<File, McpError> {
    named_lock_file(root, worker.factory_session.as_deref().unwrap_or_default(), &worker.name, operation)
}

fn named_lock_file(root: &Path, session: &str, name: &str, operation: &str) -> Result<File, McpError> {
    let key = format!("{session}-{name}-{operation}")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect::<String>();
    let dir = root.join("locks");
    std::fs::create_dir_all(&dir).map_err(error)?;
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(format!("worker-{key}.lock")))
        .map_err(error)
}

/// File locks fence Git and queue mutations across separate MCP processes.
pub fn worker_lock(root: &Path, worker: &Agent, operation: &str) -> Result<File, McpError> {
    let file = worker_lock_file(root, worker, operation)?;
    file.try_lock_exclusive().map_err(|_| {
        error(format!(
            "Worker {} has a {operation} operation in progress; retry after it finishes",
            worker.name
        ))
    })?;
    Ok(file)
}

/// Plain starts serialize without a queue-specific contention refusal. Keep
/// the runtime free while waiting for another process's start to finish.
pub async fn wait_for_worker_start(root: &Path, worker: &Agent) -> Result<File, McpError> {
    wait_for_worker_lock(root, worker, "start").await
}

async fn wait_for_worker_lock(root: &Path, worker: &Agent, operation: &str) -> Result<File, McpError> {
    let file = worker_lock_file(root, worker, operation)?;
    tokio::task::spawn_blocking(move || {
        file.lock_exclusive().map_err(error)?;
        Ok(file)
    }).await.map_err(error)?
}

/// Validate an isolated checkout, or prepare a safely available shared root.
pub fn ensure_owned_queue_checkout(root: &Path, worker: &Agent, task_id: Option<&str>) -> Result<(), McpError> {
    let checkout = worker.metadata.get("clone_path").ok_or_else(|| {
        error(format!("Worker {} needs an isolated checkout for task queues; respawn with isolate=true", worker.name))
    })?;
    let checkout = Path::new(checkout);
    let binding = crate::factory_isolation::verify_worker_worktree_binding(&worker.name, checkout, None);
    if binding.is_ok() { return Ok(()); }
    let mut original = binding.unwrap_err().to_string();
    // GH #2844: a checkout left on the task's recorded delivery branch is
    // adopted with its tip, not cut afresh from the target.
    if let Some(task_id) = task_id
        && let Some(branch) = crate::factory_isolation::branch_at(checkout)
        && crate::store::open_task_store_local(root).ok()
            .and_then(|tasks| tasks.get(task_id).ok())
            .is_some_and(|task| crate::factory_isolation::is_recorded_delivery_branch(&task, &branch))
    {
        original = format!(
            "{original} '{branch}' is this task's recorded delivery branch. {}",
            crate::factory_isolation::adopt_recorded_delivery_advice(&worker.name, task_id),
        );
    }
    let refused = || error(&original);
    // This allowance belongs only to the actual shared project root. A stale
    // nested directory or another worker's linked worktree stays protected.
    if checkout.canonicalize().ok() != root.parent().and_then(|path| path.canonicalize().ok())
        || crate::factory_isolation::worktree_root_at(checkout).and_then(|path| path.canonicalize().ok())
            != checkout.canonicalize().ok()
    { return Err(refused()); }
    // Configuration/selection records queue state; it does not acquire Git.
    let Some(task_id) = task_id else { return Ok(()); };
    let tasks = crate::store::open_task_store_local(root).map_err(|_| refused())?;
    let task = tasks.get(task_id).map_err(|_| refused())?;
    // The queued-start caller has not loaded the task yet. Read its declared
    // execution mode here so no-code work preserves the shared checkout.
    if task.execution_note.as_deref() == Some("no-code") { return Ok(()); }
    let locks = root.join("locks");
    std::fs::create_dir_all(&locks).map_err(|_| refused())?;
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true)
        .open(locks.join("shared-queue-checkout.lock")).map_err(|_| refused())?;
    lock.try_lock_exclusive().map_err(|_| refused())?;
    let branch = crate::factory_isolation::expected_worker_branch(&worker.name);
    // cas-22c6: only a switch to the worker's lane can move a live run's tree.
    if crate::factory_isolation::branch_at(checkout).as_deref() != Some(branch.as_str()) {
        admit_checkout_switch(root, worker, task_id)?;
    }
    let git = |args: &[&str]| crate::bounded_process::Command::new("git").current_dir(checkout)
        .args(args).output().map_err(|_| refused());
    let status = git(&["status", "--porcelain"])?;
    if !status.status.success() || !status.stdout.is_empty() { return Err(refused()); }
    let agents = crate::store::open_agent_store(root).map_err(|_| refused())?;
    if agents.list_active_leases().map_err(|_| refused())?.iter().any(|lease|
        lease.agent_id != worker.id && lease.expires_at > chrono::Utc::now())
        || tasks.list(None).map_err(|_| refused())?.iter().any(|task|
            !matches!(task.task_type, TaskType::Epic | TaskType::Gate)
            && matches!(task.status, TaskStatus::InProgress | TaskStatus::Blocked)
            && !cas_types::task_assignee_matches(task.assignee.as_deref(), &worker.id, &worker.name))
    { return Err(refused()); }
    let exists = git(&["show-ref", "--verify", "--quiet", &format!("refs/heads/{branch}")])?.status.success();
    let switched = if exists { git(&["switch", &branch])? } else { git(&["switch", "-c", &branch])? };
    if !switched.status.success() { return Err(refused()); }
    crate::factory_isolation::verify_worker_worktree_binding(&worker.name, checkout, None).map_err(error)
}

/// cas-22c6 (GH #2286): the one admission for every start that would move a
/// worker's checkout, queued or direct: a switch to the worker's lane or a
/// task branch, and a reset of a reused lane to its target. Callers ask only
/// when the move would actually happen, so a same-branch resume is admitted.
/// A detached proof run still reading the checkout, or uncommitted work in
/// it, would lose its tree mid-run.
pub fn admit_checkout_switch(root: &Path, worker: &Agent, task_id: &str) -> Result<(), McpError> {
    let Some(busy) = queue_checkout_busy(root, worker) else { return Ok(()) };
    // gate[G-165 start]: Task start waits while the worker's checkout is busy
    Err(error(crate::gates::tag("G-165", format!(
        "Cannot start {task_id} yet: {busy}. A queued start resumes on its own once that clears; \
         finish or stop it, then retry `task action=start id={task_id}`."
    ))))
}

/// cas-22c6: why a start must not switch `worker`'s checkout yet,
/// using the worker's registered detached runs and its checkout's status.
fn queue_checkout_busy(root: &Path, worker: &Agent) -> Option<&'static str> {
    if crate::factory_worker_runs::snapshot(root, &worker.name, None, chrono::Utc::now())
        .is_ok_and(|runs| runs.running)
    {
        return Some("a detached run is still using the worker's checkout");
    }
    let checkout = worker.metadata.get("clone_path")?;
    let status = crate::bounded_process::Command::new("git")
        .current_dir(checkout)
        .args(["status", "--porcelain"])
        .output()
        .ok()?;
    (status.status.success() && !status.stdout.is_empty())
        .then_some("the worker's checkout has uncommitted changes")
}

/// Only this module can construct a start principal on behalf of a worker.
pub struct QueueStartPrincipal<'a> {
    agent: Agent,
    _start_fence: File,
    queues: &'a SqliteWorkerTaskQueueStore,
    queue: &'a mut WorkerTaskQueue,
}

impl QueueStartPrincipal<'_> {
    pub fn agent(&self) -> &Agent {
        &self.agent
    }

    pub fn persist_review(&mut self, artifact_id: Option<&str>) -> Result<(), McpError> {
        persist_start_review(self.queues, &self.agent, self.queue, artifact_id)
    }
}

fn persist_start_review(
    queues: &SqliteWorkerTaskQueueStore, worker: &Agent, queue: &mut WorkerTaskQueue,
    artifact_id: Option<&str>,
) -> Result<(), McpError> {
    if let Some(artifact_id) = artifact_id
        && queue.dispatch_review_artifact.as_deref() != Some(artifact_id)
    {
        queue.dispatch_review_artifact = Some(artifact_id.to_owned());
        let session = worker.factory_session.as_deref().expect("validated session");
        queues.save(session, &worker.name, queue).map_err(error)?;
    }
    Ok(())
}

pub fn checkpoint_reserved_start_review(
    root: &Path, worker: &Agent, task_id: &str, artifact_id: Option<&str>,
) -> Result<File, McpError> {
    let lock = worker_lock(root, worker, "queue")?;
    let session = worker.factory_session.as_deref().expect("validated session");
    let queues = SqliteWorkerTaskQueueStore::open(root).map_err(error)?;
    let mut queue = queues.get(session, &worker.name).map_err(error)?;
    if !queue.starting || queue.current_task.as_deref() != Some(task_id) {
        return Err(error("Queued start reservation changed; retry task start"));
    }
    persist_start_review(&queues, worker, &mut queue, artifact_id)?;
    Ok(lock)
}

/// Resolve booting names through their durable, session-scoped spawn receipt.
/// A later failed spawn must not fall back to an older launch of the same name.
fn assignment_worker(
    root: &Path, assignee: &str, live: Option<&Agent>,
) -> crate::Result<Option<(Agent, Option<cas_store::SpawnLifecycle>)>> {
    let Some(session) = (match live {
        Some(worker) => worker.factory_session.clone(),
        None => std::env::var("CAS_FACTORY_SESSION").ok().filter(|s| !s.is_empty()),
    })
    else { return Ok(None); };
    let name = live.map_or(assignee, |worker| worker.name.as_str());
    let receipt = crate::store::open_spawn_queue_store(root)?
        .recent_spawn_lifecycle(&session, 100)?
        .into_iter()
        .find(|r| r.worker_name.as_deref().is_some_and(|worker| worker.eq_ignore_ascii_case(name))
            || (r.worker_name.is_none() && r.requested_names.len() == 1
                && r.requested_names[0].eq_ignore_ascii_case(name)));
    let worker = match live {
        Some(worker) => worker.clone(),
        None => {
            let Some(receipt) = receipt.as_ref().filter(|r| !r.state.is_terminal()) else {
                return Ok(None);
            };
            let name = receipt.worker_name.clone().unwrap_or_else(|| receipt.requested_names[0].clone());
            let mut worker = Agent::new_with_role(String::new(), name, AgentRole::Worker);
            worker.factory_session = Some(session);
            worker
        }
    };
    Ok(Some((worker, receipt)))
}

/// Admit mutation/director assignments once, including the pre-registration
/// gap. Spawn binding happens first so it cannot overwrite an admitted tail.
pub fn admit_assignment(root: &Path, task: &cas_types::Task, live: Option<&Agent>) -> crate::Result<bool> {
    if task.status != TaskStatus::Open { return Ok(false); }
    let Some(assignee) = task.assignee.as_deref() else { return Ok(false); };
    let Some((worker, receipt)) = assignment_worker(root, assignee, live)? else { return Ok(false); };
    crate::task_assignment::ensure_review_assignment(task.review_dispatch_id.as_deref(), Some(worker.role))
        .map_err(crate::error::CasError::Other)?;
    let tasks = crate::store::open_task_store(root)?;
    crate::worker_lifecycle::ensure_assignment(tasks.as_ref(), &worker, task)
        .map_err(crate::error::CasError::Other)?;
    let session = worker.factory_session.as_deref().expect("assignment session");
    let queues = SqliteWorkerTaskQueueStore::open(root)?;
    if let Some(receipt) = &receipt {
        queues.bind_spawn(receipt.id, session, &worker.name)?;
    }
    // A director snapshot may predate a cancellation or reassignment.
    let current = tasks.get(&task.id)?;
    if current.status != TaskStatus::Open || current.assignee != task.assignee {
        return Ok(false);
    }
    let queue = queues.get(session, &worker.name)?;
    let head = if queue.revision == 0 {
        let active = if live.is_some() && worker.metadata.contains_key("clone_path") {
            tasks.list(Some(TaskStatus::InProgress))?.into_iter().find(|t|
                cas_types::task_assignee_matches(t.assignee.as_deref(), &worker.id, &worker.name))
        } else { None };
        let head = active.or_else(|| receipt.as_ref()
            .filter(|r| !matches!(r.state, cas_store::SpawnLifecycleState::Failed | cas_store::SpawnLifecycleState::Stopped))
            .and_then(|r| r.task_id.as_ref()).and_then(|id| tasks.get(id).ok()));
        // A single-task spawn keeps its existing startup path until a tail is
        // actually assigned. Ordinary independent assignments also stay plain.
        head
    } else { None };
    let admitted = queues.admit_assignment(session, &worker.name, &task.id,
        head.as_ref().map(|head| (head.id.as_str(), head.status == TaskStatus::InProgress)))?;
    if admitted {
        let _ = cas_factory::notify_daemon(root);
    }
    Ok(admitted)
}

pub struct WorkerQueue<'a, C: ?Sized>(pub &'a C);

impl<C: WorkflowContext + ?Sized> WorkerQueue<'_, C> {
    // gate-audit[supervisor_only]: selector Restricts the caller to the owning supervisor; when false a worker reads only its own queue. Neither value waives G-162.
    fn queue_worker(&self, name: &str, supervisor_only: bool) -> Result<Agent, McpError> {
        let agents = self.0.agents()?;
        let caller_id = self.0.caller_id()?;
        let caller = agents.get(&caller_id).map_err(error)?;
        let worker = agents
            .list(None)
            .map_err(error)?
            .into_iter()
            .filter(|a| a.name.eq_ignore_ascii_case(name) || a.id == name)
            .max_by_key(|a| a.registered_at)
            .filter(|a| {
                a.role == AgentRole::Worker
                    && a.is_alive()
                    && (chrono::Utc::now() - a.last_heartbeat).num_seconds()
                        <= cas_types::DEFAULT_HEARTBEAT_TIMEOUT_SECS
            })
            .ok_or_else(|| error(format!("No live registered worker '{name}'")))?;
        let session = worker
            .factory_session
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| error("Worker task queues require a factory session"))?;
        if !supervisor_only && caller.id == worker.id {
            return Ok(worker);
        }
        let supervisor = self.0.supervisor()
            .ok_or_else(|| error("Worker queues require a live owning supervisor"))?;
        let owner = Application.supervisor_id(agents.as_ref(), session);
        if supervisor.factory_session.as_deref() != Some(session)
            || owner.as_deref() != Some(supervisor.id.as_str())
        {
            // gate[G-162 assign]: Worker task queue owned by another factory supervisor
            return Err(error(crate::gates::tag(
                "G-162",
                "Worker task queue belongs to another factory supervisor",
            )));
        }
        Ok(worker)
    }

    pub fn inspect_worker_task_queue(&self, name: &str) -> Result<String, McpError> {
        let worker = self.queue_worker(name, true)?;
        let session = worker.factory_session.as_deref().expect("validated session");
        let queues = SqliteWorkerTaskQueueStore::open(self.0.root()).map_err(error)?;
        let queue = queues.get(session, &worker.name).map_err(error)?;
        render(
            &worker,
            &queue,
            self.0.tasks()?.as_ref(),
            self.0.agents()?.as_ref(),
        )
        .map_err(error)
    }

    /// Called after either close or park commits, including immutable receipts.
    pub async fn advance_queue_after_delivery(
        &self,
        id: &str,
    ) -> Result<Option<String>, McpError> {
        crate::worker_lifecycle::retire_after_delivery(self.0.root(), id).map_err(error)?;
        Ok(None)
    }

    /// cas-526e: a release returns work to the pool, so it also leaves the
    /// worker's queue. Left as the cursor, queue repair restarted it at once.
    /// A released cursor advances the queue to its next pending task.
    pub async fn drop_released_from_queue(
        &self,
        id: &str,
        worker: &str,
    ) -> Result<Option<String>, McpError> {
        let Some((registration, lock)) = self.lock_assignment_queue(worker).await? else {
            return Ok(None);
        };
        self.drop_from_locked_queue(id, registration, lock, "released").await
    }

    /// Hold the queue across assignment persistence and lease cleanup so repair
    /// cannot reclaim the old cursor between unassignment and removal.
    pub async fn lock_assignment_queue(
        &self,
        worker: &str,
    ) -> Result<Option<(Agent, File)>, McpError> {
        let Some(registration) = self.0.agents()?
            .list(None)
            .map_err(error)?
            .into_iter()
            .filter(|a| a.role == AgentRole::Worker && cas_types::task_assignee_matches(Some(worker), &a.id, &a.name))
            .max_by_key(|a| a.registered_at)
        else {
            return Ok(None);
        };
        if registration.factory_session.is_none() {
            return Ok(None);
        }
        let lock = wait_for_worker_lock(self.0.root(), &registration, "queue").await?;
        Ok(Some((registration, lock)))
    }

    pub async fn drop_from_locked_queue(
        &self,
        id: &str,
        registration: Agent,
        lock: File,
        reason: &str,
    ) -> Result<Option<String>, McpError> {
        let session = registration.factory_session.as_deref().expect("validated session");
        let queues = SqliteWorkerTaskQueueStore::open(self.0.root()).map_err(error)?;
        let mut queue = queues.get(session, &registration.name).map_err(error)?;
        let current = queue.current_task.as_deref() == Some(id);
        if current && self.0.agents()?.get_lease(id).map_err(error)?
            .is_some_and(|lease| lease.status == cas_types::LeaseStatus::Active
                && lease.expires_at > chrono::Utc::now())
        {
            return Ok(None);
        }
        if queue.revision == 0 || (!current && !queue.pending.iter().any(|p| p == id)) {
            return Ok(None);
        }
        if current {
            // The retired queue holds the order until its successor settles.
            // Consume that reservation before releasing the fresh cursor, so
            // reconciliation never sees a gap in which it can relaunch id.
            for owner in pending_owners(self.0.root(), session, Some(id))? {
                if owner == registration.name { continue; }
                let guard = named_lock_file(self.0.root(), session, &owner, "queue")?;
                guard.lock_exclusive().map_err(error)?;
                let mut prior = queues.get(session, &owner).map_err(error)?;
                if prior.pending.first().is_some_and(|head| head == id)
                    && let Some(previous) = prior.current_task.as_deref()
                    && self.0.tasks()?.get(previous).map_err(error)?.is_terminal()
                {
                    prior.pending.remove(0);
                    queues.save(session, &owner, &mut prior).map_err(error)?;
                }
            }
        }
        queue.pending.retain(|p| p != id);
        if current {
            queue.current_task = None;
            queue.current_started = false;
            queue.starting = false;
            queue.dispatch_from = None;
            queue.context_reset_from = None;
            queue.context_reset_request = None;
        }
        let note = format!("Task queue dropped {id}: {reason}");
        queue.notes.push(note.clone());
        queues.save(&session, &registration.name, &mut queue).map_err(error)?;
        drop(lock);
        if !current {
            return Ok(Some(note));
        }
        let advanced = self.advance_worker_task_queue(&registration.name, None).await?;
        Ok(Some(advanced.map_or(note.clone(), |advanced| format!("{note}\n{advanced}"))))
    }

    async fn advance_worker_task_queue(
        &self,
        name: &str,
        predecessor: Option<&str>,
    ) -> Result<Option<String>, McpError> {
        let worker = self.queue_worker(name, false)?;
        self.advance_queue_for_worker(worker, predecessor).await
    }

    // Only authenticated RPCs or the private, session-validated daemon repair
    // below can reach this seam. Never rebind an MCP caller to a worker.
    async fn advance_queue_for_worker(
        &self,
        worker: Agent,
        predecessor: Option<&str>,
    ) -> Result<Option<String>, McpError> {
        let session = worker
            .factory_session
            .as_deref()
            .expect("validated session");
        let _lock = worker_lock(self.0.root(), &worker, "queue")?;
        let queues = SqliteWorkerTaskQueueStore::open(self.0.root()).map_err(error)?;
        let mut queue = queues.get(session, &worker.name).map_err(error)?;
        if queue.revision == 0 {
            return Ok(None);
        }
        ensure_owned_queue_checkout(self.0.root(), &worker, None)?;
        let retrying = queue.starting && queue.dispatch_from.as_deref() == predecessor;
        let tasks = self.0.tasks()?;
        let agents = self.0.agents()?;
        if let Some(id) = queue.current_task.as_deref()
            && tasks.get(id).is_ok_and(|task| task.is_terminal() || task.status == TaskStatus::AwaitingMerge)
        { return Ok(None); }
        // A returned predecessor can close again while its successor is held.
        // Even an interrupted brief dispatch must keep that execution's slot.
        if queue.current_started
            && queue.current_task.as_deref().is_some_and(|id| {
                tasks.get(id).is_ok_and(|task| {
                    task.status == TaskStatus::Blocked
                        && cas_types::task_assignee_matches(task.assignee.as_deref(), &worker.id, &worker.name)
                })
            })
        {
            return Ok(None);
        }
        let completed_cursor = queue.current_task.as_deref().is_some_and(|id| {
            tasks.get(id).ok().is_some_and(|task| {
                matches!(task.status, TaskStatus::Closed | TaskStatus::AwaitingMerge)
                    && !task.deliverables.merge_conflicted
            }) && agents
                .get_lease(id)
                .ok()
                .flatten()
                .is_none_or(|lease| lease.status != cas_types::LeaseStatus::Active)
        });
        if !retrying && queue.current_task.as_deref() != predecessor && !completed_cursor {
            return Ok(None);
        }
        let start_fence = worker_lock(self.0.root(), &worker, "start")?;
        // A process can die after the terminal write and before close releases
        // its lease. Repair only the exact owning generation of terminal work.
        if let Some(previous) = predecessor
            && tasks.get(previous).is_ok_and(|task| {
                matches!(task.status, TaskStatus::Closed | TaskStatus::AwaitingMerge)
                    && !task.deliverables.merge_conflicted
            })
            && let Some(lease) = agents.get_lease(previous).map_err(error)?
            && lease.agent_id == worker.id
            && lease.status == cas_types::LeaseStatus::Active
        {
            agents
                .release_lease_if_owner_epoch(
                    previous,
                    &worker.id,
                    lease.epoch,
                    "Queue repair after completed delivery",
                )
                .map_err(error)?;
        }
        if tasks
            .list(Some(TaskStatus::InProgress))
            .map_err(error)?
            .iter()
            .any(|task| {
                Some(task.id.as_str()) != queue.current_task.as_deref()
                    && cas_types::task_assignee_matches(task.assignee.as_deref(), &worker.id, &worker.name)
            })
            || unfinished_worker_leases(tasks.as_ref(), agents.as_ref(), &worker)
                .map_err(error)?
                .iter()
                .any(|lease| {
                    Some(lease.task_id.as_str()) != queue.current_task.as_deref()
                })
        {
            return Ok(Some(format!(
                "Task queue waiting: {} still has active work",
                worker.name
            )));
        }

        let selected = if retrying {
            queue.current_task.clone()
        } else {
            let ready = tasks.list_ready().map_err(error)?;
            let mut selected = None;
            while !queue.pending.is_empty() {
                let id = queue.pending.remove(0);
                let reason = match tasks.get(&id) {
                    Err(
                        cas_store::StoreError::NotFound(_) | cas_store::StoreError::TaskNotFound(_),
                    ) => Some("task missing".to_string()),
                    Err(e) => return Err(error(e)),
                    Ok(task) if !matches!(task.status, TaskStatus::Open | TaskStatus::Blocked) => {
                        Some(format!("status {}", task.status))
                    }
                    Ok(task)
                        if task.assignee.is_some() && !cas_types::task_assignee_matches(task.assignee.as_deref(), &worker.id, &worker.name) =>
                    {
                        Some("assigned elsewhere".into())
                    }
                    Ok(_)
                        if agents.get_lease(&id).map_err(error)?.is_some_and(|lease| {
                            lease.is_valid_at(chrono::Utc::now()) && lease.agent_id != worker.id
                        }) =>
                    {
                        Some("leased elsewhere".into())
                    }
                    Ok(task) if matches!(task.task_type, TaskType::Epic | TaskType::Gate) => {
                        Some("not worker execution".into())
                    }
                    Ok(task) if !ready.iter().any(|task| task.id == id)
                        || (task.status == TaskStatus::Blocked
                            && !crate::start_advice::ready_for_preparation(tasks.as_ref(), &task)) => {
                        Some("start blocked".into())
                    }
                    Ok(_) => None,
                };
                if let Some(reason) = reason {
                    let note = format!("Task queue skipped {id}: {reason}");
                    queue.notes.push(note.clone());
                    if let Some(previous) = predecessor {
                        tasks.append_note(previous, &note).map_err(error)?;
                    }
                } else {
                    selected = Some(id);
                    break;
                }
            }
            queue.current_task = selected.clone();
            queue.current_started = false;
            queue.dispatch_from = predecessor.map(str::to_string);
            queue.starting = selected.is_some();
            queue.dispatch_revision = queue.revision + 1;
            queue.dispatch_review_artifact = None;
            // cas-2d41: a worker whose MCP server predates the installed
            // build takes the same boundary restart, so a release reaches it
            // between tasks without an operator recycle.
            // cas-f157: a sandboxed worker's profile grants only its launch
            // tasks, so it takes the same boundary restart.
            queue.context_reset_from = if self.0.config().factory().restart_worker_between_tasks
                || crate::factory_binary_skew::agent_mcp_is_older(self.0.root(), &worker.name)
                || worker.metadata.contains_key(crate::worker_sandbox_profile::SANDBOX_TASKS_METADATA)
            {
                predecessor.map(|_| conversation_generation(&worker))
            } else {
                None
            };
            queue.context_reset_request = None;
            selected
        };
        let artifact_id = selected.as_deref()
            .map(|id| agents.preview_task_claim(id, &worker.id))
            .transpose().map_err(lease_claim_error)?.flatten();
        if retrying {
            persist_start_review(&queues, &worker, &mut queue, artifact_id.as_deref())?;
        } else {
            queue.dispatch_review_artifact = artifact_id;
            queues.save(session, &worker.name, &mut queue).map_err(error)?;
        }
        let Some(id) = selected else { return Ok(None) };
        let selected_task = match tasks.get(&id) {
            Ok(task) => Some(task),
            Err(cas_store::StoreError::NotFound(_) | cas_store::StoreError::TaskNotFound(_)) => {
                None
            }
            Err(cause) => return Err(error(cause)),
        };
        let foreign_lease = agents.get_lease(&id).map_err(error)?.is_some_and(|lease| {
            lease.status == cas_types::LeaseStatus::Active
                && lease.expires_at > chrono::Utc::now()
                && lease.agent_id != worker.id
        });
        let startable = |task: &cas_types::Task| matches!(task.status, TaskStatus::Open | TaskStatus::InProgress)
            || crate::start_advice::ready_for_preparation(tasks.as_ref(), task);
        if foreign_lease
            || selected_task.as_ref().is_none_or(|task| {
                !startable(task)
                    || task.assignee.is_some() && !cas_types::task_assignee_matches(task.assignee.as_deref(), &worker.id, &worker.name)
            })
        {
            let note = format!("Task queue skipped {id}: changed ownership or status before start");
            queue.notes.push(note.clone());
            if let Some(previous) = predecessor {
                tasks.append_note(previous, &note).map_err(error)?;
            }
            queue.current_task = predecessor.map(str::to_string);
            queue.starting = false;
            queues
                .save(session, &worker.name, &mut queue)
                .map_err(error)?;
            drop(start_fence);
            drop(_lock);
            return Box::pin(self.advance_queue_for_worker(worker, predecessor)).await;
        }
        // Opted-in task boundaries are conversation boundaries. Persist the old
        // generation before requesting the existing daemon recycle lifecycle;
        // never enqueue B's assignment or switch its branch in A's context.
        if queue.context_reset_from.as_deref() == Some(conversation_generation(&worker).as_str()) {
            let spawns = crate::store::open_spawn_queue_store(self.0.root()).map_err(error)?;
            // An operator's pending shutdown wins over automatic queue work.
            if spawns.peek(100).map_err(error)?.iter().any(|request| {
                request.action == cas_store::SpawnAction::Shutdown
                    && request.factory_session.as_deref().is_none_or(|owner| owner == session)
                    && (request.worker_names.is_empty() || request.worker_names.contains(&worker.name))
            }) {
                return Ok(Some(format!("Task queue waiting for worker lifecycle before {id}")));
            }
            if queue.context_reset_request.is_none() && !spawns.has_pending_spawn(&worker.name, Some(session)).map_err(error)? {
                let spec = Application.relaunch_spec(&worker)
                    .map_err(error)?;
                let recipe = serde_json::to_string(&spec).map_err(error)?;
                queue.context_reset_request = Some(spawns.enqueue_recycle(&worker.name, Some(&recipe), Some(session)).map_err(error)?);
                queues.save(session, &worker.name, &mut queue).map_err(error)?;
                let _ = cas_factory::notify_daemon(self.0.root());
            }
            return Ok(Some(format!("Task queue waiting for fresh context before {id} for {}", worker.name)));
        }
        if queue.context_reset_from.is_some() {
            let spawns = crate::store::open_spawn_queue_store(self.0.root()).map_err(error)?;
            if spawns.has_pending_spawn(&worker.name, Some(session)).map_err(error)? {
                return Ok(Some(format!("Task queue waiting for context recycle completion before {id}")));
            }
        }
        // cas-22c6: a busy checkout refuses inside the start below
        // (admit_checkout_switch, G-165); the cursor stays due for repair.
        let mut reserved_epoch = None;
        let result = async {
            let mut task = tasks.get(&id).map_err(error)?;
            if task.assignee.is_some() && !cas_types::task_assignee_matches(task.assignee.as_deref(), &worker.id, &worker.name)
                || !startable(&task)
            {
                return Err(error(
                    "Selected task changed ownership or status; no start was applied",
                ));
            }
            // Reserve ownership atomically before assignment or Git. A
            // concurrent claimant must never leave us stealing its assignee.
            match agents
                .try_claim(
                    &id,
                    &worker.id,
                    self.0.config().lease().default_duration_secs(),
                    Some("Queued task start reservation"),
                )
                .map_err(lease_claim_error)?
            {
                cas_types::ClaimResult::Success(lease) => reserved_epoch = Some(lease.epoch),
                cas_types::ClaimResult::AlreadyClaimed { held_by, .. } if held_by == worker.id => {}
                other => return Err(error(format!("Queue reservation refused: {other:?}"))),
            }
            if task.status != TaskStatus::InProgress
                // not ownership: rewrites a stored id to the name that branches use
                && task.assignee.as_deref() != Some(worker.name.as_str())
            {
                let expected = task.clone();
                let assignee = self.0.validate_assignee(tasks.as_ref(), &task, &worker.name)
                    .map_err(error)?;
                task.assignee = Some(assignee);
                tasks.update_if_current(&task, &expected).map_err(error)?;
            }
            let started = task.status == TaskStatus::InProgress
                && cas_types::task_assignee_matches(task.assignee.as_deref(), &worker.id, &worker.name)
                && agents.get_lease(&id).map_err(error)?.is_some_and(|lease| {
                    lease.agent_id == worker.id && lease.status == cas_types::LeaseStatus::Active
                });
            if started {
                if let Err(error) = crate::worker_sandbox_profile::relaunch_for_started_task(self.0.root(), &worker, &id) {
                    tracing::warn!(worker = %worker.name, task = %id, %error, "could not refresh the queued worker's launch");
                }
                return Ok(());
            }
            let started = self.0
                .start_queued(
                    &id,
                    QueueStartPrincipal {
                        agent: worker.clone(), _start_fence: start_fence,
                        queues: &queues, queue: &mut queue,
                    },
                )
                .await?;
            let committed = tasks.get(&id).map_err(error)?;
            if !started
                || committed.status != TaskStatus::InProgress
                || !cas_types::task_assignee_matches(committed.assignee.as_deref(), &worker.id, &worker.name)
            {
                return Err(error(
                    "Queued start did not commit; inspect the task before retrying",
                ));
            }
            Ok(())
        }
        .await;
        if result.is_err()
            && let Some(epoch) = reserved_epoch
            && tasks
                .get(&id)
                .is_ok_and(|task| task.status != TaskStatus::InProgress)
        {
            agents
                .release_lease_if_owner_epoch(&id, &worker.id, epoch, "Queued start did not commit")
                .map_err(error)?;
        }
        match result {
            Ok(()) => {
                queue.current_started = true;
                // Persist the executed cursor even if its brief cannot be queued.
                queues
                    .save(session, &worker.name, &mut queue)
                    .map_err(error)?;
                let repair_brief = queue.dispatch_review_artifact.as_deref()
                    .map(cas_landing::repair_hold::mismatch_brief)
                    .unwrap_or_default();
                let notification = crate::task_assignment::enqueue_queued(
                    self.0.root(),
                    &tasks.get(&id).map_err(error)?,
                    queue.dispatch_revision,
                    queue.dispatch_from.is_none(),
                    &repair_brief,
                )
                .map_err(error)?;
                if notification.is_none() {
                    let note = format!(
                        "Task queue deferred {id}: worker brief not queued; registration repair will retry"
                    );
                    if queue.notes.last() != Some(&note) {
                        queue.notes.push(note.clone());
                        queues
                            .save(session, &worker.name, &mut queue)
                            .map_err(error)?;
                    }
                    return Ok(Some(note));
                }
                queue.starting = false;
                queues
                    .save(session, &worker.name, &mut queue)
                    .map_err(error)?;
                Ok(Some(format!("Task queue started {id} for {}", worker.name)))
            }
            Err(cause) if cas_landing::repair_hold::is_repair_hold(&cause) => Err(cause),
            Err(cause) => {
                let note = format!("Task queue deferred {id}: {}", cause.message);
                if queue.notes.last() != Some(&note) {
                    queue.notes.push(note.clone());
                    queues
                        .save(session, &worker.name, &mut queue)
                        .map_err(error)?;
                    if let Some(previous) = predecessor {
                        tasks.append_note(previous, &note).map_err(error)?;
                    }
                }
                Ok(Some(note))
            }
        }
    }
}

pub fn render(
    worker: &Agent,
    queue: &WorkerTaskQueue,
    tasks: &dyn cas_store::TaskStore,
    agents: &dyn cas_store::AgentStore,
) -> cas_store::Result<String> {
    // The cursor retains held work for dispatch recovery; execution and holds
    // come from current task state, without rewriting that durable position.
    let owns = |task: &cas_types::Task| cas_types::task_assignee_matches(task.assignee.as_deref(), &worker.id, &worker.name);
    let current = tasks.list(Some(TaskStatus::InProgress))?.into_iter()
        .find(|task| owns(task)).map(|task| task.id);
    let mut held = tasks.list(Some(TaskStatus::Blocked))?.into_iter()
        .filter(|task| owns(task)).map(|task| task.id).collect::<Vec<_>>();
    held.sort();
    let held = if held.is_empty() { "none".into() } else { held.join(", ") };
    let pending = if queue.pending.is_empty() {
        "none".into()
    } else {
        queue.pending.join(" -> ")
    };
    let mut output = format!(
        "Task queue for {} (revision {})\nCurrent: {}\nHeld: {held}\nPending: {pending}",
        worker.name, queue.revision, current.as_deref().unwrap_or("none")
    );
    if queue.starting && queue.context_reset_from.is_some() {
        output.push_str(&format!("\nContext reset: waiting for fresh conversation (request {})",
            queue.context_reset_request.map(|id| id.to_string()).unwrap_or_else(|| "pending".into())));
    }
    if let Some(note) = queue.notes.last() {
        let deferred = note.strip_prefix("Task queue deferred ")
            .and_then(|entry| entry.split_once(": "));
        if let Some((task_id, refusal)) = deferred
            && refusal.ends_with("\n\n[G-13]")
            && current.as_deref() == Some(task_id)
            && agents.get_lease(task_id).is_ok_and(|lease| {
                lease.is_some_and(|lease| lease.agent_id == worker.id && lease.is_valid())
            })
        {
            output.push_str(&format!("\nStart history: earlier queue refusal for {task_id} [G-13]"));
        } else {
            output.push_str(&format!("\n{note}"));
        }
    }
    Ok(output)
}

fn pending_owners(root: &Path, session: &str, head: Option<&str>) -> Result<Vec<String>, McpError> {
    let conn = rusqlite::Connection::open(root.join("cas.db")).map_err(error)?;
    cas_store::shared_db::install_busy_handler(&conn).map_err(error)?;
    let mut query = conn.prepare(
        "SELECT worker_name FROM worker_task_queues WHERE factory_session=?1
         AND json_array_length(state,'$.pending') > 0
         AND (?2 IS NULL OR json_extract(state,'$.pending[0]')=?2)",
    ).map_err(error)?;
    query.query_map([Some(session), head], |row| row.get::<_, String>(0)).map_err(error)?
        .collect::<rusqlite::Result<Vec<_>>>().map_err(error)
}

/// A delivered worker never executes again. Its durable queue still owns the
/// order, even after deregistration. Leave the head in place through launch
/// and execution so a refusal or interrupted launch cannot release the tail.
async fn handoff_closed_queues(
    core: &dyn WorkflowContext,
    session: &str,
    queues: &SqliteWorkerTaskQueueStore,
) -> Result<usize, McpError> {
    let root = core.root();
    let owners = pending_owners(root, session, None)?;
    let tasks = core.tasks()?;
    let agents = core.agents()?;
    let completed = |id: &str| {
        tasks.get(id).is_ok_and(|task| task.is_terminal() && !task.deliverables.merge_conflicted)
            && agents.get_lease(id).is_ok_and(|lease| lease.is_none_or(|lease| !lease.is_valid()))
    };
    let mut admitted = 0;
    for owner in owners {
        let lock = named_lock_file(root, session, &owner, "queue")?;
        if lock.try_lock_exclusive().is_err() { continue; }
        let mut queue = queues.get(session, &owner).map_err(error)?;
        if !queue.current_task.as_deref().is_some_and(completed) { continue; }
        let settled = queue.pending.iter().take_while(|id| completed(id)).count();
        if settled > 0 {
            queue.pending.drain(..settled);
            queues.save(session, &owner, &mut queue).map_err(error)?;
        }
        let Some(head) = queue.pending.first() else { continue };
        // A running successor stays here until close. Avoid planning the
        // entire board again on every daemon tick while it owns the lease.
        if !tasks.get(head).is_ok_and(|task| task.assignee.is_none()) {
            continue;
        }
        if !crate::start_advice::ordered_head(root, session, &owner, head).map_err(error)? { continue; }
        match core.spawn_ordered(session, head).await {
            Ok(true) => admitted += 1,
            Ok(false) => {}
            Err(cause) => tracing::debug!(%cause, %head, "ordered spawn deferred"),
        }
    }
    Ok(admitted)
}

/// Recover durable cursors after lock contention, process loss or an invalid
/// spawn head. Called only by the factory daemon on its external job lane.
/// This core has no model identity: the sealed principal supplies only start's
/// worker identity after validating the live session and its owning supervisor.
pub async fn reconcile_worker_task_queues(
    root: &Path,
    session: &str,
) -> Result<usize, McpError> {
    crate::worker_lifecycle::reconcile(root, session).map_err(error)?;
    let core = Application.queue_context(root);
    let agents = core.agents()?;
    let Some(owner) = Application.supervisor_id(agents.as_ref(), session) else {
        return Ok(0);
    };
    let supervisor = agents.get(&owner).map_err(error)?;
    if supervisor.factory_session.as_deref() != Some(session)
        || !supervisor.is_alive()
        || (chrono::Utc::now() - supervisor.last_heartbeat).num_seconds()
            > cas_types::DEFAULT_HEARTBEAT_TIMEOUT_SECS
    {
        return Ok(0);
    }
    let tasks = core.tasks()?;
    let queues = SqliteWorkerTaskQueueStore::open(root).map_err(error)?;
    let mut repaired = handoff_closed_queues(&*core, session, &queues).await?;
    let mut registrations = std::collections::HashMap::<String, Agent>::new();
    for agent in agents.list(None).map_err(error)? {
        if agent.factory_session.as_deref() == Some(session) {
            let entry = registrations
                .entry(agent.name.clone())
                .or_insert_with(|| agent.clone());
            if agent.registered_at > entry.registered_at {
                *entry = agent;
            }
        }
    }
    for worker in registrations.into_values().filter(|a| {
        a.role == AgentRole::Worker
            && !a.metadata.contains_key("worker_retired_task")
            && a.factory_session.as_deref() == Some(session)
            && a.is_alive()
            && (chrono::Utc::now() - a.last_heartbeat).num_seconds()
                <= cas_types::DEFAULT_HEARTBEAT_TIMEOUT_SECS
    }) {
        let lock = match worker_lock(root, &worker, "queue") {
            Ok(lock) => lock,
            Err(_) => continue, // The durable cursor stays due on the next pass.
        };
        let mut queue = queues.get(session, &worker.name).map_err(error)?;
        if queue.revision == 0 {
            continue;
        }
        // Started work can yield its lease while blocked. Preserve that
        // execution; only an unstarted spawn head is eligible for skip repair.
        if queue.current_started
            && queue.current_task.as_deref().is_some_and(|id| {
                tasks.get(id).is_ok_and(|task| {
                    cas_types::task_assignee_matches(task.assignee.as_deref(), &worker.id, &worker.name)
                        && !task.is_terminal()
                        && !(matches!(task.status, TaskStatus::Closed | TaskStatus::AwaitingMerge)
                            && !task.deliverables.merge_conflicted)
                        && !(queue.starting && task.status == TaskStatus::InProgress)
                })
            })
        {
            continue;
        }
        let predecessor = if queue.starting {
            queue.dispatch_from.clone()
        } else if let Some(id) = queue.current_task.clone() {
            let task = tasks.get(&id).ok();
            if task.as_ref().is_some_and(|task| {
                task.status == TaskStatus::InProgress
                    && cas_types::task_assignee_matches(task.assignee.as_deref(), &worker.id, &worker.name)
            }) {
                if !queue.current_started {
                    queue.current_started = true;
                    queues
                        .save(session, &worker.name, &mut queue)
                        .map_err(error)?;
                }
                continue;
            }
            // A release clears assignment before dropping the cursor. Never
            // re-select that started task as a new unowned spawn head.
            if queue.current_started && task.as_ref().is_some_and(|task| !task.is_terminal()
                && !cas_types::task_assignee_matches(task.assignee.as_deref(), &worker.id, &worker.name))
            {
                continue;
            }
            if task.as_ref().is_some_and(|task| task.is_terminal() || task.status == TaskStatus::AwaitingMerge) {
                Some(id)
            } else {
                // A spawn head may have become blocked/reassigned before
                // registration. Re-select it with the ordinary skip policy.
                queue.pending.insert(0, id);
                queue.current_task = None;
                queue.current_started = false;
                queues
                    .save(session, &worker.name, &mut queue)
                    .map_err(error)?;
                None
            }
        } else if queue.pending.is_empty() {
            continue;
        } else {
            None
        };
        drop(lock);
        match WorkerQueue(&*core)
            .advance_queue_for_worker(worker, predecessor.as_deref())
            .await
        {
            Ok(Some(_)) => repaired += 1,
            Ok(None) => {}
            Err(cause) => {
                tracing::debug!(%cause, "worker queue repair deferred; durable cursor remains due")
            }
        }
    }
    Ok(repaired)
}
