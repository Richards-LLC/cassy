//! Data loading for the director panel.
//!
//! This module provides DirectorData aggregation from CAS stores,
//! without any TUI/rendering dependencies.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use cas_store::{
    AgentStore, EventStore, PromptQueueStore, QueuedPrompt, Reminder, ReminderStore,
    SqliteAgentStore, SqliteEventStore, SqlitePromptQueueStore, SqliteReminderStore,
    SqliteTaskStore, SqliteWorktreeStore, TaskStore, WorktreeStore,
};
use cas_types::{
    Agent, AgentRole, AgentStatus, DependencyType, Event, EventType, Priority, Task, TaskStatus,
    TaskType, WorktreeStatus,
};

use crate::changes::{FileChangeInfo, GitFileStatus, SourceChangesInfo};

/// Record observed activity for the director's per-worker liveness read.
/// The factory daemon calls it (cas-d5ab) when the wake gate declines a
/// delivery because the worker has a tool call in flight, as a queue-job
/// stamp. Call only for observed work, never for a noisy pane, a periodic
/// heartbeat or a delivery attempt alone.
pub fn record_worker_activity(
    cas_dir: &Path,
    agent_id: &str,
    source: &str,
    reason: &str,
) -> anyhow::Result<()> {
    let event = Event::new(
        EventType::WorkerActivity,
        cas_types::EventEntityType::Agent,
        agent_id,
        reason,
    )
    .with_session(agent_id)
    .with_metadata(serde_json::json!({"source": source, "reason": reason}));
    SqliteEventStore::open(cas_dir)?.record(&event)?;
    Ok(())
}

/// Cached store handles to avoid re-opening on every refresh cycle.
///
/// Each `open()` call does path canonicalization + global hashmap lookup.
/// Caching the handles in the caller (e.g., FactoryApp) eliminates that overhead.
pub struct DirectorStores {
    pub task_store: SqliteTaskStore,
    pub event_store: SqliteEventStore,
    pub agent_store: SqliteAgentStore,
    pub worktree_store: Option<SqliteWorktreeStore>,
    pub reminder_store: Option<SqliteReminderStore>,
    /// Best-effort handle for per-agent pending-message counts. Used by the
    /// idle detector to suppress `WorkerIdle` while a worker has unread
    /// messages in the prompt queue (spawn-race fix, cas-afb7).
    pub prompt_queue_store: Option<SqlitePromptQueueStore>,
    /// Canonical id of the factory session's project. When set, every load
    /// through these stores drops tasks whose recorded origin is another
    /// project (cas-0c98, GH #995), matching what `task list` shows.
    pub project_id: Option<String>,
}

impl DirectorStores {
    /// Scope loads through these stores to one project's tasks.
    pub fn with_project_id(mut self, project_id: Option<String>) -> Self {
        self.project_id = project_id;
        self
    }

    /// Open all stores for a CAS directory. Worktree, reminder, and
    /// prompt-queue stores are best-effort (None on failure) since they are
    /// not critical.
    pub fn open(cas_dir: &Path) -> anyhow::Result<Self> {
        Ok(Self {
            task_store: SqliteTaskStore::open(cas_dir)?,
            event_store: SqliteEventStore::open(cas_dir)?,
            agent_store: SqliteAgentStore::open(cas_dir)?,
            worktree_store: SqliteWorktreeStore::open(cas_dir).ok(),
            reminder_store: SqliteReminderStore::open(cas_dir).ok(),
            prompt_queue_store: SqlitePromptQueueStore::open(cas_dir).ok(),
            project_id: None,
        })
    }

    /// Stores on one private connection for a background reader (cas-ee9ab).
    ///
    /// [`Self::open`] shares the process-wide pooled connection, so a full
    /// director load through it holds the in-process connection mutex for its
    /// whole read and every other store call in the process waits. These
    /// stores read through their own WAL connection instead. They run no DDL:
    /// the process opens the schema through the pooled stores first.
    pub fn open_dedicated(cas_dir: &Path) -> anyhow::Result<Self> {
        let conn = cas_store::shared_db::dedicated_connection(&cas_dir.join("cas.db"))?;
        Ok(Self {
            task_store: SqliteTaskStore::with_connection(conn.clone()),
            event_store: SqliteEventStore::with_connection(conn.clone()),
            agent_store: SqliteAgentStore::with_connection(conn.clone()),
            worktree_store: Some(SqliteWorktreeStore::with_connection(conn.clone())),
            reminder_store: Some(SqliteReminderStore::with_connection(conn.clone())),
            prompt_queue_store: Some(SqlitePromptQueueStore::with_connection(conn)),
            project_id: None,
        })
    }
}

/// A summary of a task for display
#[derive(Debug, Clone)]
pub struct TaskSummary {
    pub id: String,
    pub title: String,
    pub status: TaskStatus,
    pub priority: Priority,
    pub assignee: Option<String>,
    pub task_type: TaskType,
    /// Parent epic ID (if this is a subtask)
    pub epic: Option<String>,
    /// The branch that is authoritative for this summary's delivery boundary:
    /// an epic's coordination branch, or a task's declared WorkTarget branch.
    ///
    /// A task-level WorkTarget deliberately wins over its parent epic. The
    /// factory relay must advertise the same destination that close enforces.
    pub branch: Option<String>,
    /// Last-updated timestamp from the task store. Drives recency ordering in
    /// the TASKS panel so the supervisor's current focus surfaces above a
    /// stale, high-subtask-count epic (cas-2fb6). `None` when the source is a
    /// hand-built summary that does not carry timing (e.g. some tests).
    pub updated_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Agent id/name responsible for epic verification (epics only; cas-9fff).
    /// Used to route epic-completion prompts to the owning supervisor instead
    /// of every concurrent factory session's supervisor.
    pub epic_verification_owner: Option<String>,
}

/// Task state carried by an active lease even when the agent currently appears
/// idle to the director.
#[derive(Debug, Clone)]
pub struct ActiveLeaseSummary {
    pub task_id: String,
    pub task_title: String,
    pub task_status: TaskStatus,
    pub close_rejected_reason: Option<String>,
}

/// A summary of an agent for display
#[derive(Debug, Clone)]
pub struct AgentSummary {
    pub id: String,
    pub name: String,
    pub status: AgentStatus,
    /// When this agent registered. Used as the ready/idle-transition baseline
    /// for suppressing a redundant director nudge after supervisor contact.
    pub registered_at: chrono::DateTime<chrono::Utc>,
    pub current_task: Option<String>,
    /// Latest activity (description, timestamp)
    pub latest_activity: Option<(String, chrono::DateTime<chrono::Utc>)>,
    /// Last heartbeat timestamp
    pub last_heartbeat: Option<chrono::DateTime<chrono::Utc>>,
    /// Number of currently delivery-eligible prompt-queue messages addressed
    /// to this agent. Used by the idle detector to suppress `WorkerIdle` when
    /// the worker has unread work it can poll now (spawn race mitigation,
    /// cas-afb7). Rows in a future retry window are excluded.
    pub pending_messages: u32,
    /// Delivery-eligible subset authored by a live supervisor in this factory
    /// session.
    pub pending_supervisor_messages: u32,
    /// Most recent prompt-queue message from this factory session's
    /// supervisor(s), including already-processed rows.
    pub latest_supervisor_message_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Active task lease state, resolved directly from task_leases. This stays
    /// separate from `current_task` because an agent can appear idle while a
    /// task row remains InProgress after a rejected close.
    pub active_lease: Option<ActiveLeaseSummary>,
    /// Configured reasoning effort, parsed from `Agent.metadata["worker_effort"]`
    /// (written at registration time from `CAS_FACTORY_WORKER_EFFORT`, see
    /// `apply_factory_worker_metadata` in `crates/cas-mcp-server/src/daemon.rs`). `None`
    /// when unset (legacy agent, or a role that doesn't carry an effort tier).
    /// Used by the director's stall detector to scale its threshold —
    /// a high/xhigh-effort worker's read-and-think phase routinely runs
    /// longer before producing a checkpoint-class activity event than a
    /// low-effort worker's (cas-09d0).
    pub effort: Option<cas_mux::Effort>,
    /// The agent issued the latest failed QA verdict for a delivery still
    /// awaiting another review round. Suppress idle assignment nudges during
    /// this reviewer handoff gap.
    pub qa_reviewer_between_rounds: bool,
}

/// A group of tasks under an epic
#[derive(Debug, Clone)]
pub struct EpicGroup {
    /// The epic task itself
    pub epic: TaskSummary,
    /// Subtasks belonging to this epic
    pub subtasks: Vec<TaskSummary>,
    /// Whether any subtask is in_progress
    pub has_active: bool,
}

/// Live `worktree_merge` verification dispatch or merge pipeline state for a
/// task (cas-3d12). Carried on [`DirectorData`] so Director merge/ready alerts
/// report the live pipeline state and route through `factory action=worktree_merge`
/// instead of emitting manual `gh pr create` / `gh pr merge` instructions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergePipelineState {
    /// A verification dispatch is active (`pending` or `claimed`), optionally
    /// with a `worktree_merge` already queued on its verdict (`queued_on_verdict`).
    VerificationDispatchActive {
        dispatch_id: String,
        state: cas_types::VerificationDispatchState,
        queued_on_verdict: bool,
    },
    /// A verification dispatch resolved with a verdict (`approved`, `rejected`,
    /// `supervisor_call`, `error`, `skipped`, or `pending`/unknown).
    VerificationDispatchResolved {
        dispatch_id: String,
        verdict: Option<cas_types::VerificationStatus>,
    },
    /// A verification dispatch timed out without a verdict.
    VerificationDispatchTimedOut {
        dispatch_id: String,
    },
    /// An active or held `worktree_merge` pipeline record exists (e.g. merge
    /// receipt `preparing` / `queued_on_verdict` / `held` / `merged`, armed
    /// `merge-ci-retries`, or a `landing-candidates` entry).
    MergeInFlight {
        state: String,
        detail: Option<String>,
    },
}

impl MergePipelineState {
    /// Whether this pipeline state represents a merge already in flight or
    /// queued for automatic landing.
    pub fn is_merge_in_flight(&self) -> bool {
        match self {
            Self::VerificationDispatchActive {
                queued_on_verdict: true,
                ..
            } => true,
            Self::MergeInFlight { state, .. } => matches!(
                state.as_str(),
                "preparing"
                    | "queued_on_verdict"
                    | "held"
                    | "merged"
                    | "ci_pending_retry_armed"
                    | "landing_candidate_admitted"
            ),
            _ => false,
        }
    }
}

/// Whether a merge is already in flight or landed for `task`.
pub fn task_merge_in_flight(cas_dir: &Path, task: &Task) -> bool {
    matches!(task_merge_activity(cas_dir, task), MergeActivity::InFlight)
}

pub enum MergeActivity {
    InFlight,
    StalledPreparation(String),
    /// cas-dab0755f: the delivery's newest merge receipt, which no live
    /// process owns: held, refused, interrupted and so on.
    Ended(MergeOutcome),
    Idle,
}

/// The final receipt of a `worktree_merge`, as its caller saw it.
#[derive(Debug, Clone)]
pub struct MergeOutcome {
    pub receipt: String,
    pub state: String,
    /// The refusal's structured data, or `Null`.
    pub data: serde_json::Value,
    pub message: String,
    pub at: chrono::DateTime<chrono::Utc>,
}

/// Keep a stale hold available for diagnosis without giving it ownership
/// of the merge or masking a live retry or landing candidate.
pub fn task_merge_activity(cas_dir: &Path, task: &Task) -> MergeActivity {
    merge_activity(cas_dir, task, std::time::SystemTime::now().checked_sub(RECEIPT_REFRESH_WINDOW))
}

