use super::SupervisorActionableState;
use crate::ui::factory::director::data::ActiveLeaseSummary;
use chrono::{DateTime, Utc};

/// Events detected from Cassy state changes
#[derive(Debug, Clone)]
pub enum DirectorEvent {
    /// QA output progress and critical-path advice, independent of native liveness.
    QaWalkAttention { key: String, text: String },
    /// The focused epic has concrete supervisor-owned work while the
    /// supervisor has made no Cassy MCP call for the configured interval.
    SupervisorStalled {
        next_step: SupervisorActionableState,
        occurrence: String,
        actionable_idle_secs: u64,
        /// The supervisor has stayed silent past the operator threshold, so
        /// this page also reaches the operator (cas-7456, GH #1302 D). Names
        /// the silence episode by the supervisor's last activity; the operator
        /// turn is deduped on it (cas-b080).
        operator_page_episode: Option<DateTime<Utc>>,
    },
    /// A task was assigned to a worker
    TaskAssigned {
        task_id: String,
        task_title: String,
        worker: String,
    },
    /// A task was completed
    TaskCompleted {
        task_id: String,
        task_title: String,
        worker: String,
    },
    /// A task was blocked
    TaskBlocked {
        task_id: String,
        task_title: String,
        worker: String,
    },
    /// A worker became idle. `active_task` is present when the worker appears
    /// idle even though its active lease still points at an InProgress task.
    WorkerIdle {
        worker: String,
        active_task: Option<ActiveLeaseSummary>,
    },
    /// A worker has an in-progress task and a fresh heartbeat, but no
    /// observable activity (file edit, commit, subagent event, ...) for
    /// longer than the configured stall threshold (cas-9829). Heartbeat
    /// alone cannot distinguish "healthy" from "printed a plan and
    /// stopped" — this is the activity-based signal that fills that gap.
    ///
    /// `escalate = false` on first detection in a stall streak: the
    /// director auto-nudges the worker once (re-injects the task prompt)
    /// instead of paging the supervisor immediately, since a single
    /// re-poke often unsticks a stalled agent. `escalate = true` once the
    /// worker is still stalled after that nudge — the supervisor is
    /// notified at that point.
    WorkerStalled {
        worker: String,
        task_id: String,
        elapsed_secs: u64,
        escalate: bool,
    },
    /// A new agent registered
    AgentRegistered {
        agent_id: String,
        agent_name: String,
    },
    /// An epic was started (detected by new epic-type task)
    EpicStarted { epic_id: String, epic_title: String },
    /// All tasks in an epic are complete
    EpicCompleted { epic_id: String },
    /// All subtasks of an epic are closed but the epic itself is still open
    EpicAllSubtasksClosed { epic_id: String, epic_title: String },
}

impl DirectorEvent {
    /// cas-979c: the supervisor-stall wake for ready work nobody has staffed.
    pub(crate) fn is_idle_factory_wake(&self) -> bool {
        matches!(
            self,
            Self::SupervisorStalled {
                next_step: SupervisorActionableState::IdleFactoryReadyWork { .. },
                ..
            }
        )
    }

    /// Get the worker/agent this event targets (for prompt injection)
    pub fn target(&self) -> Option<&str> {
        match self {
            Self::QaWalkAttention { .. } => None,
            Self::SupervisorStalled { .. } => None,
            Self::TaskAssigned { worker, .. } => Some(worker),
            Self::TaskCompleted { worker, .. } => Some(worker),
            Self::TaskBlocked { worker, .. } => Some(worker),
            Self::WorkerIdle { worker, .. } => Some(worker),
            Self::WorkerStalled { worker, .. } => Some(worker),
            Self::AgentRegistered { agent_name, .. } => Some(agent_name),
            Self::EpicStarted { .. } => None, // Broadcast or supervisor
            Self::EpicCompleted { .. } => None,
            Self::EpicAllSubtasksClosed { .. } => None, // Targets supervisor
        }
    }

    /// Get a description of the event for logging
    pub fn description(&self) -> String {
        match self {
            Self::QaWalkAttention { text, .. } => text.clone(),
            Self::SupervisorStalled {
                next_step,
                actionable_idle_secs,
                ..
            } => format!(
                "Supervisor actionable-idle for {}m. {}",
                actionable_idle_secs / 60,
                next_step.next_step_text()
            ),
            Self::TaskAssigned {
                task_id,
                worker,
                task_title,
            } => {
                format!("{worker} assigned task {task_id} ({task_title})")
            }
            Self::TaskCompleted {
                task_id,
                worker,
                task_title,
            } => {
                format!("{worker} completed task {task_id} ({task_title})")
            }
            Self::TaskBlocked {
                task_id,
                worker,
                task_title,
            } => {
                format!("{worker} blocked on task {task_id} ({task_title})")
            }
            Self::WorkerIdle {
                worker,
                active_task: Some(task),
            } => {
                if let Some(reason) = task.close_rejected_reason.as_deref() {
                    format!(
                        "{worker} is idle — task {} {}, close rejected ({reason})",
                        task.task_id, task.task_status
                    )
                } else {
                    format!(
                        "{worker} is idle — task {} {}",
                        task.task_id, task.task_status
                    )
                }
            }
            Self::WorkerIdle { worker, .. } => {
                format!("{worker} is idle")
            }
            Self::WorkerStalled {
                worker,
                task_id,
                elapsed_secs,
                escalate,
            } => {
                if *escalate {
                    format!(
                        "{worker} still stalled on {task_id} after {elapsed_secs}s (nudged, escalating to supervisor)"
                    )
                } else {
                    format!("{worker} stalled on {task_id}: no activity for {elapsed_secs}s")
                }
            }
            Self::AgentRegistered { agent_name, .. } => {
                format!("{agent_name} registered")
            }
            Self::EpicStarted {
                epic_id,
                epic_title,
            } => {
                format!("Epic {epic_id} started: {epic_title}")
            }
            Self::EpicCompleted { epic_id } => {
                format!("Epic {epic_id} completed")
            }
            Self::EpicAllSubtasksClosed {
                epic_id,
                epic_title,
            } => {
                format!(
                    "All subtasks of epic '{epic_title}' ({epic_id}) are closed — ready to close epic"
                )
            }
        }
    }

