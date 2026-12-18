use crate::factory::director::data::{ActiveLeaseSummary, AgentSummary, DirectorStores};
use crate::factory::director::events::*;
use cas_store::{AgentStore, EventStore, PendingReason, PromptQueueStore, TaskStore};
use cas_types::{
    Agent, AgentRole, AgentStatus, Dependency, DependencyType, QaVerdict, Task, TaskStatus,
    TaskTerminalOutcome, TaskType,
};

#[path = "task_and_epic.rs"]
pub mod task_and_epic;
#[path = "worker_idle.rs"]
pub mod worker_idle;
#[path = "worker_stall.rs"]
pub mod worker_stall;

fn make_task(id: &str, title: &str, status: TaskStatus, assignee: Option<&str>) -> TaskSummary {
    TaskSummary {
        id: id.to_string(),
        title: title.to_string(),
        status,
        priority: cas_types::Priority::MEDIUM,
        assignee: assignee.map(String::from),
        task_type: TaskType::Task,
        epic: None,
        branch: None,
        updated_at: None,
        epic_verification_owner: None,
    }
}

fn make_epic(id: &str, title: &str, status: TaskStatus) -> TaskSummary {
    TaskSummary {
        id: id.to_string(),
        title: title.to_string(),
        status,
        priority: cas_types::Priority::HIGH,
        assignee: None,
        task_type: TaskType::Epic,
        epic: None,
        branch: None,
        updated_at: None,
        epic_verification_owner: None,
    }
}

fn make_epic_with_branch(id: &str, title: &str, status: TaskStatus, branch: &str) -> TaskSummary {
    TaskSummary {
        id: id.to_string(),
        title: title.to_string(),
        status,
        priority: cas_types::Priority::HIGH,
        assignee: None,
        task_type: TaskType::Epic,
        epic: None,
        branch: Some(branch.to_string()),
        updated_at: None,
        epic_verification_owner: None,
    }
}

fn make_agent(id: &str, name: &str, current_task: Option<&str>) -> AgentSummary {
    AgentSummary {
        id: id.to_string(),
        name: name.to_string(),
        status: AgentStatus::Active,
        // Most detector tests model an established worker. Spawn-window tests
        // override this explicitly with a fresh registration timestamp.
        registered_at: chrono::Utc::now() - chrono::Duration::minutes(5),
        current_task: current_task.map(String::from),
        latest_activity: None,
        last_heartbeat: Some(chrono::Utc::now()),
        pending_messages: 0,
        pending_supervisor_messages: 0,
        latest_supervisor_message_at: None,
        active_lease: None,
        effort: None,
        qa_reviewer_between_rounds: false,
    }
}

/// Helper: build an idle-agent snapshot with a single factory worker.
fn idle_data_for(agent_id: &str, agent_name: &str) -> DirectorData {
    DirectorData {
        ready_tasks: vec![],
        in_progress_tasks: vec![],
        epic_tasks: vec![],
        agents: vec![make_agent(agent_id, agent_name, None)],
        activity: vec![],
        agent_id_to_name: [(agent_id.to_string(), agent_name.to_string())]
            .into_iter()
            .collect(),
        changes: vec![],
        git_loaded: true,
        reminders: vec![],
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    }
}

/// Helper: build a working-agent snapshot with one task assigned to a single factory worker.
fn working_data_for(
    agent_id: &str,
    agent_name: &str,
    task_id: &str,
    task_title: &str,
) -> DirectorData {
    DirectorData {
        ready_tasks: vec![],
        in_progress_tasks: vec![make_task(
            task_id,
            task_title,
            TaskStatus::InProgress,
            Some(agent_id),
        )],
        epic_tasks: vec![],
        agents: vec![make_agent(agent_id, agent_name, Some(task_id))],
        activity: vec![],
        agent_id_to_name: [(agent_id.to_string(), agent_name.to_string())]
            .into_iter()
            .collect(),
        changes: vec![],
        git_loaded: true,
        reminders: vec![],
        epic_closed_counts: HashMap::new(),
        start_gated_task_ids: Default::default(),
        merge_pipeline_states: Default::default(),
    }
}
