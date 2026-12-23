//! `supervisor_notices` tests that need nothing from the `cas` application.

use crate::supervisor_notices::*;
use cas_types::{Agent, AgentRole, TaskType};
use crate::store::{open_agent_store, open_prompt_queue_store, open_task_store};

/// The cleanup reads its epics, then writes. A successor that arrives in
/// between keeps what it adopted, and what it has not yet touched.
#[test]
fn orphan_cleanup_spares_a_successor_that_arrived_after_its_snapshot_cas_7a27() {
    let temp = tempfile::TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let agents = open_agent_store(&root).unwrap();
    let tasks = open_task_store(&root).unwrap();
    let ending = Agent::new_with_role("reused-id".into(), "owner".into(), AgentRole::Supervisor);
    agents.register(&ending).unwrap();
    let mut epic = cas_types::Task::new("cas-reused".into(), "Reused".into());
    epic.task_type = TaskType::Epic;
    epic.epic_verification_owner = Some(ending.id.clone());
    tasks.add(&epic).unwrap();
    let snapshot = tasks.get(&epic.id).unwrap();
    assert!(clear_orphaned_owner(&root, &ending, &snapshot, "control").unwrap());
    assert_eq!(tasks.get(&epic.id).unwrap().epic_verification_owner, None);

    for adopts in [false, true] {
        let mut owned = tasks.get(&epic.id).unwrap();
        owned.epic_verification_owner = Some(ending.id.clone());
        tasks.update(&owned).unwrap();
        let snapshot = tasks.get(&epic.id).unwrap();
        // The same ID starts again as a new incarnation.
        let mut successor = agents.get(&ending.id).unwrap();
        successor.registered_at = snapshot.updated_at.max(successor.registered_at) + chrono::Duration::seconds(1);
        agents.update(&successor).unwrap();
        if adopts {
            let mut adopted = tasks.get(&epic.id).unwrap();
            adopted.title = "Adopted".into();
            adopted.updated_at = chrono::Utc::now() + chrono::Duration::seconds(1);
            tasks.update(&adopted).unwrap();
        }
        let before = tasks.get(&epic.id).unwrap();
        assert!(!clear_orphaned_owner(&root, &ending, &snapshot, "late").unwrap(), "adopts={adopts}");
        let after = tasks.get(&epic.id).unwrap();
        assert_eq!(after.epic_verification_owner, Some(ending.id.clone()), "adopts={adopts}");
        assert_eq!((after.title, after.notes, after.updated_at), (before.title, before.notes, before.updated_at));
        // The loop's next successor is the registration that ends next.
        let ended = agents.get(&ending.id).unwrap();
        assert!(clear_orphaned_owner(&root, &ended, &tasks.get(&epic.id).unwrap(), "next end").unwrap());
    }
}

#[test]
fn superseded_session_end_preserves_epic_ownership() {
    let temp = tempfile::TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let agents = open_agent_store(&root).unwrap();
    let tasks = open_task_store(&root).unwrap();
    let mut agent = Agent::new_with_role("old-id".into(), "rebound".into(), AgentRole::Supervisor);
    agent.cc_session_id = Some("new-id".into());
    agents.register(&agent).unwrap();
    let mut epic = cas_types::Task::new("cas-preserve".into(), "Preserve".into());
    epic.task_type = TaskType::Epic;
    epic.epic_verification_owner = Some(agent.id.clone());
    tasks.add(&epic).unwrap();
    crate::handlers::cleanup_agent_leases(&root, &agent.id);
    assert_eq!(
        tasks.get(&epic.id).unwrap().epic_verification_owner,
        epic.epic_verification_owner
    );
    assert!(agents.get(&agent.id).is_ok());
    assert_eq!(
        open_prompt_queue_store(&root)
            .unwrap()
            .pending_count()
            .unwrap(),
        0
    );
}
