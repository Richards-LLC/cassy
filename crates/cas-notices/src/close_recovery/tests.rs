use super::*;
use crate::test_support::agent_in_session;
use cas_runtime::test_env_guard::TestEnvGuard;
use cas_store::{AgentStore, PromptQueueStore, SqliteAgentStore, SqlitePromptQueueStore, TaskStore};
use cas_types::{AgentRole, Task};
use tempfile::TempDir;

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
                crate::holds::verification_wait_note(&dispatch.id)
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
