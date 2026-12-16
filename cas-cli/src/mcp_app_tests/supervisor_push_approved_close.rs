//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/supervisor_push/tests.rs` that need the `cas` application.

use cas_store::{AgentStore, PromptQueueStore, SqliteAgentStore, SqlitePromptQueueStore, TaskStore};
use cas_types::{AgentRole, Task, TaskStatus};
use chrono::Utc;
use serde_json::json;
use tempfile::TempDir;

use crate::mcp::CasCore;
use crate::mcp::tools::core::task::lifecycle::supervisor_push::{
    ApprovedCloseRecovery, LIFECYCLE_WAKE_SOURCE_PREFIX, agent_in_session,
    queue_approved_verification_close_recovery, reconcile_blocked_task_alert,
};
use crate::test_env_guard::TestEnvGuard;

#[tokio::test]
async fn approved_no_delivery_alert_explains_held_auto_close_cas_26d0() {
    let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "sess-held"), ("CAS_AGENT_ROLE", "supervisor")]);
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let agents = crate::store::open_agent_store(root).unwrap();
    for (id, role) in [("sup", AgentRole::Supervisor), ("worker", AgentRole::Worker)] {
        agents.register(&agent_in_session(id, id, role, "sess-held")).unwrap();
    }
    let tasks = crate::store::open_task_store_local(root).unwrap();
    let mut task = Task::new("cas-held-842d".into(), "Held no-delivery close".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some("worker".into());
    tasks.add(&task).unwrap();
    let dispatch = cas_store::create_verification_dispatch(root, &task.id, "worker", "sup",
        Utc::now() + chrono::Duration::minutes(10)).unwrap();
    task.status = TaskStatus::Blocked;
    task.pending_verification = true;
    task.notes = format!("[{}] 🚫 BLOCKER {}", Utc::now().format("%Y-%m-%d %H:%M"),
        crate::mcp::tools::core::task::block_hold::verification_wait_note(&dispatch.id));
    task.deliverables.no_delivery_close_intent = Some(cas_types::NoDeliveryCloseIntent {
        dispatch_id:dispatch.id.clone(), reason:"No source change".into(), assignee:Some("previous-worker".into()), no_code_proof: None,
    });
    tasks.update(&task).unwrap();
    let core = CasCore::with_daemon(root.to_path_buf(), None, None);
    core.set_agent_id_for_testing("sup".into());
    let response = core.cas_verification_add(rmcp::handler::server::wrapper::Parameters(
        serde_json::from_value(json!({"task_id":task.id, "dispatch_id":dispatch.id,
            "status":"approved", "summary":"No delivery reviewed"})).unwrap())).await.unwrap();
    assert_ne!(response.is_error, Some(true), "{response:?}");
    assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::Blocked);
    let current = cas_store::get_verification_dispatch(root, &dispatch.id).unwrap();
    reconcile_blocked_task_alert(root, &task.id, current.resolved_at.unwrap() + chrono::Duration::minutes(5)).unwrap();
    let rows = crate::store::open_prompt_queue_store(root).unwrap().peek_all(50).unwrap();
    let alerts = rows.iter().filter(|row| row.source.starts_with(LIFECYCLE_WAKE_SOURCE_PREFIX)).collect::<Vec<_>>();
    assert_eq!(alerts.len(), 1, "{rows:?}");
    // pin: no-delivery approval finishes close automatically; a hold requires supervisor repair, never a worker retry.
    assert!(alerts[0].prompt.contains("no-delivery") && !alerts[0].prompt.contains("worker has not retried close"),
        "held auto-close must name the action its supervisor owns: {}", alerts[0].prompt);
    // GH #2383: the alert relays the exact gate the held close recorded.
    let notes = tasks.get(&task.id).unwrap().notes;
    let gate = crate::mcp::tools::core::task::lifecycle::merge_close::no_delivery_close_hold(&notes, &dispatch.id).expect("held close records its gate");
    assert!(alerts[0].prompt.contains(gate), "{}", alerts[0].prompt);
}

#[test]
fn approved_verification_recovery_keeps_owner_and_independent_holds_cas_abb0() {
    let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "foreign-session")]);
    let temp = TempDir::new().unwrap();
    let agents = SqliteAgentStore::open(temp.path()).unwrap();
    agents.init().unwrap();
    let mut owner = agent_in_session("owner-id", "owner", AgentRole::Supervisor, "owner-session");
    owner.metadata.insert("supervisor_cli".into(), "codex".into());
    let foreign = agent_in_session("foreign-id", "foreign", AgentRole::Supervisor, "foreign-session");
    agents.register(&owner).unwrap();
    agents.register(&foreign).unwrap();
    let tasks = cas_store::SqliteTaskStore::open(temp.path()).unwrap();
    tasks.init().unwrap();
    let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
    queue.init().unwrap();
    let mut expected = 0;
    for (name, status, verification_wait, eligible) in [
        ("working", TaskStatus::InProgress, false, true),
        ("parked", TaskStatus::AwaitingMerge, false, true),
        ("waiting", TaskStatus::Blocked, true, true),
        ("held", TaskStatus::Blocked, false, false),
        ("closed", TaskStatus::Closed, false, false),
        ("open", TaskStatus::Open, false, false),
    ] {
        let mut task = Task::new(format!("cas-recovery-{name}"), "Approved no-code task".into());
        task.status = status;
        task.assignee = Some("retired-worker".into());
        let dispatch = cas_store::create_verification_dispatch(
            temp.path(), &task.id, "retired-worker", &owner.id,
            chrono::Utc::now() + chrono::Duration::minutes(10),
        ).unwrap();
        if status == TaskStatus::Blocked {
            let blocker = if verification_wait {
                crate::mcp::tools::core::task::block_hold::verification_wait_note(&dispatch.id)
            } else {
                "Waiting on the operator's scope decision".into()
            };
            task.notes = format!("[{}] 🚫 BLOCKER {blocker}", dispatch.requested_at.format("%Y-%m-%d %H:%M"));
        }
        tasks.add(&task).unwrap();
        let first = queue_approved_verification_close_recovery(temp.path(), &task, &dispatch).unwrap();
        let retry = queue_approved_verification_close_recovery(temp.path(), &task, &dispatch).unwrap();
        assert_eq!(first, retry, "{name}: recovery replay must be idempotent");
        assert_eq!(matches!(first, ApprovedCloseRecovery::Queued), eligible, "{name}");
        expected += usize::from(eligible);
        let rows = queue.peek_all(20).unwrap();
        assert_eq!(rows.len(), expected, "{name}");
        assert!(rows.iter().all(|row| row.target == owner.name
            && row.factory_session.as_deref() == Some("owner-session")), "{rows:?}");
        // pin: recovery commands must use the actual recipient's registered harness alias.
        assert!(rows.iter().all(|row| row.prompt.contains("mcp__cs__task action=close")), "{rows:?}");
        assert_eq!(tasks.get(&task.id).unwrap().status, status, "routing cannot lift holds");
    }
}
