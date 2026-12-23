//! `preassigned_start_message_order` tests that need nothing from the `cas` application.

use crate::CasCore;
use crate::tools::types::TaskStartRequest;
use crate::types::{AgentRole, Task, TaskStatus};
use rmcp::handler::server::wrapper::Parameters;
use tempfile::TempDir;
use crate::test_fixtures::preassigned_start_message_order::*;

#[tokio::test]
async fn queued_spawn_time_supervisor_message_is_surfaced_before_preassigned_start() {
    let temp = TempDir::new().expect("temp project");
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    let task_store = core.open_task_store().expect("task store");
    let agent_store = core.open_agent_store().expect("agent store");
    let prompt_queue =
        crate::store::open_prompt_queue_store(temp.path()).expect("prompt queue");
    let factory_session = "factory-spawn-order";
    let worker_name = "patient-otter-42";
    let supervisor_name = "careful-supervisor-7";

    register_agent(
        agent_store.as_ref(),
        "supervisor-agent",
        supervisor_name,
        AgentRole::Supervisor,
        factory_session,
    );

    let correction_id = prompt_queue
        .enqueue_with_session(
            supervisor_name,
            worker_name,
            "Spawn-time correction: do not touch generated files.",
            factory_session,
        )
        .expect("queue correction before worker registration");

    let mut task = Task::new("cas-spawn-order".into(), "pre-assigned task".into());
    task.assignee = Some(worker_name.into());
    task_store.add(&task).expect("pre-assign task");

    // Registration completes only after the correction is durable. The
    // daemon-generated task brief arrives later and must not itself defer
    // the normal start path.
    register_agent(
        agent_store.as_ref(),
        "worker-agent",
        worker_name,
        AgentRole::Worker,
        factory_session,
    );
    let brief_id = prompt_queue
        .enqueue_with_session(
            "director",
            worker_name,
            "You were spawned for cas-spawn-order; start it now.",
            factory_session,
        )
        .expect("queue task brief after registration");
    core.set_agent_id_for_testing("worker-agent".into());

    let deferred = core
        .cas_task_start_with_options(Parameters(TaskStartRequest {
            id: task.id.clone(),
            brief: Some(true),
            force: None,
        }))
        .await
        .expect_err("the correction must win the race with start");

    assert_eq!(
        task_store.get(&task.id).unwrap().status,
        TaskStatus::Open,
        "the message must be delivered before the start transition"
    );
    assert!(
        agent_store
            .list_agent_leases("worker-agent")
            .unwrap()
            .is_empty(),
        "a deferred start must not claim a lease"
    );
    assert_eq!(
        prompt_queue
            .peek_unseen_for_recipient(worker_name, Some(factory_session), 10)
            .unwrap()
            .iter()
            .map(|row| row.id)
            .collect::<Vec<_>>(),
        vec![brief_id],
        "only the supervisor correction is surfaced; the task brief stays on its normal path"
    );

    core.cas_task_start_with_options(Parameters(TaskStartRequest {
        id: task.id.clone(),
        brief: Some(true),
        force: None,
    }))
    .await
    .expect("the retry starts immediately once corrections are drained");
    assert_eq!(
        task_store.get(&task.id).unwrap().status,
        TaskStatus::InProgress
    );
    // cas-3e412: the supervisor assigned this work; a start is not relayed back.
    assert!(
        prompt_queue
            .peek_unseen_for_recipient(supervisor_name, Some(factory_session), 10)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        crate::store::open_supervisor_queue_store(temp.path())
            .unwrap()
            .pending_count("supervisor-agent")
            .unwrap(),
        0
    );
}

/// Communication contract v2, P3.7 (cas-ee68 with cas-6853): an ordinary
/// broadcast sent before a worker registered never defers its task start.
/// Standing policy marked sticky is still delivered before the start.
#[tokio::test]
async fn ct2_p3_pre_registration_broadcast_never_gates_start() {
    let temp = TempDir::new().expect("temp project");
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    let task_store = core.open_task_store().expect("task store");
    let agent_store = core.open_agent_store().expect("agent store");
    let prompt_queue =
        crate::store::open_prompt_queue_store(temp.path()).expect("prompt queue");
    let factory_session = "factory-p37";
    let supervisor_name = "careful-supervisor-8";
    register_agent(
        agent_store.as_ref(),
        "supervisor-agent",
        supervisor_name,
        AgentRole::Supervisor,
        factory_session,
    );
    let stale = prompt_queue
        .enqueue_with_session(
            supervisor_name,
            "all_workers",
            "Merge the epic before you park.",
            factory_session,
        )
        .expect("old broadcast");
    let policy = prompt_queue
        .enqueue_with_session(
            supervisor_name,
            "all_workers",
            "Standing policy: never merge newer epic tips.",
            factory_session,
        )
        .expect("policy broadcast");
    prompt_queue
        .stamp_broadcast_policy(policy, None, true)
        .expect("mark policy sticky");
    {
        let conn = rusqlite::Connection::open(temp.path().join("cas.db")).expect("db");
        conn.execute(
            "UPDATE prompt_queue SET created_at = ?1 WHERE id IN (?2, ?3)",
            rusqlite::params![
                (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339(),
                stale,
                policy
            ],
        )
        .expect("backdate broadcasts");
    }

    for (agent_id, worker_name, task_id) in [
        ("late-a", "late-worker-a", "cas-p37a"),
        ("late-b", "late-worker-b", "cas-p37b"),
    ] {
        let mut task = Task::new(task_id.into(), "pre-assigned task".into());
        task.assignee = Some(worker_name.into());
        task_store.add(&task).expect("pre-assign task");
        register_agent(
            agent_store.as_ref(),
            agent_id,
            worker_name,
            AgentRole::Worker,
            factory_session,
        );
    }

    core.set_agent_id_for_testing("late-a".into());
    let deferred = core
        .cas_task_start_with_options(Parameters(TaskStartRequest {
            id: "cas-p37a".into(),
            brief: Some(true),
            force: None,
        }))
        .await
        .expect_err("standing policy is delivered before the start");

    core.cas_task_start_with_options(Parameters(TaskStartRequest {
        id: "cas-p37a".into(),
        brief: Some(true),
        force: None,
    }))
    .await
    .expect("the stale broadcast never gates the retry");

    assert_eq!(
        prompt_queue
            .peek_unseen_for_recipient("late-worker-b", Some(factory_session), 10)
            .unwrap()
            .iter()
            .map(|row| row.id)
            .collect::<Vec<_>>(),
        vec![policy],
        "the stale broadcast is not in a late worker's inbox at all"
    );
    assert_eq!(task_store.get("cas-p37a").unwrap().status, TaskStatus::InProgress);
}