/// [`task_merge_activity`] reading every merge receipt of the task's current
/// delivery cycle, not only the refresh window's, so an old unretried hold
/// still reads as held (cas-dab0755f).
pub fn task_merge_activity_in_cycle(cas_dir: &Path, task: &Task) -> MergeActivity {
    let since = task.deliverables.published_delivery.as_ref()
        .map(|published| std::time::SystemTime::from(published.observed_at - chrono::Duration::seconds(1)));
    merge_activity(cas_dir, task, Some(since.unwrap_or(std::time::UNIX_EPOCH)))
}

fn merge_activity(cas_dir: &Path, task: &Task, since: Option<std::time::SystemTime>) -> MergeActivity {
    if task.is_terminal() {
        return MergeActivity::Idle;
    }
    if task.deliverables.green_merge_commit.is_some() && !task.deliverables.merge_conflicted {
        return MergeActivity::InFlight;
    }
    let mut pipelines = load_merge_pipelines(cas_dir, std::slice::from_ref(task), since);
    if pipelines.states.get(&task.id).is_some_and(MergePipelineState::is_merge_in_flight) {
        MergeActivity::InFlight
    } else if let Some(receipt) = pipelines.stalled.remove(&task.id) {
        MergeActivity::StalledPreparation(receipt)
    } else if let Some(outcome) = pipelines.ended.remove(&task.id) {
        MergeActivity::Ended(outcome)
    } else {
        MergeActivity::Idle
    }
}

/// Whether a merge is already in flight or landed for `task_id`.
pub fn task_id_merge_in_flight(cas_dir: &Path, task_id: &str) -> bool {
    if let Ok(tasks) = SqliteTaskStore::open(cas_dir)
        && let Ok(task) = tasks.get(task_id)
    {
        return task_merge_in_flight(cas_dir, &task);
    }
    !task_id.is_empty()
        && task_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && cas_dir
            .join(cas_store::MERGE_CI_RETRY_DIR)
            .join(format!("{task_id}.json"))
            .is_file()
}

/// Data for the director panel
#[derive(Debug, Clone)]
pub struct DirectorData {
    /// Ready tasks (open, not blocked)
    pub ready_tasks: Vec<TaskSummary>,
    /// In-progress tasks
    pub in_progress_tasks: Vec<TaskSummary>,
    /// Epic tasks (for tracking epic status)
    pub epic_tasks: Vec<TaskSummary>,
    /// Active agents
    pub agents: Vec<AgentSummary>,
    /// Recent activity events
    pub activity: Vec<Event>,
    /// Map of agent ID to name
    pub agent_id_to_name: HashMap<String, String>,
    /// Git changes by source (main repo + worktrees)
    pub changes: Vec<SourceChangesInfo>,
    /// Whether git changes have been loaded (for lazy loading)
    pub git_loaded: bool,
    /// Pending reminders (across all supervisors in this session)
    pub reminders: Vec<Reminder>,
    /// Count of closed subtasks per epic (epic_id -> closed_count)
    pub epic_closed_counts: HashMap<String, usize>,
    /// Ids of tasks whose explicit `requires_start` prerequisites are still
    /// open. `task action=start` refuses these, so nothing that recommends an
    /// assignment may name them (cas-6577). The factory app adds the ready
    /// tasks staffing refuses for a dead epic lane, and, while the supervisor
    /// stands alone, those that await a decision (cas-979c).
    pub start_gated_task_ids: HashSet<String>,
    /// Live `worktree_merge` verification dispatch or merge pipeline state
    /// keyed by task id (cas-3d12).
    pub merge_pipeline_states: HashMap<String, MergePipelineState>,
}

impl DirectorData {
    /// Load data from CAS stores
    ///
    /// # Arguments
    /// * `cas_dir` - Path to the CAS directory
    /// * `worktree_root` - Optional path to the worktree directory for factory workers
    pub fn load(cas_dir: &Path, worktree_root: Option<&Path>) -> anyhow::Result<Self> {
        Self::load_with_git(cas_dir, worktree_root, true)
    }

    /// Fast load without git changes (for initial startup)
    ///
    /// Git changes are loaded lazily on first refresh to speed up daemon startup.
    pub fn load_fast(cas_dir: &Path) -> anyhow::Result<Self> {
        Self::load_with_git(cas_dir, None, false)
    }

    /// Load data with optional git change collection.
    ///
    /// This allows callers to refresh CAS data frequently while throttling expensive git ops.
    pub fn load_with_git(
        cas_dir: &Path,
        worktree_root: Option<&Path>,
        load_git: bool,
    ) -> anyhow::Result<Self> {
        Self::load_with_stores(cas_dir, worktree_root, load_git, None)
    }

    /// Refresh only git changes while preserving already-loaded task/agent/activity data.
    pub fn refresh_git_changes(
        &mut self,
        cas_dir: &Path,
        worktree_root: Option<&Path>,
    ) -> anyhow::Result<()> {
        self.changes = load_all_git_changes(cas_dir, worktree_root, &self.agent_id_to_name, None)?;
        self.git_loaded = true;
        Ok(())
    }

    /// Load git changes for `agent_id_to_name` without touching any other
    /// field, so a background reader can compute them and the owner can swap
    /// them in (cas-ee9ab).
    pub fn load_git_changes_with_stores(
        cas_dir: &Path,
        worktree_root: Option<&Path>,
        agent_id_to_name: &HashMap<String, String>,
        stores: Option<&DirectorStores>,
    ) -> anyhow::Result<Vec<SourceChangesInfo>> {
        let wt_store = stores.and_then(|s| s.worktree_store.as_ref());
        load_all_git_changes(cas_dir, worktree_root, agent_id_to_name, wt_store)
    }

    /// Refresh only git changes using cached stores.
    pub fn refresh_git_changes_with_stores(
        &mut self,
        cas_dir: &Path,
        worktree_root: Option<&Path>,
        stores: Option<&DirectorStores>,
    ) -> anyhow::Result<()> {
        let wt_store = stores.and_then(|s| s.worktree_store.as_ref());
        self.changes =
            load_all_git_changes(cas_dir, worktree_root, &self.agent_id_to_name, wt_store)?;
        self.git_loaded = true;
        Ok(())
    }

    /// Load data scoped to one project: tasks whose recorded origin is a
    /// different project are left out, so no director surface (stall and
    /// idle nudges, epic focus, the TASKS panel) offers another project's
    /// work to this factory session (cas-0c98, GH #995). Tasks without an
    /// origin stay, as they do in `task list`. `None` loads every task.
    pub fn load_for_project(
        cas_dir: &Path,
        worktree_root: Option<&Path>,
        load_git: bool,
        project_id: Option<&str>,
    ) -> anyhow::Result<Self> {
        Self::load_with_stores_for_project(cas_dir, worktree_root, load_git, None, project_id)
    }

    /// Load data with configurable options and optional cached stores.
    ///
    /// When `stores` is provided, uses the cached handles instead of re-opening,
    /// and scopes tasks to the stores' `project_id` when one is set.
    pub fn load_with_stores(
        cas_dir: &Path,
        worktree_root: Option<&Path>,
        load_git: bool,
        stores: Option<&DirectorStores>,
    ) -> anyhow::Result<Self> {
        let project_id = stores.and_then(|stores| stores.project_id.as_deref());
        Self::load_with_stores_for_project(cas_dir, worktree_root, load_git, stores, project_id)
    }

    /// [`Self::load_with_stores`] with an explicit project scope.
    pub fn load_with_stores_for_project(
        cas_dir: &Path,
        worktree_root: Option<&Path>,
        load_git: bool,
        stores: Option<&DirectorStores>,
        project_id: Option<&str>,
    ) -> anyhow::Result<Self> {
        // Use cached stores or open fresh ones
        let owned_task;
        let task_store: &SqliteTaskStore = if let Some(s) = stores {
            &s.task_store
        } else {
            owned_task = SqliteTaskStore::open(cas_dir)?;
            &owned_task
        };
        // Atomically load tasks + parent-child deps in a single lock hold to prevent
        // read skew where a task exists but its epic link is invisible (causes panel flicker)
        let (mut tasks, parent_child_deps, start_gated_task_ids) =
            task_store.list_heads_with_parent_deps_and_start_gates()?;
        if let Some(project_id) = project_id {
            tasks.retain(|task| task_in_project(task, project_id));
        }
        let blocks_dependencies = task_store.list_dependencies(Some(DependencyType::Blocks))?;

        let task_by_id: HashMap<String, &Task> =
            tasks.iter().map(|task| (task.id.clone(), task)).collect();

        // Build map: child_id -> parent_epic_id
        let mut child_to_epic: HashMap<String, String> = parent_child_deps
            .iter()
            .map(|dep| (dep.from_id.clone(), dep.to_id.clone()))
            .collect();
        // A direct Epic -> Gate Blocks edge is also an active completion
        // obligation for that epic. Keep it in the same active-task snapshot
        // so both completion events and actionable-state prompts wait for it.
        for dependency in &blocks_dependencies {
            let epic = task_by_id.get(&dependency.from_id);
            let gate = task_by_id.get(&dependency.to_id);
            if epic.is_some_and(|task| task.task_type == TaskType::Epic)
                && gate.is_some_and(|task| task.task_type == TaskType::Gate)
            {
                child_to_epic.insert(dependency.to_id.clone(), dependency.from_id.clone());
            }
        }

        // Helper to convert Task to TaskSummary with epic relationship
        let to_summary = |t: &Task| -> TaskSummary {
            TaskSummary {
                id: t.id.clone(),
                title: t.title.clone(),
                status: t.status,
                priority: t.priority,
                assignee: t.assignee.clone(),
                task_type: t.task_type,
                epic: child_to_epic.get(&t.id).cloned(),
                // The shared resolver keeps renamed lanes current without
                // confusing an epic's integration base with its live lane.
                branch: if t.task_type == TaskType::Epic {
                    t.effective_epic_branch().map(str::to_string).or_else(|| {
                        t.deliverables.work_target.as_ref()
                            .map(|target| target.target_branch.clone())
                    })
                } else {
                    t.deliverables
                        .work_target
                        .as_ref()
                        .map(|target| target.target_branch.clone())
                        .or_else(|| t.branch.clone())
                },
                updated_at: Some(t.updated_at),
                epic_verification_owner: t.epic_verification_owner.clone(),
            }
        };

        // Single pass: partition tasks into ready, in_progress, epic, and count closed per epic
        let mut ready_tasks: Vec<TaskSummary> = Vec::new();
        let mut in_progress_tasks: Vec<TaskSummary> = Vec::new();
        let mut epic_tasks: Vec<TaskSummary> = Vec::new();
        let mut epic_closed_counts: HashMap<String, usize> = HashMap::new();

        for task in &tasks {
            if task.task_type == TaskType::Epic {
                epic_tasks.push(to_summary(task));
            } else {
                match task.status {
                    TaskStatus::Open | TaskStatus::Blocked => {
                        ready_tasks.push(to_summary(task));
                    }
                    TaskStatus::InProgress => {
                        in_progress_tasks.push(to_summary(task));
                    }
                    TaskStatus::Closed => {
                        if task.counts_as_delivered()
                            && let Some(epic_id) = child_to_epic.get(&task.id)
                        {
                            *epic_closed_counts.entry(epic_id.clone()).or_insert(0) += 1;
                        }
                    }
                    TaskStatus::Cancelled => {
                        // Terminal but intentionally not delivered. Keep it out
                        // of both active queues and delivered child counts.
                    }
                    // cas-8d5b: worker work is done, but the factory branch
                    // is waiting on supervisor merge. Keep it visible in the
                    // waiting/active panel without treating it as worker-
                    // actionable ready work.
                    TaskStatus::AwaitingMerge => {
                        in_progress_tasks.push(to_summary(task));
                    }
                }
            }
        }

        // Load recent activity first (needed for agent latest_activity)
        let owned_event;
        let event_store: &SqliteEventStore = if let Some(s) = stores {
            &s.event_store
        } else {
            owned_event = SqliteEventStore::open(cas_dir)?;
            &owned_event
        };
        let activity = event_store.list_recent(50)?; // Bounded panel feed, not health evidence

        // Load agents
        let owned_agent;
        let agent_store: &SqliteAgentStore = if let Some(s) = stores {
            &s.agent_store
        } else {
            owned_agent = SqliteAgentStore::open(cas_dir)?;
            &owned_agent
        };
        let factory_session = std::env::var("CAS_FACTORY_SESSION").ok();
        let (agents_list, foreign_agents): (Vec<_>, Vec<_>) =
            AgentStore::list(agent_store, None)?
                .into_iter()
                .partition(|a| a.visible_to_factory_session(factory_session.as_deref()));

        // cas-1829: the event store is project-wide. Keep ACTIVITY and the
        // per-agent status line to this factory session's agents.
        let activity = retain_factory_session_events(activity, &agents_list, &foreign_agents);
        // The panel feed is bounded; health evidence must not be. Query each
        // subject directly so a busy fleet cannot evict another worker's work.
        let mut agent_latest_activity = HashMap::new();
        for agent in &agents_list {
            if let Some(event) = event_store.latest_worker_activity(&agent.id, &agent.name)? {
                agent_latest_activity.insert(agent.id.clone(), (event.summary, event.created_at));
            }
        }
        let mut close_rejections: HashMap<(String, String), String> = HashMap::new();
        for event in &activity {
            if event.event_type != EventType::WorkerVerificationBlocked {
                continue;
            }
            let Some(session_id) = event.session_id.as_ref() else {
                continue;
            };
            let Some(metadata) = event.metadata.as_ref() else {
                continue;
            };
            if metadata
                .get("close_rejected")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                if let Some(task_id) = metadata.get("task_id").and_then(|v| v.as_str()) {
                    let reason = metadata
                        .get("reason")
                        .and_then(|v| v.as_str())
                        .unwrap_or(event.summary.as_str())
                        .to_string();
                    close_rejections
                        .entry((session_id.clone(), task_id.to_string()))
                        .or_insert(reason);
                }
            }
        }


