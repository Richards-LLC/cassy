use super::*;

/// Prowl, Dec 16: a task-bound spawn was admitted while an earlier one was
/// still starting, and worker_status then read "project 9/8". `env` is at 8/8;
/// `running` are live workers it may stop.
pub(super) async fn starting_spawn_holds_its_slot(env: &FactoryTestEnv, user: &std::path::Path, running: &[String]) {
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

    let stop = |id: &str| {
        let mut freed = env.agent_store().get(id).unwrap();
        freed.status = AgentStatus::Shutdown;
        env.agent_store().update(&freed).unwrap();
    };
    stop(&running[0]);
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

    // An unnamed batch with no session, claimed by session "booting": each
    // worker counts once as it is provisioned, gets a pane, then registers.
    stop(&running[1]);
    let mut batch = factory_req("spawn_workers");
    batch.count = Some(2);
    env.service.factory_request(Parameters(batch)).await.expect("two slots are free");
    assert!(status().await.contains("project 8/8"));
    let queue = env.spawn_queue();
    let id = queue.poll("booting", 10).unwrap()[0].id;
    let names = ["boot-a", "boot-b"];
    for name in names {
        for state in [cas_store::SpawnLifecycleState::Provisioning, cas_store::SpawnLifecycleState::Launched] {
            queue.record_spawn_state(id, state, Some(name), None).unwrap();
        }
    }
    write_session(user, "booting", env.cas_root.parent().unwrap(), &names);
    let text = status().await;
    assert!(text.contains("project 8/8"), "panes: {text}");
    for (name, session) in names.into_iter().zip([Some("booting"), None]) {
        let mut agent = Agent::new(name.into(), name.into());
        agent.role = AgentRole::Worker;
        agent.factory_session = session.map(Into::into);
        env.agent_store().register(&agent).unwrap();
        for step in ["registered", "confirmed"] {
            if step == "confirmed" {
                queue.record_spawn_state(id, cas_store::SpawnLifecycleState::Registered, Some(name), None).unwrap();
            }
            let text = status().await;
            assert!(text.contains("project 8/8"), "{name} {step}: {text}");
        }
    }
}

/// Session metadata whose workers have live panes, for the machine census.
pub(super) fn write_session(user: &std::path::Path, name: &str, project: &std::path::Path, workers: &[&str]) {
    let workers: Vec<_> = workers.iter()
        .map(|name| serde_json::json!({"name": name, "pid": std::process::id(), "worktree_path": null}))
        .collect();
    let sessions = user.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::write(sessions.join(format!("{name}.json")), serde_json::json!({
        "name": name, "created_at": "2026-11-18T15:06:00Z", "daemon_pid": 0,
        "socket_path": "/nonexistent", "supervisor": {"name": "other-sup", "pid": null, "worktree_path": null},
        "workers": workers, "project_dir": project.display().to_string(),
    }).to_string()).unwrap();
}
