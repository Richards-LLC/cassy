use super::*;

/// GH #2485: a landed delivery's held close is told to the supervisor that
/// owns its train, never to whichever supervisor's pass adopted it. A train or
/// worker this machine never registered belongs to a peer, who tells its own.
#[test]
fn held_delivery_recovery_reaches_only_its_owner_gh_2485() {
    let temp = tempfile::TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let agents = open_agent_store(&root).unwrap();
    for (id, name, role, session) in [
        ("local-sup", "soundwave", AgentRole::Supervisor, "local-session"),
        ("owner-sup", "owner", AgentRole::Supervisor, "owner-session"),
        ("owner-worker", "worker", AgentRole::Worker, "owner-session"),
    ] {
        let mut agent = Agent::new_with_role(id.into(), name.into(), role);
        agent.factory_session = Some(session.into());
        agents.register(&agent).unwrap();
    }
    let tasks = open_task_store(&root).unwrap();
    let mut train = cas_types::Task::new("cas-train".into(), "Train".into());
    train.task_type = TaskType::Epic;
    tasks.add(&train).unwrap();
    let mut task = cas_types::Task::new("cas-delivery".into(), "Delivery".into());
    task.assignee = Some("worker".into());
    tasks.add(&task).unwrap();
    tasks.add_dependency(&cas_types::Dependency::new(
        task.id.clone(), train.id.clone(), cas_types::DependencyType::ParentChild,
    )).unwrap();
    let recipient = |task: &cas_types::Task| delivery_recovery_recipient(&root, task, Some("local-session")).unwrap().map(|to| to.id);

    train.epic_verification_owner = Some("owner-sup".into());
    tasks.update(&train).unwrap();
    assert_eq!(recipient(&task).as_deref(), Some("owner-sup"), "a distinct live owner still gets it");
    train.epic_verification_owner = Some("remote-sup".into());
    tasks.update(&train).unwrap();
    assert_eq!(recipient(&task), None, "a peer's train is the peer's to tell");
    train.epic_verification_owner = None;
    tasks.update(&train).unwrap();
    assert_eq!(recipient(&task).as_deref(), Some("owner-sup"), "an ownerless train follows its worker's session");
    task.assignee = Some("remote-worker".into());
    assert_eq!(recipient(&task), None, "a peer's worker is the peer's to tell");
}
