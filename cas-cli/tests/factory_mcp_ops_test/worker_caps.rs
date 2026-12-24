use super::*;

/// Prowl, Dec 16: a task-bound spawn was admitted while an earlier one was
/// still starting, and worker_status then read "project 9/8". `env` is at 8/8;
/// `running` is one of its live workers.
pub(super) async fn starting_spawn_holds_its_slot(env: &FactoryTestEnv, running: &str) {
    env.spawn_queue().clear().unwrap();
    env.register_stale_worker_with_clone_path("dead-row", "/nonexistent", 3600);
    let status = || async {
        let response = env.service.factory_request(Parameters(factory_req("worker_status"))).await.unwrap();
        get_text(&response).split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let spawn_task = |id: &str| {
        let mut req = factory_req("spawn_workers");
        req.task_id = Some(id.into());
        env.service.factory_request(Parameters(req))
    };
    for id in ["cas-cap1", "cas-cap2"] {
        env.task_store().add(&Task::new(id.into(), id.into())).unwrap();
    }
    let text = status().await;
    assert!(text.contains("project 8/8"), "the dead row holds no slot: {text}");
    let refused = spawn_task("cas-cap1").await.unwrap_err().message;
    assert!(refused.contains("project 8/8"), "{refused}");
    assert!(env.spawn_queue().peek(10).unwrap().is_empty());

    let mut freed = env.agent_store().get(running).unwrap();
    freed.status = AgentStatus::Shutdown;
    env.agent_store().update(&freed).unwrap();
    assert!(status().await.contains("project 7/8"));
    spawn_task("cas-cap1").await.expect("the freed slot admits one task-bound worker");
    let queued = env.spawn_queue().peek(10).unwrap();
    assert_eq!(queued.len(), 1);
    // Queued, then taken by the daemon but not registered: the slot is held.
    for state in [None, Some(cas_store::SpawnLifecycleState::Provisioning)] {
        if let Some(state) = state {
            env.spawn_queue().mark_processed(queued[0].id).unwrap();
            env.spawn_queue().record_spawn_state(queued[0].id, state, None, None).unwrap();
        }
        let text = status().await;
        assert!(text.contains("project 8/8"), "{text}");
        let refused = spawn_task("cas-cap2").await.unwrap_err().message;
        assert!(refused.contains("project 8/8"), "{refused}");
    }
    // A request its daemon abandoned must not hold the slot for good.
    rusqlite::Connection::open(env.cas_root.join("cas.db")).unwrap()
        .execute("UPDATE spawn_queue SET created_at = ?1", [(chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339()])
        .unwrap();
    assert!(status().await.contains("project 7/8"));
}

/// Session metadata that puts a second project in the machine census.
pub(super) fn write_other_session(user: &std::path::Path, project: &std::path::Path) {
    let sessions = user.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::write(sessions.join("other.json"), serde_json::json!({
        "name": "other", "created_at": "2026-11-18T15:06:00Z", "daemon_pid": 0,
        "socket_path": "/nonexistent", "supervisor": {"name": "other-sup", "pid": null, "worktree_path": null},
        "workers": [], "project_dir": project.display().to_string(),
    }).to_string()).unwrap();
}