    /// Get a unique key for debouncing this event
    ///
    /// Events with the same key are considered duplicates within the debounce window.
    pub fn debounce_key(&self) -> String {
        match self {
            Self::QaWalkAttention { key, .. } => key.clone(),
            Self::SupervisorStalled { occurrence, .. } => {
                format!("supervisor_stalled:{occurrence}")
            }
            Self::TaskAssigned {
                task_id, worker, ..
            } => {
                format!("assigned:{task_id}:{worker}")
            }
            Self::TaskCompleted {
                task_id, worker, ..
            } => {
                format!("completed:{task_id}:{worker}")
            }
            Self::TaskBlocked {
                task_id, worker, ..
            } => {
                format!("blocked:{task_id}:{worker}")
            }
            Self::WorkerIdle { worker, .. } => {
                format!("idle:{worker}")
            }
            Self::WorkerStalled {
                worker, escalate, ..
            } => {
                format!("stalled:{worker}:{escalate}")
            }
            Self::AgentRegistered { agent_id, .. } => {
                format!("registered:{agent_id}")
            }
            Self::EpicStarted { epic_id, .. } => {
                format!("epic_started:{epic_id}")
            }
            Self::EpicCompleted { epic_id } => {
                format!("epic_completed:{epic_id}")
            }
            Self::EpicAllSubtasksClosed { epic_id, .. } => {
                format!("epic_all_subtasks_closed:{epic_id}")
            }
        }
    }

    /// Get the event type as a string (for recording export)
    pub fn event_type(&self) -> &'static str {
        match self {
            Self::QaWalkAttention { .. } => "qa_walk_attention",
            Self::SupervisorStalled { .. } => "supervisor_stalled",
            Self::TaskAssigned { .. } => "task_assigned",
            Self::TaskCompleted { .. } => "task_completed",
            Self::TaskBlocked { .. } => "task_blocked",
            Self::WorkerIdle { .. } => "worker_idle",
            Self::WorkerStalled { .. } => "worker_stalled",
            Self::AgentRegistered { .. } => "agent_registered",
            Self::EpicStarted { .. } => "epic_started",
            Self::EpicCompleted { .. } => "epic_completed",
            Self::EpicAllSubtasksClosed { .. } => "epic_all_subtasks_closed",
        }
    }

    /// Convert event data to JSON (for recording export)
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            Self::QaWalkAttention { key, text } => serde_json::json!({"key": key, "text": text}),
            Self::SupervisorStalled {
                next_step,
                occurrence,
                actionable_idle_secs,
                ..
            } => serde_json::json!({
                "next_step": next_step.next_step_text(),
                "occurrence": occurrence,
                "actionable_idle_secs": actionable_idle_secs,
            }),
            Self::TaskAssigned {
                task_id,
                task_title,
                worker,
            } => serde_json::json!({
                "task_id": task_id,
                "task_title": task_title,
                "worker": worker,
            }),
            Self::TaskCompleted {
                task_id,
                task_title,
                worker,
            } => serde_json::json!({
                "task_id": task_id,
                "task_title": task_title,
                "worker": worker,
            }),
            Self::TaskBlocked {
                task_id,
                task_title,
                worker,
            } => serde_json::json!({
                "task_id": task_id,
                "task_title": task_title,
                "worker": worker,
            }),
            Self::WorkerIdle {
                worker,
                active_task,
            } => {
                let mut value = serde_json::json!({
                    "worker": worker,
                });
                if let Some(task) = active_task {
                    value["task_id"] = serde_json::Value::String(task.task_id.clone());
                    value["task_title"] = serde_json::Value::String(task.task_title.clone());
                    value["task_state"] = serde_json::Value::String(task.task_status.to_string());
                    if let Some(reason) = task.close_rejected_reason.as_deref() {
                        value["close_rejected"] = serde_json::Value::Bool(true);
                        value["close_rejected_reason"] =
                            serde_json::Value::String(reason.to_string());
                    }
                }
                value
            }
            Self::WorkerStalled {
                worker,
                task_id,
                elapsed_secs,
                escalate,
            } => serde_json::json!({
                "worker": worker,
                "task_id": task_id,
                "elapsed_secs": elapsed_secs,
                "escalate": escalate,
            }),
            Self::AgentRegistered {
                agent_id,
                agent_name,
            } => serde_json::json!({
                "agent_id": agent_id,
                "agent_name": agent_name,
            }),
            Self::EpicStarted {
                epic_id,
                epic_title,
            } => serde_json::json!({
                "epic_id": epic_id,
                "epic_title": epic_title,
            }),
            Self::EpicCompleted { epic_id } => serde_json::json!({
                "epic_id": epic_id,
            }),
            Self::EpicAllSubtasksClosed {
                epic_id,
                epic_title,
            } => serde_json::json!({
                "epic_id": epic_id,
                "epic_title": epic_title,
            }),
        }
    }
}