        // Compute per-agent delivery-eligible message counts (best-effort,
        // non-fatal).
        // These are used by the idle detector to suppress `WorkerIdle` when a
        // freshly spawned worker has unread messages waiting in the queue before
        // it has had a chance to poll them (spawn race fix, cas-afb7). A row in
        // a future retry window does not suppress idle: repeated delivery
        // failures are themselves evidence that the worker needs attention.
        let agent_names_for_pq: Vec<&str> = agents_list.iter().map(|a| a.name.as_str()).collect();
        let supervisor_sources: Vec<&str> = agents_list
            .iter()
            .filter(|a| a.role == AgentRole::Supervisor)
            .flat_map(|a| [a.name.as_str(), a.id.as_str()])
            .collect();
        let pending_msgs: Vec<QueuedPrompt> =
            if let Some(pq) = stores.and_then(|s| s.prompt_queue_store.as_ref()) {
                pq.peek_for_targets(&agent_names_for_pq, factory_session.as_deref(), 500)
                    .unwrap_or_default()
            } else {
                SqlitePromptQueueStore::open(cas_dir)
                    .ok()
                    .and_then(|pq| {
                        pq.peek_for_targets(&agent_names_for_pq, factory_session.as_deref(), 500)
                            .ok()
                    })
                    .unwrap_or_default()
            };
        let mut pending_counts: HashMap<String, u32> = HashMap::new();
        let mut pending_supervisor_counts: HashMap<String, u32> = HashMap::new();
        for msg in pending_msgs {
            let target = msg.target;
            if supervisor_sources.contains(&msg.source.as_str()) {
                *pending_supervisor_counts.entry(target.clone()).or_insert(0) += 1;
            }
            *pending_counts.entry(target).or_insert(0) += 1;
        }
        let latest_supervisor_messages =
            if let Some(pq) = stores.and_then(|s| s.prompt_queue_store.as_ref()) {
                pq.latest_created_at_for_targets_from_sources(
                    &supervisor_sources,
                    &agent_names_for_pq,
                    factory_session.as_deref(),
                )
                .unwrap_or_default()
            } else {
                SqlitePromptQueueStore::open(cas_dir)
                    .ok()
                    .and_then(|pq| {
                        pq.latest_created_at_for_targets_from_sources(
                            &supervisor_sources,
                            &agent_names_for_pq,
                            factory_session.as_deref(),
                        )
                        .ok()
                    })
                    .unwrap_or_default()
            };

        // Rejection reopens a delivery to Open while its implementer fixes it.
        // Only non-terminal deliveries below the QA limit leave reviewers
        // between rounds. Read the task IDs in one bounded store query;
        // store errors fail open.
        let active_qa_task_ids = tasks
            .iter()
            .filter(|task| !task.is_terminal())
            .map(|task| task.id.clone())
            .collect::<Vec<_>>();
        let qa_max_rounds = qa_reviewer_round_limit(cas_dir);
        let qa_reviewer_ids =
            cas_store::latest_failed_qa_reviewers(cas_dir, &active_qa_task_ids)
                .unwrap_or_default()
                .into_values()
                .filter(|(_, round)| *round < qa_max_rounds)
                .map(|(reviewer, _)| reviewer)
                .collect::<HashSet<_>>();
        let merge_pipeline_states = load_merge_pipeline_states(cas_dir, &tasks);

        let mut agent_id_to_name = HashMap::new();
        let agents: Vec<AgentSummary> = agents_list
            .into_iter()
            // Factory-relevant agents only. cas-e98e: also keep Stale rows
            // whose registered PID is still live so FACTORY does not show
            // "not registered" for a mid-turn agent that lost its heartbeat
            // (same dual-signal as worker_status process-alive suppress).
            .filter(|a| {
                let role_ok = a.role == AgentRole::Supervisor
                    || a.role == AgentRole::Worker
                    || a.role == AgentRole::Director;
                if !role_ok {
                    return false;
                }
                match a.status {
                    AgentStatus::Active | AgentStatus::Idle => true,
                    AgentStatus::Stale => a.pid.is_some_and(recorded_pid_alive),
                    _ => false,
                }
            })
            .map(|a| {
                agent_id_to_name.insert(a.id.clone(), a.name.clone());
                let current_task = tasks
                    .iter()
                    .rev()
                    .find(|task| {
                        task.status == TaskStatus::InProgress
                            && cas_types::task_assignee_matches(task.assignee.as_deref(), &a.id, &a.name)
                    })
                    .map(|task| task.id.clone());
                let latest_activity = agent_latest_activity.get(&a.id).cloned();
                let pending_messages = pending_counts.get(&a.name).copied().unwrap_or(0);
                let pending_supervisor_messages =
                    pending_supervisor_counts.get(&a.name).copied().unwrap_or(0);
                let latest_supervisor_message_at = latest_supervisor_messages.get(&a.name).copied();
                let qa_reviewer_between_rounds =
                    qa_reviewer_ids.contains(&a.id) || qa_reviewer_ids.contains(&a.name);
                let effort = a
                    .metadata
                    .get("worker_effort")
                    .and_then(|s| s.parse::<cas_mux::Effort>().ok());
                // cas-627f: `list_agent_leases` returns only status='active'
                // rows, but `park_task_awaiting_merge` (cas-8d5b) deliberately
                // RELEASES the worker's lease as part of parking — so the
                // one-task gate doesn't block the worker's next `task start`.
                // That means a parked AwaitingMerge task can never be found
                // via the lease table once parked, which made the flagship
                // close-rejected `WorkerIdle` notification unreachable
                // (confirmed P1, docs/reviews/2026-07-07-cas-b646-epic.md).
                // Fall back to resolving by assignee + AwaitingMerge status
                // directly from the task table — `park_task_awaiting_merge`
                // preserves `assignee`, so this is a reliable second source
                // for exactly the one status the lease table can't carry.
                let active_lease = agent_store
                    .list_agent_leases(&a.id)
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|lease| task_by_id.get(&lease.task_id).copied())
                    .find(|task| {
                        task.deliverables.integration_batch.is_none() && matches!(
                            task.status,
                            TaskStatus::InProgress | TaskStatus::AwaitingMerge
                        )
                    })
                    .or_else(|| {
                        tasks.iter().find(|task| {
                            task.status == TaskStatus::AwaitingMerge
                                && task.deliverables.integration_batch.is_none()
                                && cas_types::task_assignee_matches(task.assignee.as_deref(), &a.id, &a.name)
                        })
                    })
                    .map(|task| ActiveLeaseSummary {
                        task_id: task.id.clone(),
                        task_title: task.title.clone(),
                        task_status: task.status,
                        // cas-d49a: a MERGE REQUIRED rejection always parks
                        // the task (cas-6883). Off AwaitingMerge, a merge or
                        // reopen has replaced that gate; do not quote it.
                        close_rejected_reason: close_rejections
                            .get(&(a.id.clone(), task.id.clone()))
                            .filter(|reason| {
                                task.status == TaskStatus::AwaitingMerge
                                    || !reason.starts_with("MERGE REQUIRED")
                            })
                            .cloned(),
                    });
                // Surface process-alive Stale rows as Active so icons/counts
                // match worker_status dual-signal (cas-e98e).
                let display_status =
                    if a.status == AgentStatus::Stale && a.pid.is_some_and(recorded_pid_alive) {
                        AgentStatus::Active
                    } else {
                        a.status
                    };
                AgentSummary {
                    id: a.id,
                    name: a.name,
                    status: display_status,
                    registered_at: a.registered_at,
                    current_task,
                    latest_activity,
                    last_heartbeat: Some(a.last_heartbeat),
                    pending_messages,
                    pending_supervisor_messages,
                    latest_supervisor_message_at,
                    active_lease,
                    effort,
                    qa_reviewer_between_rounds,
                }
            })
            .collect();

        // Trim activity to 20 for display
        let activity: Vec<Event> = activity.into_iter().take(20).collect();

        // Load git changes (optionally skip for fast startup)
        let worktree_store_ref = stores.and_then(|s| s.worktree_store.as_ref());
        let (changes, git_loaded) = if load_git {
            let changes = load_all_git_changes(
                cas_dir,
                worktree_root,
                &agent_id_to_name,
                worktree_store_ref,
            )?;
            (changes, true)
        } else {
            (Vec::new(), false)
        };

        // Load pending + recently fired reminders (best-effort, non-fatal)
        let reminders = if let Some(store) = stores.and_then(|s| s.reminder_store.as_ref()) {
            load_reminders(store)
        } else {
            SqliteReminderStore::open(cas_dir)
                .map(|store| {
                    store.init().ok();
                    load_reminders(&store)
                })
                .unwrap_or_default()
        };

        Ok(Self {
            ready_tasks,
            in_progress_tasks,
            epic_tasks,
            agents,
            activity,
            agent_id_to_name,
            changes,
            git_loaded,
            reminders,
            epic_closed_counts,
            start_gated_task_ids,
            merge_pipeline_states,
        })
    }

    /// Get all tasks (in_progress + ready) grouped by epic
    ///
    /// Returns (epic_groups, standalone_tasks) where:
    /// - epic_groups: Tasks grouped under their parent epic
    /// - standalone_tasks: Tasks without a parent epic
    pub fn tasks_by_epic(&self) -> (Vec<EpicGroup>, Vec<TaskSummary>) {
        // Build a map of epic_id -> subtasks
        let mut epic_subtasks: HashMap<String, Vec<TaskSummary>> = HashMap::new();
        let mut standalone: Vec<TaskSummary> = Vec::new();

        // Collect all tasks (in_progress first, then ready)
        for task in self.in_progress_tasks.iter().chain(self.ready_tasks.iter()) {
            if let Some(epic_id) = &task.epic {
                epic_subtasks
                    .entry(epic_id.clone())
                    .or_default()
                    .push(task.clone());
            } else {
                standalone.push(task.clone());
            }
        }

        // Build epic groups from epic_tasks
        let mut groups: Vec<EpicGroup> = self
            .epic_tasks
            .iter()
            .filter_map(|epic| {
                let subtasks = epic_subtasks.remove(&epic.id).unwrap_or_default();
                // Only include epics that have subtasks in the current view
                if subtasks.is_empty() {
                    return None;
                }
                let has_active = subtasks.iter().any(|t| t.status == TaskStatus::InProgress);
                Some(EpicGroup {
                    epic: epic.clone(),
                    subtasks,
                    has_active,
                })
            })
            .collect();

        // Sort groups by recency of activity so the supervisor's CURRENT focus
        // surfaces at the top of the panel, rather than a stale epic that merely
        // happens to carry more subtasks or a higher static priority (cas-2fb6).
        //
        // Recency = newest `updated_at` across the epic row and its subtasks.
        // This naturally follows focus: starting/closing/noting a subtask bumps
        // its `updated_at`, so the panel re-sorts within one refresh. Ties fall
        // back to the historical ordering (active-first, then epic priority,
        // then id) so single-epic and timing-less (test) data are unaffected.
        groups.sort_by(|a, b| {
            group_recency(b)
                .cmp(&group_recency(a))
                .then_with(|| a.has_active.cmp(&b.has_active).reverse())
                .then_with(|| a.epic.priority.0.cmp(&b.epic.priority.0))
                .then_with(|| a.epic.id.cmp(&b.epic.id))
        });

        // Standalone tasks: most-recently-updated first, then by priority, then
        // id, so a freshly-touched standalone task is not buried under older
        // ones either.
        standalone.sort_by(|a, b| {
            a.updated_at
                .cmp(&b.updated_at)
                .reverse()
                .then_with(|| a.priority.0.cmp(&b.priority.0))
                .then_with(|| a.id.cmp(&b.id))
        });

        (groups, standalone)
    }

    /// Epics that are live enough to appear in an unfocused factory overview.
    ///
    /// A residual Open child must never resurrect a terminal parent epic in a
    /// pane. Conversely, an Open/InProgress epic remains useful orientation
    /// even before its first child has been created, so it is retained with an
    /// empty subtask list.
    pub fn live_epic_groups(&self) -> Vec<EpicGroup> {
        let (groups, _) = self.tasks_by_epic();
        let mut grouped: HashMap<String, EpicGroup> = groups
            .into_iter()
            .map(|group| (group.epic.id.clone(), group))
            .collect();

        let mut live_groups: Vec<EpicGroup> = self
            .epic_tasks
            .iter()
            .filter(|epic| matches!(epic.status, TaskStatus::Open | TaskStatus::InProgress))
            .map(|epic| {
                grouped.remove(&epic.id).unwrap_or_else(|| EpicGroup {
                    epic: epic.clone(),
                    subtasks: Vec::new(),
                    has_active: false,
                })
            })
            .collect();

        live_groups.sort_by(|a, b| {
            group_recency(b)
                .cmp(&group_recency(a))
                .then_with(|| a.has_active.cmp(&b.has_active).reverse())
                .then_with(|| a.epic.priority.0.cmp(&b.epic.priority.0))
                .then_with(|| a.epic.id.cmp(&b.epic.id))
        });

        live_groups
    }

    /// Whether an Open task belongs in the FACTORY queue counter.
    ///
    /// Standalone tasks are queueable on their own. Epic children require a
    /// currently live parent; this prevents stale child rows from a Closed or
    /// Cancelled epic inflating the actionable queue.
    pub fn is_live_queue_task(&self, task: &TaskSummary) -> bool {
        task.status == TaskStatus::Open
            && task.epic.as_ref().is_none_or(|epic_id| {
                self.epic_tasks.iter().any(|epic| {
                    epic.id == *epic_id
                        && matches!(epic.status, TaskStatus::Open | TaskStatus::InProgress)
                })
            })
    }
}

