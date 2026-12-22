//! Fixtures shared by `workflow_tests::factory_worker_check_capacity` and `cas-cli/src/workflow_app_tests/factory_worker_check/capacity.rs`.

use std::path::{Path, PathBuf};

#[cfg(unix)]
pub fn capacity_test_root(base: &Path, cap: usize) -> PathBuf {
    let root = base.join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("config.toml"),
        format!("[factory]\nmax_concurrent_builders={cap}\n"),
    )
    .unwrap();
    crate::store::open_agent_store(&root).unwrap().init().unwrap();
    crate::store::open_task_store(&root).unwrap().init().unwrap();
    root
}

#[cfg(unix)]
pub fn register_capacity_worker(
    root: &Path,
    worker_id: &str,
    worker_name: &str,
    task_id: &str,
    priority: cas_types::Priority,
    checkout: &Path,
) {
    use crate::store::{open_agent_store, open_task_store};
    use cas_types::{Agent, AgentRole, Task, TaskStatus};

    let agents = open_agent_store(root).unwrap();
    let tasks = open_task_store(root).unwrap();
    let mut agent = Agent::new_with_role(
        worker_id.into(),
        worker_name.into(),
        AgentRole::Worker,
    );
    agent.factory_session = Some(format!("session-{worker_name}"));
    agent
        .metadata
        .insert("clone_path".into(), checkout.display().to_string());
    agents.register(&agent).unwrap();
    let mut task = Task::new(task_id.into(), "wait for a builder slot".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some(worker_name.into());
    task.priority = priority;
    tasks.add(&task).unwrap();
    agents
        .try_claim(task_id, worker_id, 3600, Some("working"))
        .unwrap();
}
