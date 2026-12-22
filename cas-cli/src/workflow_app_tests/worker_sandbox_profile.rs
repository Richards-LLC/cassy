//! `worker_sandbox_profile` through the `cas` application: spawn specs,
//! worker registration and the relaunch recipe.

use crate::worker_sandbox_profile::*;
use crate::test_env_guard::TestEnvGuard;
use crate::worker_lifecycle::Application;

use cas_store::AgentStore;
use cas_types::{Agent, AgentRole};

use crate::mcp::daemon;
use crate::mcp::tools::service::factory_ops;

trait SandboxTestHooks {
    fn spawn_spec_json(&self, cli: &str) -> Result<String, String>;
    fn apply_worker_metadata(&self, worker: &mut Agent);
    fn register_worker(&self, agents: &dyn AgentStore, worker: &Agent) -> cas_store::Result<Agent>;
}

impl SandboxTestHooks for Application {
    fn spawn_spec_json(&self, cli: &str) -> Result<String, String> {
        factory_ops::build_spawn_spec_json(Some(cli), None, None)
    }

    fn apply_worker_metadata(&self, worker: &mut Agent) {
        daemon::apply_factory_worker_metadata(worker, None);
    }

    fn register_worker(&self, agents: &dyn AgentStore, worker: &Agent) -> cas_store::Result<Agent> {
        daemon::register_with_role_reconciliation(agents, worker, Some(AgentRole::Worker))
    }
}

/// A start the launched profile does not grant queues exactly one recycle of
/// that worker; a start it grants, or an unsandboxed worker's, queues none.
#[test]
fn starting_an_ungranted_task_relaunches_the_sandboxed_worker() {
    let mut env = TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let mut worker = Agent::new_with_role("w-id".into(), "w".into(), AgentRole::Worker);
    worker.factory_session = Some("s".into());
    let queue = crate::store::open_spawn_queue_store(&root).unwrap();

    record_launched_tasks(&mut worker);
    assert!(!relaunch_for_started_task(&root, &worker, "cas-b").unwrap(), "unsandboxed");

    env.set(cas_mux::worker_sandbox::SANDBOX_ENV, cas_mux::worker_sandbox::SHADOW);
    env.set(cas_mux::worker_sandbox::TASKS_ENV, "cas-a");
    let mut spawned: cas_mux::WorkerSpec = serde_json::from_str(
        &Application.spawn_spec_json("claude").unwrap(),
    )
    .unwrap();
    spawned.name = Some(worker.name.clone());
    assert_eq!(spawned.model.as_deref(), Some(cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Claude)));
    assert_eq!(spawned.effort, Some(cas_factory::default_worker_effort_for_cli(cas_mux::SupervisorCli::Claude)));
    let effort = spawned.effort.map(|effort| effort.to_string());
    let pane = cas_pty::PtyConfig::claude(
        &worker.name,
        "worker",
        temp.path().into(),
        None,
        None,
        None,
        spawned.model.as_deref(),
        effort.as_deref(),
        None,
    );
    env.remove("CAS_FACTORY_WORKER_ACCOUNT_DIR");
    for (key, value) in pane.env {
        if key.starts_with("CAS_FACTORY_WORKER_") {
            env.set(&key, &value);
        }
    }
    Application.apply_worker_metadata(&mut worker);
    let agents = crate::store::open_agent_store(&root).unwrap();
    Application.register_worker(agents.as_ref(), &worker).unwrap();
    let hook = serde_json::from_value(serde_json::json!({
        "session_id": worker.id,
        "hook_event_name": "SessionStart",
        "cwd": temp.path(),
        "model": "claude-opus-5-5",
        "effort": {"level": "high"},
    }))
    .unwrap();
    crate::agent_model::record_hook(&root, "SessionStart", &hook);
    let worker = agents.get(&worker.id).unwrap();
    assert_eq!(
        crate::agent_model::AgentModel::from_agent(&worker).effort.as_deref(),
        Some("high"),
    );
    assert!(!relaunch_for_started_task(&root, &worker, "cas-a").unwrap(), "granted");
    assert!(queue.peek(100).unwrap().is_empty());
    assert!(relaunch_for_started_task(&root, &worker, "cas-b").unwrap());
    assert!(relaunch_for_started_task(&root, &worker, "cas-b").unwrap());
    let requests = queue.peek(100).unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].action, cas_store::SpawnAction::Recycle);
    let relaunched: cas_mux::WorkerSpec =
        serde_json::from_str(requests[0].worker_spec.as_deref().unwrap()).unwrap();
    assert_eq!(relaunched, spawned);
}