/// Keep only the events that belong to this factory session (cas-1829).
///
/// The event store is project-wide, so it also holds events from other
/// factory sessions in the same project and from anything else that wrote to
/// this `.cas` (for example a test whose pre-push hook inherited the operator's
/// `CAS_ROOT`). An event is dropped only when it is positively foreign:
///
/// - a `WorkerPushBlocked` event names its worker in `entity_id` (the guard
///   records `CAS_AGENT_NAME`), so it is kept only when that worker is one of
///   `session_agents`;
/// - any other event is dropped when its `session_id` belongs to a registered
///   agent outside this session (`foreign_agents`).
///
/// Events with no session, or with a session id that matches no registered
/// agent (system events, harness sessions whose id differs from the agent
/// id), are kept.
pub(crate) fn retain_factory_session_events(
    activity: Vec<Event>,
    session_agents: &[Agent],
    foreign_agents: &[Agent],
) -> Vec<Event> {
    let session_names: HashSet<&str> = session_agents.iter().map(|a| a.name.as_str()).collect();
    let foreign_sessions: HashSet<&str> = foreign_agents
        .iter()
        .flat_map(|a| std::iter::once(a.id.as_str()).chain(a.cc_session_id.as_deref()))
        .collect();
    activity
        .into_iter()
        .filter(|event| {
            if event.event_type == EventType::WorkerPushBlocked {
                return session_names.contains(event.entity_id.as_str());
            }
            !event
                .session_id
                .as_deref()
                .is_some_and(|session| foreign_sessions.contains(session))
        })
        .collect()
}

/// Newest `updated_at` across an epic group (the epic row and all of its
/// subtasks). Used to order the TASKS panel by recency of activity so the
/// supervisor's current focus stays on top (cas-2fb6). Returns `None` only when
/// neither the epic nor any subtask carries timing information, in which case
/// the caller falls back to the historical active-first/priority ordering.
fn group_recency(group: &EpicGroup) -> Option<chrono::DateTime<chrono::Utc>> {
    std::iter::once(group.epic.updated_at)
        .chain(group.subtasks.iter().map(|t| t.updated_at))
        .flatten()
        .max()
}

/// Load pending + recently fired reminders from a reminder store.
/// cas-0c98 (GH #995): a task belongs to the session's project unless its
/// recorded origin names a different one — the same rule `task list` uses to
/// hide foreign-origin rows.
pub fn task_in_project(task: &Task, project_id: &str) -> bool {
    task.origin_project
        .as_deref()
        .is_none_or(|origin| origin == project_id)
}

// QA dispatch migrates legacy project settings to TOML before opening a round.
// Keep this aggregation read-only and use the dispatch default when settings
// are unavailable, without depending on the CLI's Config type.
fn qa_reviewer_round_limit(cas_dir: &Path) -> u32 {
    cas_types::fs_stamp::read_cached_text(&cas_dir.join("config.toml"))
        .ok()
        .and_then(|text| toml::from_str::<toml::Value>(&text).ok())
        .and_then(|config| config.get("qa")?.get("max_rounds")?.as_integer())
        .and_then(|rounds| u32::try_from(rounds).ok())
        .unwrap_or(3)
        .max(1)
}

fn load_reminders(store: &SqliteReminderStore) -> Vec<Reminder> {
    let init_result = store.init();
    if init_result.is_err() {
        return Vec::new();
    }
    let mut all = store.list_all_pending().unwrap_or_default();
    // cas-c5ab: a held worker's suspended reminders stay visible as held.
    all.extend(store.list_suspended(None).unwrap_or_default());
    all.extend(store.list_recently_fired(60).unwrap_or_default());
    all
}

/// Load live `worktree_merge` verification dispatch and merge pipeline states
/// for non-terminal tasks (cas-3d12). Read-only and bounded so director
/// snapshots stay within their refresh budget even on long-lived stores.
fn load_merge_pipeline_states(cas_dir: &Path, tasks: &[Task]) -> HashMap<String, MergePipelineState> {
    load_merge_pipelines(cas_dir, tasks, std::time::SystemTime::now().checked_sub(RECEIPT_REFRESH_WINDOW)).states
}

/// A large receipt directory is read only through `.active` pointers touched
/// this recently, so a refresh stays sub-millisecond.
const RECEIPT_REFRESH_WINDOW: std::time::Duration = std::time::Duration::from_secs(6 * 3600);

#[derive(Default)]
struct MergePipelines {
    states: HashMap<String, MergePipelineState>,
    stalled: HashMap<String, String>,
    ended: HashMap<String, MergeOutcome>,
}

fn load_merge_pipelines(cas_dir: &Path, tasks: &[Task], since: Option<std::time::SystemTime>) -> MergePipelines {
    let active_tasks: HashMap<&str, &Task> = tasks
        .iter()
        .filter(|task| !task.is_terminal() && task.task_type != TaskType::Epic)
        .map(|task| (task.id.as_str(), task))
        .collect();
    if active_tasks.is_empty() {
        return MergePipelines::default();
    }
    let task_ids: Vec<String> = active_tasks.keys().map(|id| (*id).to_string()).collect();
    let mut states = HashMap::new();
    let mut invalidated_at: HashMap<String, chrono::DateTime<chrono::Utc>> = HashMap::new();

    // 1. Live verification dispatches + bound verdicts from SQLite (read-only).
    let queued_dir = cas_dir.join("verification-queued-merges");
    for (task_id, (dispatch_id, state, verdict, boundary_at)) in
        cas_store::latest_verification_dispatch_states(cas_dir, &task_ids).unwrap_or_default()
    {
        let pipeline = match state {
            cas_types::VerificationDispatchState::Pending
            | cas_types::VerificationDispatchState::Claimed => {
                let queued_on_verdict = queued_dir.join(&dispatch_id).exists()
                    || queued_dir.join(format!("{dispatch_id}.claimed")).exists();
                MergePipelineState::VerificationDispatchActive {
                    dispatch_id,
                    state,
                    queued_on_verdict,
                }
            }
            cas_types::VerificationDispatchState::TimedOut => {
                MergePipelineState::VerificationDispatchTimedOut { dispatch_id }
            }
            cas_types::VerificationDispatchState::Resolved => {
                MergePipelineState::VerificationDispatchResolved {
                    dispatch_id,
                    verdict,
                }
            }
            cas_types::VerificationDispatchState::Invalidated => {
                if let Some(at) = boundary_at {
                    invalidated_at.insert(task_id, at);
                }
                continue;
            }
        };
        states.insert(task_id, pipeline);
    }

    // 2. Rejected pre-merge repair still sitting on the rejected anchor.
    for (task_id, task) in &active_tasks {
        if states.contains_key(*task_id) {
            continue;
        }
        if let Some(repair) = &task.deliverables.premerge_repair
            && task.deliverables.factory_branch_anchor.as_deref()
                == Some(repair.rejected_anchor.as_str())
        {
            states.insert(
                (*task_id).to_string(),
                MergePipelineState::VerificationDispatchResolved {
                    dispatch_id: repair.dispatch_id.clone(),
                    verdict: Some(cas_types::VerificationStatus::Rejected),
                },
            );
        }
    }

    let accepts_live_merge = |states: &HashMap<String, MergePipelineState>, id: &str| {
        !states.contains_key(id)
            || matches!(
                states.get(id),
                Some(MergePipelineState::VerificationDispatchResolved {
                    verdict: Some(cas_types::VerificationStatus::Approved),
                    ..
                })
            )
    };

    // 3. Armed merge CI retries (O(1) stat per remaining task, bound to current anchor).
    let retry_dir = cas_dir.join(cas_store::MERGE_CI_RETRY_DIR);
    for (task_id, task) in &active_tasks {
        if !accepts_live_merge(&states, task_id) {
            continue;
        }
        let path = retry_dir.join(format!("{task_id}.json"));
        if !path.is_file() {
            continue;
        }
        let parsed = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
        if let Some(sha) = parsed
            .as_ref()
            .and_then(|value| value.get("sha"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            && task
                .deliverables
                .factory_branch_anchor
                .as_deref()
                .is_some_and(|anchor| anchor != sha)
        {
            continue;
        }
        let detail = parsed.and_then(|value| {
            value
                .get("gate_hold")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
        states.insert(
            (*task_id).to_string(),
            MergePipelineState::MergeInFlight {
                state: "ci_pending_retry_armed".to_string(),
                detail,
            },
        );
    }

    // 4. One newest-outcome scan of worktree_merge receipts (bounded read)
    // across every active task (cas-dab0755f). Only a task that still
    // accepts a live merge is promoted to in flight or stalled, so a
    // resolved rejection stands; a final outcome is collected for every task.
    let promotable: HashSet<&str> = active_tasks
        .keys()
        .filter(|id| accepts_live_merge(&states, id))
        .copied()
        .collect();
    let mut stalled = HashMap::new();
    let mut ended = HashMap::new();
    load_in_flight_merge_receipts(cas_dir, &active_tasks, &promotable, &invalidated_at, since, &mut states, &mut stalled, &mut ended);

    // 5. Landing-candidate queue state (0-few small files per target branch).
    let remaining: HashMap<&str, &Task> = active_tasks
        .iter()
        .filter(|(id, _)| accepts_live_merge(&states, id))
        .map(|(id, task)| (*id, *task))
        .collect();
    if !remaining.is_empty() {
        load_landing_candidate_states(cas_dir, &remaining, &mut states);
    }

    MergePipelines { states, stalled, ended }
}

/// Cross-platform liveness probe for a recorded PID: an in-flight merge
/// receipt's `process_id` or an agent row's `pid`. Follows the rule of
/// `cas_runtime::process_liveness::pid_alive`, which this lower layer cannot
/// call. Excludes zombies on Linux and rejects non-positive PIDs so
/// `kill(0, 0)` / `kill(-1, 0)` can never execute.
fn recorded_pid_alive(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            return false;
        };
        let state = stat
            .rsplit_once(") ")
            .and_then(|(_, rest)| rest.chars().next());
        state.is_some_and(|s| s != 'Z' && s != 'X')
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        // Safety: `kill(pid, 0)` probes process existence without sending a signal; pid > 0 checked above.
        let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
        if rc == 0 {
            return true;
        }
        std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }
    #[cfg(not(unix))]
    {
        false
    }
}

fn receipt_in_current_delivery_cycle(
    task: &Task,
    receipt_at: chrono::DateTime<chrono::Utc>,
    invalidated_at: Option<chrono::DateTime<chrono::Utc>>,
) -> bool {
    if let Some(observed_at) = task
        .deliverables
        .published_delivery
        .as_ref()
        .map(|p| p.observed_at)
        && receipt_at + chrono::Duration::milliseconds(50) < observed_at
    {
        return false;
    }
    if let Some(inv_at) = invalidated_at
        && receipt_at < inv_at
    {
        return false;
    }
    true
}

fn receipt_is_fresh_in_memory(
    receipt_at: chrono::DateTime<chrono::Utc>,
    task_updated_at: chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    // Allow brief jitter for Linux CLOCK_REALTIME_COARSE mtime lag and
    // immediate POST_COMMIT_OUTCOME notes while rejecting stale prior-cycle files.
    let within_age = now.signed_duration_since(receipt_at) <= chrono::Duration::minutes(30);
    let not_older_than_update = receipt_at + chrono::Duration::seconds(5) >= task_updated_at;
    within_age && not_older_than_update
}

#[allow(clippy::too_many_arguments)]
fn load_in_flight_merge_receipts(
    cas_dir: &Path,
    remaining: &HashMap<&str, &Task>,
    promotable: &HashSet<&str>,
    invalidated_at: &HashMap<String, chrono::DateTime<chrono::Utc>>,
    since: Option<std::time::SystemTime>,
    states: &mut HashMap<String, MergePipelineState>,
    stalled: &mut HashMap<String, String>,
    ended: &mut HashMap<String, MergeOutcome>,
) {
    let dir = cas_dir.join("merge-receipts");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    let mut active_files = Vec::new();
    let mut json_files = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        match path.extension().and_then(|ext| ext.to_str()) {
            Some("active") => active_files.push(path),
            Some("json") => json_files.push(path),
            _ => {}
        }
    }

    // Long-lived stores can accumulate thousands of historical receipt JSONs.
    // Scan all JSONs in small/test directories; in large directories follow
    // only `.active` pointers updated since `since`.
    let candidate_paths: Vec<PathBuf> = if json_files.len() <= 64 {
        json_files
    } else {
        let cutoff = since;
        let mut resolved = Vec::new();
        let mut seen_paths = HashSet::new();
        for active in active_files {
            if let Some(cutoff) = cutoff
                && active
                    .metadata()
                    .and_then(|m| m.modified())
                    .is_ok_and(|mtime| mtime < cutoff)
            {
                continue;
            }
            let Ok(bytes) = std::fs::read(&active) else {
                continue;
            };
            let Ok(receipt_id) = serde_json::from_slice::<String>(&bytes) else {
                continue;
            };
            if receipt_id.is_empty()
                || !receipt_id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            {
                continue;
            }
            let receipt_path = dir.join(format!("{receipt_id}.json"));
            if seen_paths.insert(receipt_path.clone()) {
                resolved.push(receipt_path);
            }
        }
        resolved
    };

    struct NewestReceipt {
        mtime: std::time::SystemTime,
        file_name: String,
        state: String,
        reason: Option<String>,
        process_id: Option<u32>,
        detail: Option<String>,
        outcome: MergeOutcome,
    }

    // Track the newest receipt per task across all states so a newer
    // `completed`/`refused` receipt supersedes an older `held`/`preparing` one.
    let mut newest: HashMap<String, NewestReceipt> = HashMap::new();
    for path in candidate_paths {
        let mtime = path
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        let Some(task_id) = value.get("task_id").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(task) = remaining.get(task_id) else {
            continue;
        };
        // A receipt bound to an earlier delivery of the task is not its outcome.
        let delivery = value.get("delivery");
        if delivery
            .and_then(|delivery| delivery.get("cycle"))
            .and_then(|cycle| cycle.as_u64())
            .is_some_and(|cycle| cycle != u64::from(task.deliverables.delivery_cycle))
            || delivery
                .and_then(|delivery| delivery.get("anchor"))
                .and_then(|anchor| anchor.as_str())
                .is_some_and(|anchor| task.deliverables.factory_branch_anchor.as_deref() != Some(anchor))
        {
            continue;
        }
        let Some(state) = value.get("state").and_then(|v| v.as_str()) else {
            continue;
        };
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        let replace = newest.get(task_id).is_none_or(|prev| {
            (mtime, file_name.as_str()) > (prev.mtime, prev.file_name.as_str())
        });
        if !replace {
            continue;
        }
        // CallToolResult serializes `structured_content` as camelCase
        // `structuredContent` on disk; keep snake_case as a fallback.
        let reason = value
            .pointer("/result/error/data/reason")
            .or_else(|| value.pointer("/result/ok/structuredContent/reason"))
            .or_else(|| value.pointer("/result/ok/structured_content/reason"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let process_id = value
            .get("process_id")
            .and_then(|v| v.as_u64())
            .and_then(|v| u32::try_from(v).ok());
        let short_receipt = value
            .get("receipt_id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|id| &id[..id.len().min(8)]);
        let detail = match (reason.as_deref(), short_receipt) {
            (Some(reason), Some(rid)) => Some(format!("{reason}, receipt {rid}")),
            (Some(reason), None) => Some(reason.to_string()),
            (None, Some(rid)) => Some(format!("receipt {rid}")),
            (None, None) => None,
        };
        let outcome = MergeOutcome {
            receipt: value.get("receipt_id").and_then(|v| v.as_str()).unwrap_or(&file_name).to_string(),
            state: state.to_string(),
            at: chrono::DateTime::<chrono::Utc>::from(mtime),
            data: value
                .pointer("/result/error/data")
                .or_else(|| value.pointer("/result/ok/structuredContent"))
                .or_else(|| value.pointer("/result/ok/structured_content"))
                .cloned()
                .unwrap_or_default(),
            message: value
                .pointer("/result/error/message")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
        };
        newest.insert(
            task_id.to_string(),
            NewestReceipt {
                mtime,
                file_name,
                state: state.to_string(),
                reason,
                process_id,
                detail,
                outcome,
            },
        );
    }

    let now = chrono::Utc::now();
    for (task_id, receipt) in newest {
        let Some(task) = remaining.get(task_id.as_str()) else {
            continue;
        };
        let receipt_at = chrono::DateTime::<chrono::Utc>::from(receipt.mtime);
        let inv_at = invalidated_at.get(&task_id).copied();
        if !receipt_in_current_delivery_cycle(task, receipt_at, inv_at) {
            continue;
        }
        // Never infer `queued_on_verdict` from historical receipt JSONs (Step 1
        // authoritatively owns verification_dispatches + verification-queued-merges).
        // For `held`, ignore holds owned by Steps 1/3 and non-automatic holds
        // (G-92, G-172, G-104, bare ci_pending).
        let live_process = || receipt.process_id.is_some_and(recorded_pid_alive)
            && receipt_is_fresh_in_memory(receipt_at, task.updated_at, now);
        let is_live = match (receipt.state.as_str(), receipt.reason.as_deref()) {
            ("held", Some("delivery_pr_merge_queued")) => {
                task.deliverables.delivery_pr_number.is_some()
                    && task.deliverables.delivery_pr_merge_commit.is_none()
                    && task.deliverables.delivery_pr_merged_at.is_none()
            }
            ("held", Some("candidate_preparation_pending")) => {
                if !live_process() {
                    if promotable.contains(task_id.as_str()) {
                        stalled.insert(task_id, receipt.file_name);
                    }
                    continue;
                }
                true
            }
            ("preparing" | "merged", _) => live_process(),
            _ => false,
        };
        if !is_live {
            ended.insert(task_id, receipt.outcome);
            continue;
        }
        if promotable.contains(task_id.as_str()) {
            states.insert(
                task_id,
                MergePipelineState::MergeInFlight {
                    state: receipt.state,
                    detail: receipt.detail,
                },
            );
        }
    }
}

fn load_landing_candidate_states(
    cas_dir: &Path,
    remaining: &HashMap<&str, &Task>,
    states: &mut HashMap<String, MergePipelineState>,
) {
    let dir = cas_dir.join("landing-candidates");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    let matches_anchor = |task: &Task, member: &serde_json::Value| -> bool {
        let Some(sha) = member.get("sha").and_then(|v| v.as_str()) else {
            return true;
        };
        task.deliverables
            .factory_branch_anchor
            .as_deref()
            .is_none_or(|anchor| anchor == sha)
    };
    let mut matched = HashSet::<String>::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        if let Some(candidate) = value.get("candidate").filter(|v| v.is_object()) {
            let admitted: HashSet<&str> = candidate
                .get("admitted")
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
                .filter_map(|item| item.get("task").and_then(|v| v.as_str()))
                .collect();
            let reference = candidate
                .get("reference")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            for member in candidate
                .get("members")
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
            {
                let Some(task_id) = member.get("task").and_then(|v| v.as_str()) else {
                    continue;
                };
                if let Some(task) = remaining.get(task_id)
                    && !matched.contains(task_id)
                    && matches_anchor(task, member)
                {
                    let state = if admitted.contains(task_id) {
                        "landing_candidate_admitted"
                    } else {
                        "landing_candidate_proving"
                    };
                    matched.insert(task_id.to_string());
                    states.insert(
                        task_id.to_string(),
                        MergePipelineState::MergeInFlight {
                            state: state.to_string(),
                            detail: reference.clone(),
                        },
                    );
                }
            }
        }
        let queued_members = ["waiting", "singles"]
            .into_iter()
            .filter_map(|bucket| value.get(bucket).and_then(|v| v.as_array()))
            .flatten()
            .chain(
                value
                    .get("pending_batches")
                    .and_then(|v| v.as_array())
                    .into_iter()
                    .flatten()
                    .filter_map(|batch| batch.as_array())
                    .flatten(),
            );
        for member in queued_members {
            let Some(task_id) = member.get("task").and_then(|v| v.as_str()) else {
                continue;
            };
            if let Some(task) = remaining.get(task_id)
                && !matched.contains(task_id)
                && matches_anchor(task, member)
            {
                matched.insert(task_id.to_string());
                states.insert(
                    task_id.to_string(),
                    MergePipelineState::MergeInFlight {
                        state: "landing_candidate_queued".to_string(),
                        detail: None,
                    },
                );
            }
        }
        for (bucket, label) in [
            ("red", "landing_candidate_red"),
            ("unbuilt", "landing_candidate_unbuilt"),
        ] {
            for item in value
                .get(bucket)
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
            {
                let Some(member) = item.get("member") else {
                    continue;
                };
                let Some(task_id) = member.get("task").and_then(|v| v.as_str()) else {
                    continue;
                };
                if let Some(task) = remaining.get(task_id)
                    && !matched.contains(task_id)
                    && matches_anchor(task, member)
                {
                    let reason = item
                        .get("reason")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    matched.insert(task_id.to_string());
                    states.insert(
                        task_id.to_string(),
                        MergePipelineState::MergeInFlight {
                            state: label.to_string(),
                            detail: reason,
                        },
                    );
                }
            }
        }
    }
}

/// A repo to check for git changes
struct RepoToCheck {
    path: PathBuf,
    name: String,
    agent_name: Option<String>,
}

/// Load git changes from main repo and factory worktrees
///
/// Uses rayon for parallel git operations to support 1000+ workers.
fn load_all_git_changes(
    cas_dir: &Path,
    worktree_root: Option<&Path>,
    agent_id_to_name: &HashMap<String, String>,
    worktree_store: Option<&SqliteWorktreeStore>,
) -> anyhow::Result<Vec<SourceChangesInfo>> {
    use rayon::prelude::*;

    let repo_root = cas_dir.parent().unwrap_or(cas_dir);

    // Collect all repos to check (fast, no I/O)
    let mut repos_to_check: Vec<RepoToCheck> = Vec::new();
    // Track paths to deduplicate between DB worktrees and filesystem scan
    let mut seen_paths: HashSet<PathBuf> = HashSet::new();

    // 1. Main repo
    seen_paths.insert(repo_root.to_path_buf());
    repos_to_check.push(RepoToCheck {
        path: repo_root.to_path_buf(),
        name: "main".to_string(),
        agent_name: None,
    });

    // 2. Worktrees (from CAS database)
    let owned_wt_store;
    let wt_store = if let Some(s) = worktree_store {
        Some(s)
    } else {
        owned_wt_store = SqliteWorktreeStore::open(cas_dir).ok();
        owned_wt_store.as_ref()
    };
    if let Some(store) = wt_store
        && let Ok(worktrees) = store.list_by_status(WorktreeStatus::Active)
    {
        for wt in worktrees {
            let path = PathBuf::from(&wt.path);
            if !seen_paths.insert(path.clone()) {
                continue; // Already tracked
            }
            let name = wt
                .branch
                .split('/')
                .next_back()
                .unwrap_or(&wt.branch)
                .to_string();
            let agent_name = wt
                .created_by_agent
                .as_ref()
                .and_then(|id| agent_id_to_name.get(id).cloned());
            repos_to_check.push(RepoToCheck {
                path,
                name,
                agent_name,
            });
        }
    }

    // 3. Worktree directories (for factory workers) - only check worktrees matching active agents
    if let Some(wt_dir) = worktree_root
        && wt_dir.exists()
        && wt_dir.is_dir()
    {
        for agent_name in agent_id_to_name.values() {
            let path = wt_dir.join(agent_name);
            if path.is_dir() && path.join(".git").exists() && seen_paths.insert(path.clone()) {
                repos_to_check.push(RepoToCheck {
                    path,
                    name: agent_name.clone(),
                    agent_name: Some(agent_name.clone()),
                });
            }
        }
    }

    // Process all repos in parallel using rayon
    let mut sources: Vec<SourceChangesInfo> = repos_to_check
        .into_par_iter()
        .filter_map(|repo| get_source_changes(&repo.path, &repo.name, repo.agent_name))
        .collect();

    // Sort by total changes descending
    sources.sort_by(|a, b| {
        let a_total = a.total_added + a.total_removed;
        let b_total = b.total_added + b.total_removed;
        b_total.cmp(&a_total)
    });

    Ok(sources)
}

/// Get git changes for a single source directory
fn get_source_changes(
    path: &Path,
    name: &str,
    agent_name: Option<String>,
) -> Option<SourceChangesInfo> {
    if !path.exists() {
        return None;
    }

    let changes = get_git_changes(path);
    if changes.is_empty() {
        return None;
    }

    let total_added: usize = changes.iter().map(|c| c.lines_added).sum();
    let total_removed: usize = changes.iter().map(|c| c.lines_removed).sum();

    Some(SourceChangesInfo {
        source_name: name.to_string(),
        source_path: path.to_path_buf(),
        agent_name,
        changes,
        total_added,
        total_removed,
    })
}

/// Get git changes for a directory
#[cfg_attr(not(test), allow(clippy::disallowed_methods, reason = "staged process migration: docs/qa/process-spawn-allowlist.toml"))]
fn get_git_changes(repo_path: &Path) -> Vec<FileChangeInfo> {
    // Run git status --porcelain
    // cas-39f3: a read-only poll of another agent's worktree must not take
    // its optional index lock; a concurrent commit there would then fail.
    let status_output = match Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(["status", "--porcelain"])
        .current_dir(repo_path)
        .output()
    {
        Ok(o) => o,
        Err(_) => return Vec::new(),
    };

    if !status_output.status.success() {
        return Vec::new();
    }

    let status_str = String::from_utf8_lossy(&status_output.stdout);

    // Get line counts from combined staged + unstaged diff against HEAD
    let mut line_counts: HashMap<String, (usize, usize)> = HashMap::new();

    if let Ok(output) = Command::new("git")
        .args(["diff", "HEAD", "--numstat"])
        .current_dir(repo_path)
        .output()
        && output.status.success()
    {
        parse_diff_numstat(&String::from_utf8_lossy(&output.stdout), &mut line_counts);
    }

    // Parse status output
    let mut changes: Vec<FileChangeInfo> = Vec::new();

    for line in status_str.lines() {
        if line.len() < 3 {
            continue;
        }

        let status_code = &line[0..2];
        let file_path = line[3..].trim().to_string();

        // Handle renamed files
        let file_path = if file_path.contains(" -> ") {
            file_path
                .split(" -> ")
                .last()
                .unwrap_or(&file_path)
                .to_string()
        } else {
            file_path
        };

        let status = match status_code {
            "M " | " M" | "MM" | "AM" => GitFileStatus::Modified,
            "A " | " A" => GitFileStatus::Added,
            "D " | " D" => GitFileStatus::Deleted,
            "R " | " R" => GitFileStatus::Renamed,
            "??" => GitFileStatus::Untracked,
            _ => continue,
        };

        let first_char = status_code.chars().next().unwrap_or(' ');
        let staged = first_char != ' ' && first_char != '?';

        // Get line counts from diff (untracked files won't appear in diff, use 0)
        let (lines_added, lines_removed) = line_counts.get(&file_path).copied().unwrap_or((0, 0));

        changes.push(FileChangeInfo {
            file_path,
            lines_added,
            lines_removed,
            status,
            staged,
        });
    }

    // Sort by status then path
    changes.sort_by(|a, b| {
        let status_order = |s: &GitFileStatus| match s {
            GitFileStatus::Modified => 0,
            GitFileStatus::Added => 1,
            GitFileStatus::Deleted => 2,
            GitFileStatus::Renamed => 3,
            GitFileStatus::Untracked => 4,
        };
        status_order(&a.status)
            .cmp(&status_order(&b.status))
            .then_with(|| a.file_path.cmp(&b.file_path))
    });

    changes
}

/// Parse git diff --numstat output
fn parse_diff_numstat(output: &str, line_counts: &mut HashMap<String, (usize, usize)>) {
    for line in output.lines() {
        let mut parts = line.splitn(3, '\t');
        let (Some(added_s), Some(removed_s), Some(file_s)) =
            (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let added = added_s.parse().unwrap_or(0);
        let removed = removed_s.parse().unwrap_or(0);
        let entry = line_counts.entry(file_s.to_string()).or_insert((0, 0));
        entry.0 += added;
        entry.1 += removed;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cas_store::{PendingReason, TaskStore};
    use cas_types::{Agent, EventEntityType, WorkTarget};
    use chrono::{Duration, Utc};

    /// cas-c5ab: a held worker's suspended reminder is listed for the
    /// director, so its "held" label can appear.
    #[test]
    fn director_reminders_include_held_workers_suspended_reminders() {
        let temp = tempfile::tempdir().unwrap();
        let store = SqliteReminderStore::open(temp.path()).unwrap();
        store.init().unwrap();
        let time = cas_store::ReminderTriggerType::Time;
        let at = chrono::Utc::now() + chrono::Duration::hours(1);
        store.create("worker-1", None, "red run done", time, Some(at), None, None, 3600, None).unwrap();
        store.suspend_pending_for_target("worker-1").unwrap();

        let statuses: Vec<_> = load_reminders(&store).into_iter().map(|reminder| reminder.status).collect();
        assert_eq!(statuses, vec![cas_store::ReminderStatus::Suspended]);
    }

    #[test]
    fn task_note_activity_counts_as_recent_worker_activity() {
        let temp_dir = tempfile::tempdir().unwrap();
        let stores = DirectorStores::open(temp_dir.path()).unwrap();
        stores.task_store.init().unwrap();
        stores.agent_store.init().unwrap();
        stores.event_store.init().unwrap();

        let now = Utc::now();
        let worker_id = "worker-session-1";
        let worker_name = "lively-worker-1";

        let mut worker = Agent::new_with_role(
            worker_id.to_string(),
            worker_name.to_string(),
            AgentRole::Worker,
        );
        worker.last_heartbeat = now;
        stores.agent_store.register(&worker).unwrap();

        let mut task = Task::new("cas-note-activity".to_string(), "Note activity".to_string());
        task.status = TaskStatus::InProgress;
        task.assignee = Some(worker_name.to_string());
        task.updated_at = now;
        stores.task_store.add(&task).unwrap();

        let mut stale_file_event = Event::new(
            EventType::WorkerFileEdited,
            EventEntityType::Task,
            &task.id,
            "old file edit",
        )
        .with_session(worker_id);
        stale_file_event.created_at =
            now - Duration::seconds(crate::config::DEFAULT_STALL_THRESHOLD_SECS as i64 + 30);
        stores.event_store.record(&stale_file_event).unwrap();

        let mut recent_note_event = Event::new(
            EventType::TaskNoteAdded,
            EventEntityType::Task,
            &task.id,
            "recent progress note",
        )
        .with_session(worker_id);
        recent_note_event.created_at =
            now - Duration::seconds(crate::config::DEFAULT_STALL_THRESHOLD_SECS as i64 / 2);
        stores.event_store.record(&recent_note_event).unwrap();

        let data =
            DirectorData::load_with_stores(temp_dir.path(), None, false, Some(&stores)).unwrap();
        let worker_summary = data
            .agents
            .iter()
            .find(|agent| agent.id == worker_id)
            .expect("worker is present in director data");

        let (summary, latest_activity_at) = worker_summary
            .latest_activity
            .as_ref()
            .expect("task notes are loaded as worker activity");
        assert_eq!(summary, "recent progress note");
        assert_eq!(*latest_activity_at, recent_note_event.created_at);

        let activity_age = now.signed_duration_since(*latest_activity_at).num_seconds();
        assert!(
            activity_age < crate::config::DEFAULT_STALL_THRESHOLD_SECS as i64,
            "recent task-note activity must keep the stall predicate below threshold"
        );
    }

    #[test]
    fn ct2_p2_activity_read_per_worker() {
        let temp = tempfile::tempdir().unwrap();
        let stores = DirectorStores::open(temp.path()).unwrap();
        stores.task_store.init().unwrap();
        stores.agent_store.init().unwrap();
        stores.event_store.init().unwrap();
        let worker = Agent::new_with_role("session-worker".into(), "worker".into(), AgentRole::Worker);
        stores.agent_store.register(&worker).unwrap();
        let event = Event::new(EventType::TaskNoteAdded, EventEntityType::Task, "cas-poll", "worker progress").with_session(&worker.id);
        stores.event_store.record(&event).unwrap();
        for _ in 0..80 {
            stores.event_store.record(&Event::new(EventType::TaskNoteAdded, EventEntityType::Task, "cas-other", "other worker").with_session("other")).unwrap();
        }
        let data = DirectorData::load_with_stores(temp.path(), None, false, Some(&stores)).unwrap();
        assert_eq!(
            data.agents
                .iter()
                .find(|a| a.id == worker.id)
                .unwrap()
                .latest_activity
                .as_ref()
                .map(|(s, _)| s.as_str()),
            Some("worker progress")
        );
    }

    #[test]
    fn worker_gate_activity_recorder_feeds_director_without_heartbeat_activity() {
        let temp = tempfile::tempdir().unwrap();
        let stores = DirectorStores::open(temp.path()).unwrap();
        stores.task_store.init().unwrap();
        stores.agent_store.init().unwrap();
        let worker = Agent::new_with_role(
            "gate-worker".into(),
            "gate-worker".into(),
            AgentRole::Worker,
        );
        stores.agent_store.register(&worker).unwrap();
        record_worker_activity(temp.path(), &worker.id, "wake_gate", "tool call in flight")
            .unwrap();
        for _ in 0..80 {
            stores
                .event_store
                .record(
                    &Event::new(
                        EventType::AgentHeartbeat,
                        EventEntityType::Agent,
                        &worker.id,
                        "heartbeat",
                    )
                    .with_session(&worker.id),
                )
                .unwrap();
        }
        let data = DirectorData::load_with_stores(temp.path(), None, false, Some(&stores)).unwrap();
        assert_eq!(
            data.agents
                .iter()
                .find(|a| a.id == worker.id)
                .unwrap()
                .latest_activity
                .as_ref()
                .map(|(s, _)| s.as_str()),
            Some("tool call in flight")
        );
    }

    /// cas-1829: a push-block event for a worker that is not in this factory
    /// session must not reach ACTIVITY, and must not be pinned on the
    /// supervisor row just because the supervisor's session recorded it. The
    /// live case was a test pre-push hook inheriting the operator's CAS_ROOT
    /// and CAS_SESSION_ID: worker 'credit-repairs', session = supervisor id.
    #[test]
    fn foreign_worker_push_block_stays_out_of_activity_and_supervisor_row_cas_1829() {
        let temp_dir = tempfile::tempdir().unwrap();
        let stores = DirectorStores::open(temp_dir.path()).unwrap();
        stores.task_store.init().unwrap();
        stores.agent_store.init().unwrap();
        stores.event_store.init().unwrap();

        let now = Utc::now();
        let mut supervisor = Agent::new_with_role(
            "sup-session".to_string(),
            "bright-octopus-92".to_string(),
            AgentRole::Supervisor,
        );
        supervisor.last_heartbeat = now;
        stores.agent_store.register(&supervisor).unwrap();
        let mut worker = Agent::new_with_role(
            "worker-session".to_string(),
            "cosmic-swan-27".to_string(),
            AgentRole::Worker,
        );
        worker.last_heartbeat = now;
        stores.agent_store.register(&worker).unwrap();

        let push_block = |worker_name: &str, session: &str, minutes_ago: i64| {
            let mut event = Event::new(
                EventType::WorkerPushBlocked,
                EventEntityType::Agent,
                worker_name,
                format!("worker push blocked: not your branch — worker '{worker_name}'"),
            )
            .with_session(session);
            event.created_at = now - Duration::minutes(minutes_ago);
            stores.event_store.record(&event).unwrap();
        };
        // Our own worker's refusal, recorded from the supervisor's
        // environment, and a newer foreign one in the same session id.
        push_block("cosmic-swan-27", "sup-session", 3);
        push_block("credit-repairs", "sup-session", 1);

        let data =
            DirectorData::load_with_stores(temp_dir.path(), None, false, Some(&stores)).unwrap();

        assert!(
            data.activity
                .iter()
                .all(|e| !e.summary.contains("credit-repairs")),
            "a foreign worker's push block must not appear in ACTIVITY: {:?}",
            data.activity.iter().map(|e| &e.summary).collect::<Vec<_>>()
        );
        assert!(
            data.activity
                .iter()
                .any(|e| e.entity_id == "cosmic-swan-27"),
            "this session's worker push block stays visible"
        );

        let row = |id: &str| {
            data.agents
                .iter()
                .find(|a| a.id == id)
                .expect("agent row")
                .latest_activity
                .clone()
        };
        assert_eq!(
            row("sup-session"),
            None,
            "a push block is attributed to the worker it names, never the supervisor"
        );
        let (summary, _) = row("worker-session").expect("worker row shows its push block");
        assert!(summary.contains("cosmic-swan-27"), "{summary}");
    }

    /// cas-1829: events caused by an agent registered to another factory
    /// session are dropped; system events, unknown harness sessions and this
    /// session's events stay.
    #[test]
    fn retain_factory_session_events_drops_only_positively_foreign_events_cas_1829() {
        let ours = Agent::new_with_role("ours-id".into(), "ours".into(), AgentRole::Worker);
        let mut theirs =
            Agent::new_with_role("theirs-id".into(), "theirs".into(), AgentRole::Worker);
        theirs.cc_session_id = Some("theirs-harness".into());
        let event = |event_type: EventType, entity: &str, session: Option<&str>| {
            let e = Event::new(event_type, EventEntityType::Agent, entity, entity.to_string());
            match session {
                Some(s) => e.with_session(s),
                None => e,
            }
        };
        let activity = vec![
            event(EventType::WorkerGitCommit, "ours-commit", Some("ours-id")),
            event(EventType::WorkerGitCommit, "theirs-commit", Some("theirs-id")),
            event(EventType::TaskNoteAdded, "theirs-note", Some("theirs-harness")),
            event(EventType::SupervisorInjected, "system", None),
            event(EventType::WorkerGitCommit, "codex-commit", Some("unregistered-uuid")),
            event(EventType::WorkerPushBlocked, "ours", Some("theirs-id")),
            event(EventType::WorkerPushBlocked, "credit-repairs", Some("ours-id")),
            event(EventType::WorkerPushBlocked, "theirs", Some("ours-id")),
        ];
        let kept: Vec<String> = retain_factory_session_events(activity, &[ours], &[theirs])
            .into_iter()
            .map(|e| e.entity_id)
            .collect();
        assert_eq!(kept, ["ours-commit", "system", "codex-commit", "ours"]);
    }

    /// cas-0c98 (GH #995): a pulse-card factory session was nudged to assign
    /// gabber-studio tasks. A scoped load must never carry a foreign-origin
    /// task or epic into any director bucket, while local and legacy
    /// (origin-less) rows stay.
    #[test]
    fn project_scoped_load_leaves_out_foreign_origin_tasks_cas_0c98() {
        use cas_types::{Dependency, DependencyType};

        let temp_dir = tempfile::tempdir().unwrap();
        let stores = DirectorStores::open(temp_dir.path())
            .unwrap()
            .with_project_id(Some("pulse-card".to_string()));
        stores.task_store.init().unwrap();
        stores.agent_store.init().unwrap();
        stores.event_store.init().unwrap();

        let add = |id: &str, task_type: TaskType, origin: Option<&str>| {
            let mut task = Task::new(id.to_string(), format!("{id} title"));
            task.task_type = task_type;
            task.origin_project = origin.map(str::to_string);
            stores.task_store.add(&task).unwrap();
        };
        add("cas-local-epic", TaskType::Epic, Some("pulse-card"));
        add("cas-local-child", TaskType::Task, Some("pulse-card"));
        add("cas-legacy", TaskType::Task, None);
        add("cas-1aec", TaskType::Task, Some("gabber-studio"));
        add("cas-foreign-epic", TaskType::Epic, Some("gabber-studio"));
        add("cas-foreign-child", TaskType::Task, Some("gabber-studio"));
        for (child, epic) in [
            ("cas-local-child", "cas-local-epic"),
            ("cas-foreign-child", "cas-foreign-epic"),
        ] {
            stores
                .task_store
                .add_dependency(&Dependency::new(
                    child.to_string(),
                    epic.to_string(),
                    DependencyType::ParentChild,
                ))
                .unwrap();
        }

        let ids = |data: &DirectorData| {
            let mut ids = data
                .ready_tasks
                .iter()
                .chain(data.in_progress_tasks.iter())
                .chain(data.epic_tasks.iter())
                .map(|task| task.id.clone())
                .collect::<Vec<_>>();
            ids.sort();
            ids
        };

        let scoped =
            DirectorData::load_with_stores(temp_dir.path(), None, false, Some(&stores)).unwrap();
        assert_eq!(
            ids(&scoped),
            vec!["cas-legacy", "cas-local-child", "cas-local-epic"],
            "foreign-origin tasks and epics must never reach the director"
        );
        assert_eq!(
            ids(&DirectorData::load_for_project(temp_dir.path(), None, false, Some("pulse-card"))
                .unwrap()),
            ids(&scoped),
            "the store-less loader applies the same scope"
        );

        let unscoped =
            DirectorData::load_for_project(temp_dir.path(), None, false, None).unwrap();
        assert_eq!(ids(&unscoped).len(), 6, "no project scope keeps every task");
    }

    #[test]
    fn task_summary_projects_declared_work_target_branch() {
        let temp_dir = tempfile::tempdir().unwrap();
        let stores = DirectorStores::open(temp_dir.path()).unwrap();
        stores.task_store.init().unwrap();
        stores.agent_store.init().unwrap();
        stores.event_store.init().unwrap();

        let mut task = Task::new("cas-work-target".to_string(), "Declared target".to_string());
        task.status = TaskStatus::AwaitingMerge;
        task.deliverables.work_target = Some(WorkTarget {
            repo_selector: "remote:example.invalid/acme/cas".to_string(),
            target_branch: "main".to_string(),
        });
        stores.task_store.add(&task).unwrap();

        let data = DirectorData::load_with_stores(temp_dir.path(), None, false, Some(&stores)).unwrap();
        assert_eq!(
            data.in_progress_tasks[0].branch.as_deref(),
            Some("main"),
            "the director relay must receive the WorkTarget branch rather than infer a focus"
        );

        let mut epic = Task::new("cas-lane".into(), "Current lane".into());
        epic.task_type = TaskType::Epic;
        epic.branch = Some("epic/previous-cas-lane".into());
        for (target, expected) in [
            ("main", "epic/previous-cas-lane"),
            ("epic/current-cas-lane", "epic/current-cas-lane"),
        ] {
            epic.deliverables.work_target = Some(WorkTarget {
                repo_selector: "remote:example.invalid/acme/cas".into(),
                target_branch: target.into(),
            });
            if stores.task_store.get(&epic.id).is_ok() {
                stores.task_store.update(&epic).unwrap();
            } else {
                stores.task_store.add(&epic).unwrap();
            }
            let data =
                DirectorData::load_with_stores(temp_dir.path(), None, false, Some(&stores)).unwrap();
            assert_eq!(data.epic_tasks[0].branch.as_deref(), Some(expected));
        }
    }

    #[test]
    fn backed_off_prompt_is_not_counted_as_immediately_deliverable() {
        let temp_dir = tempfile::tempdir().unwrap();
        let stores = DirectorStores::open(temp_dir.path()).unwrap();
        stores.task_store.init().unwrap();
        stores.agent_store.init().unwrap();
        stores.event_store.init().unwrap();
        let prompt_queue = stores.prompt_queue_store.as_ref().unwrap();
        prompt_queue.init().unwrap();

        let supervisor = Agent::new_with_role(
            "supervisor-session".to_string(),
            "supervisor".to_string(),
            AgentRole::Supervisor,
        );
        stores.agent_store.register(&supervisor).unwrap();
        let worker = Agent::new_with_role(
            "worker-session".to_string(),
            "backed-off-worker".to_string(),
            AgentRole::Worker,
        );
        stores.agent_store.register(&worker).unwrap();

        let prompt_id = prompt_queue
            .enqueue("supervisor", "backed-off-worker", "assigned work")
            .unwrap();
        for _ in 0..6 {
            prompt_queue
                .record_retry(
                    prompt_id,
                    PendingReason::TargetUnavailable,
                    Some("pane unavailable"),
                )
                .unwrap();
        }
        assert!(
            prompt_queue
                .peek_for_targets(&["backed-off-worker"], None, 10)
                .unwrap()
                .is_empty(),
            "delivery selection must not immediately retry the row"
        );

        let data =
            DirectorData::load_with_stores(temp_dir.path(), None, false, Some(&stores)).unwrap();
        let worker_summary = data
            .agents
            .iter()
            .find(|agent| agent.id == "worker-session")
            .expect("worker is present in director data");

        assert_eq!(
            worker_summary.pending_messages, 0,
            "the idle detector must not treat a 5s retry as immediately deliverable"
        );
        assert_eq!(
            worker_summary.pending_supervisor_messages, 0,
            "a backed-off supervisor row must not permanently latch the idle transition"
        );
    }

    #[test]
    fn live_epic_groups_exclude_terminal_parent_residue_and_keep_empty_open_epics() {
        fn summary(id: &str, status: TaskStatus, task_type: TaskType, epic: Option<&str>) -> TaskSummary {
            TaskSummary {
                id: id.to_string(),
                title: id.to_string(),
                status,
                priority: Priority::MEDIUM,
                assignee: None,
                task_type,
                epic: epic.map(str::to_string),
                branch: None,
                updated_at: None,
                epic_verification_owner: None,
            }
        }

        let terminal_child = summary("cas-closed-child", TaskStatus::Open, TaskType::Task, Some("cas-closed"));
        let live_child = summary("cas-open-child", TaskStatus::Open, TaskType::Task, Some("cas-open"));
        let data = DirectorData {
            ready_tasks: vec![terminal_child.clone(), live_child.clone()],
            in_progress_tasks: Vec::new(),
            epic_tasks: vec![
                summary("cas-closed", TaskStatus::Closed, TaskType::Epic, None),
                summary("cas-open", TaskStatus::Open, TaskType::Epic, None),
                summary("cas-empty", TaskStatus::InProgress, TaskType::Epic, None),
            ],
            agents: Vec::new(),
            activity: Vec::new(),
            agent_id_to_name: HashMap::new(),
            changes: Vec::new(),
            git_loaded: false,
            reminders: Vec::new(),
            epic_closed_counts: HashMap::new(),
            start_gated_task_ids: Default::default(),
            merge_pipeline_states: Default::default(),
        };

        let live_groups = data.live_epic_groups();
        let live_ids: Vec<_> = live_groups.iter().map(|group| group.epic.id.as_str()).collect();
        assert_eq!(live_ids, vec!["cas-empty", "cas-open"]);
        assert!(live_groups.iter().any(|group| group.epic.id == "cas-empty" && group.subtasks.is_empty()));
        assert!(!data.is_live_queue_task(&terminal_child));
        assert!(data.is_live_queue_task(&live_child));
    }

    #[test]
    fn task_merge_in_flight_tracks_live_receipts_and_approved_dispatches() {
        use cas_store::VerificationStore;
        let temp_dir = tempfile::tempdir().unwrap();
        let cas_dir = temp_dir.path();
        let tasks = SqliteTaskStore::open(cas_dir).unwrap();
        tasks.init().unwrap();
        let agents = SqliteAgentStore::open(cas_dir).unwrap();
        agents.init().unwrap();
        let mut supervisor = Agent::new_with_role(
            "sup-1".into(),
            "supervisor".into(),
            AgentRole::Supervisor,
        );
        supervisor.status = AgentStatus::Active;
        agents.register(&supervisor).unwrap();
        let verifications = cas_store::SqliteVerificationStore::open(cas_dir).unwrap();
        verifications.init().unwrap();

        let anchor = "a".repeat(40);
        let mut task = Task::new("cas-flight".into(), "parked".into());
        task.status = TaskStatus::AwaitingMerge;
        task.deliverables.factory_branch_anchor = Some(anchor.clone());
        tasks.add(&task).unwrap();
        let task = tasks.get("cas-flight").unwrap();
        assert!(!task_merge_in_flight(cas_dir, &task));

        let dispatch = cas_store::create_verification_dispatch_bound(
            cas_dir,
            "cas-flight",
            "sup-1",
            "sup-1",
            &cas_types::VerificationProofBoundary::task(),
            chrono::Utc::now() + chrono::Duration::minutes(10),
            false,
        )
        .unwrap();
        assert!(!task_merge_in_flight(cas_dir, &task));

        let queued_dir = cas_dir.join("verification-queued-merges");
        std::fs::create_dir_all(&queued_dir).unwrap();
        std::fs::write(queued_dir.join(&dispatch.id), b"").unwrap();
        assert!(task_merge_in_flight(cas_dir, &task));
        std::fs::remove_file(queued_dir.join(&dispatch.id)).unwrap();

        let mut verdict = cas_types::Verification::new("ver-flight".into(), "cas-flight".into());
        verdict.status = cas_types::VerificationStatus::Approved;
        verdict.provenance = cas_types::VerificationProvenance::SupervisorDirect;
        verdict.agent_id = Some("sup-1".into());
        verdict.issuer_agent_id = Some("sup-1".into());
        verdict.dispatch_id = Some(dispatch.id.clone());
        let conn = cas_store::shared_db::shared_connection(&cas_dir.join("cas.db")).unwrap();
        {
            let mut guard = conn.lock().unwrap();
            let tx = guard.transaction().unwrap();
            cas_store::add_verification_with_conn(&tx, &verdict).unwrap();
            cas_store::resolve_verification_dispatch_with_conn(&tx, &dispatch.id, "sup-1", None, true)
                .unwrap();
            tx.commit().unwrap();
        }
        assert!(!task_merge_in_flight(cas_dir, &task));

        let receipts = cas_dir.join("merge-receipts");
        std::fs::create_dir_all(&receipts).unwrap();
        let receipt_path = receipts.join("11111111-0000-0000-0000-000000000000.json");
        std::fs::write(
            &receipt_path,
            serde_json::json!({
                "receipt_id": "11111111-0000-0000-0000-000000000000",
                "task_id": "cas-flight",
                "process_id": std::process::id(),
                "state": "preparing",
                "mutation_outcome": "IN_PROGRESS"
            })
            .to_string(),
        )
        .unwrap();
        assert!(task_merge_in_flight(cas_dir, &task));
        assert!(task_id_merge_in_flight(cas_dir, "cas-flight"));

        std::fs::write(
            &receipt_path,
            serde_json::json!({
                "receipt_id": "11111111-0000-0000-0000-000000000000",
                "task_id": "cas-flight",
                "process_id": u32::MAX,
                "state": "preparing",
                "mutation_outcome": "IN_PROGRESS"
            })
            .to_string(),
        )
        .unwrap();
        assert!(!task_merge_in_flight(cas_dir, &task));

        let retries = cas_dir.join(cas_store::MERGE_CI_RETRY_DIR);
        std::fs::create_dir_all(&retries).unwrap();
        std::fs::write(
            retries.join("cas-flight.json"),
            serde_json::json!({"task": "cas-flight", "sha": anchor}).to_string(),
        )
        .unwrap();
        assert!(task_merge_in_flight(cas_dir, &task));

        std::fs::write(
            retries.join("cas-flight.json"),
            serde_json::json!({"task": "cas-flight", "sha": "b".repeat(40)}).to_string(),
        )
        .unwrap();
        assert!(!task_merge_in_flight(cas_dir, &task));

        std::fs::remove_file(retries.join("cas-flight.json")).unwrap();
        let candidates = cas_dir.join("landing-candidates");
        std::fs::create_dir_all(&candidates).unwrap();
        let cand_path = candidates.join("main.json");
        std::fs::write(
            &cand_path,
            serde_json::json!({
                "candidate": {
                    "reference": "refs/heads/cas/candidate/main",
                    "members": [{"task": "cas-flight", "sha": anchor}],
                    "admitted": [{"task": "cas-flight", "sha": anchor}]
                }
            })
            .to_string(),
        )
        .unwrap();
        assert!(task_merge_in_flight(cas_dir, &task));
        let loaded = load_merge_pipeline_states(cas_dir, std::slice::from_ref(&task));
        assert_eq!(
            loaded.get("cas-flight"),
            Some(&MergePipelineState::MergeInFlight {
                state: "landing_candidate_admitted".to_string(),
                detail: Some("refs/heads/cas/candidate/main".to_string()),
            })
        );

        std::fs::write(
            &cand_path,
            serde_json::json!({
                "candidate": {
                    "reference": "refs/heads/cas/candidate/main",
                    "members": [{"task": "cas-flight", "sha": anchor}],
                    "admitted": []
                }
            })
            .to_string(),
        )
        .unwrap();
        assert!(!task_merge_in_flight(cas_dir, &task));
        let loaded = load_merge_pipeline_states(cas_dir, std::slice::from_ref(&task));
        assert_eq!(
            loaded.get("cas-flight"),
            Some(&MergePipelineState::MergeInFlight {
                state: "landing_candidate_proving".to_string(),
                detail: Some("refs/heads/cas/candidate/main".to_string()),
            })
        );

        let mut closed = task.clone();
        closed.status = TaskStatus::Closed;
        closed.deliverables.green_merge_commit = Some("c".repeat(40));
        assert!(!task_merge_in_flight(cas_dir, &closed));
    }

    #[test]
    fn load_landing_candidate_states_surfaces_pending_batches_as_queued() {
        let temp_dir = tempfile::tempdir().unwrap();
        let stores = DirectorStores::open(temp_dir.path()).unwrap();
        stores.task_store.init().unwrap();
        stores.agent_store.init().unwrap();
        stores.event_store.init().unwrap();

        let add_parked = |id: &str, sha: &str| {
            let mut task = Task::new(id.to_string(), id.to_string());
            task.status = TaskStatus::AwaitingMerge;
            task.deliverables.factory_branch_anchor = Some(sha.to_string());
            stores.task_store.add(&task).unwrap();
        };
        add_parked("cas-proving", "sha-proving");
        add_parked("cas-bisect-a", "sha-a");
        add_parked("cas-bisect-b", "sha-b");
        add_parked("cas-stale", "sha-new");

        let dir = temp_dir.path().join("landing-candidates");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("main.json"),
            serde_json::json!({
                "candidate": {
                    "reference": "factory/candidate/a/head",
                    "members": [{"task": "cas-proving", "sha": "sha-proving"}],
                    "admitted": []
                },
                "waiting": [],
                "singles": [],
                "pending_batches": [
                    [{"task": "cas-bisect-a", "sha": "sha-a"}],
                    [
                        {"task": "cas-bisect-b", "sha": "sha-b"},
                        {"task": "cas-stale", "sha": "sha-old"}
                    ]
                ]
            })
            .to_string(),
        )
        .unwrap();

        let data =
            DirectorData::load_with_stores(temp_dir.path(), None, false, Some(&stores)).unwrap();
        assert_eq!(
            data.merge_pipeline_states.get("cas-proving"),
            Some(&MergePipelineState::MergeInFlight {
                state: "landing_candidate_proving".to_string(),
                detail: Some("factory/candidate/a/head".to_string()),
            })
        );
        assert_eq!(
            data.merge_pipeline_states.get("cas-bisect-a"),
            Some(&MergePipelineState::MergeInFlight {
                state: "landing_candidate_queued".to_string(),
                detail: None,
            })
        );
        assert_eq!(
            data.merge_pipeline_states.get("cas-bisect-b"),
            Some(&MergePipelineState::MergeInFlight {
                state: "landing_candidate_queued".to_string(),
                detail: None,
            })
        );
        assert_eq!(
            data.merge_pipeline_states.get("cas-stale"),
            None,
            "stale pending_batches member must not surface as landing_candidate_queued"
        );
    }
}
