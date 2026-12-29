use super::*;

pub(super) async fn start_fresh_successor(env: &FactoryTestEnv, id: &String) -> String {
    let tick = || cas::worker_task_queue::reconcile_worker_task_queues(&env.cas_root, "fixture");
    let queues = cas_store::worker_task_queue_store::SqliteWorkerTaskQueueStore::open(&env.cas_root).unwrap();
    let agents = env.agent_store();
    let tasks = env.task_store();
    tick().await.unwrap();
    let launches = env.spawn_queue().poll("fixture", 10).unwrap();
    assert_eq!(launches.len(), 1, "{launches:?}");
    let launch = &launches[0];
    assert_eq!(launch.task_id.as_ref(), Some(id));
    assert!(launch.isolate && !launch.force);
    let name = &launch.worker_names[0];
    assert_ne!(name, "alpha");
    tick().await.unwrap();
    assert!(env.spawn_queue().peek(10).unwrap().is_empty());
    queues.bind_spawn(launch.id, "fixture", name).unwrap();
    assert_eq!(queues.get("fixture", name).unwrap().revision, 0);
    cas::ui::factory::assign_task_to_new_worker_with_review(&env.cas_root, id, name).unwrap();
    let checkout = env.cas_root.join("worktrees").join(name);
    git_stdout(env.cas_root.parent().unwrap(), &["worktree", "add", "-b", &format!("factory/{name}"), checkout.to_str().unwrap(), "main"]);
    let mut fresh = Agent::new_with_role(format!("fresh-{id}"), name.clone(), AgentRole::Worker);
    fresh.factory_session = Some("fixture".into());
    fresh.metadata.insert("clone_path".into(), checkout.display().to_string());
    agents.register(&fresh).unwrap();
    env.spawn_queue().record_spawn_state(launch.id, cas_store::SpawnLifecycleState::Registered, Some(name), None).unwrap();
    let core = CasCore::with_daemon(env.cas_root.clone(), None, None);
    core.set_agent_id_for_testing(fresh.id.clone());
    let start = CasService::new(core, None).task(Parameters(task_req(serde_json::json!({
        "action":"start", "id":id, "brief":true
    })))).await.unwrap();
    let started = tasks.get(id).unwrap();
    assert_eq!(started.status, TaskStatus::InProgress, "{}", get_text(&start));
    assert_eq!(started.assignee.as_ref(), Some(name));
    assert_eq!(agents.get_lease(id).unwrap().unwrap().agent_id, fresh.id);
    tick().await.unwrap();
    assert!(env.spawn_queue().peek(10).unwrap().is_empty());
    name.clone()
}

pub(super) async fn exercise_original_head(test: &str) {
    for case in [
        "unstarted", "failed", "block-before-tick", "reserved-before-tick",
        "claim-before-tick", "lease-only-before-tick", "daemon-bind", "transfer", "transfer-before-tick",
        "direct", "unassign", "unassign-before-tick", "reset", "cancel",
    ] {
        let env = factory_env_in_isolated_codex_child(test);
        let checkout = init_sync_repo(&env, "alpha");
        let root = &env.cas_root;
        std::fs::write(root.join("config.toml"),
            "[project]\ncanonical_id = \"staffing\"\n[factory]\nmax_workers = 6\n[verification]\nenabled = false\n").unwrap();
        env.create_epic("Original queue");
        let agents = env.agent_store();
        let tasks = env.task_store();
        let mut supervisor = Agent::new_with_role("test-agent-id".into(), "supervisor".into(), AgentRole::Supervisor);
        supervisor.factory_session = Some("fixture".into());
        agents.register(&supervisor).unwrap();
        let mut worker = Agent::new_with_role("old-id".into(), "alpha".into(), AgentRole::Worker);
        worker.factory_session = Some("fixture".into());
        worker.metadata.insert("clone_path".into(), checkout.display().to_string());
        agents.register(&worker).unwrap();
        let [a, b, c] = ["cas-first", "cas-next", "cas-last"].map(|id| {
            let mut task = Task::new(id.into(), id.into());
            task.deliverables.work_target = Some(WorkTarget {
                repo_selector: "project:staffing".into(), target_branch: "main".into(),
            });
            if id == "cas-first" { task.assignee = Some(worker.name.clone()); }
            tasks.add(&task).unwrap();
            task.id
        });
        let queues = cas_store::worker_task_queue_store::SqliteWorkerTaskQueueStore::open(root).unwrap();
        let order = || queues.get("fixture", "alpha").unwrap();
        let mut queue = order();
        queue.current_task = Some(a.clone());
        queue.starting = matches!(case, "reserved-before-tick" | "daemon-bind");
        queue.pending = vec![b.clone(), c.clone()];
        queues.save("fixture", "alpha", &mut queue).unwrap();
        let tick = || cas::worker_task_queue::reconcile_worker_task_queues(root, "fixture");
        let service = |id: &str| {
            let core = CasCore::with_daemon(root.clone(), None, None);
            core.set_agent_id_for_testing(id.to_owned());
            CasService::new(core, None)
        };
        let old = service(&worker.id);
        let start_head = || old.task(Parameters(task_req(serde_json::json!({
            "action":"start","id":a,"brief":true
        }))));
        let hold = || old.task(Parameters(task_req(serde_json::json!({
            "action":"update","id":a,"status":"blocked","notes":"Waiting for operator decision"
        }))));
        if matches!(case, "unstarted" | "failed") {
            if case == "failed" {
                let mut draft = tasks.get(&a).unwrap();
                draft.labels.push(cas_store::FIXY_DRAFT_HOLD.into());
                tasks.update(&draft).unwrap();
                let refusal = start_head().await.unwrap_err();
                assert_eq!(refusal.code, rmcp::model::ErrorCode::INVALID_PARAMS);
            }
            assert!(!order().current_started);
            assert!(agents.get_lease(&a).unwrap().is_none());
            let held = hold().await.unwrap();
            assert_eq!(tasks.get(&a).unwrap().status, TaskStatus::Blocked, "{}", get_text(&held));
            let release = env.service.task(Parameters(task_req(serde_json::json!({"action":"release","id":a})))).await.unwrap();
            assert_eq!(tasks.get(&a).unwrap().status, TaskStatus::Open, "{}", get_text(&release));
            assert!(!order().detached && !order().current_started);
            assert_eq!(order().pending, [b.clone(), c.clone()]);
            continue;
        }
        if case == "daemon-bind" {
            // Fail only the worker binding after the daemon commits the start.
            let db = rusqlite::Connection::open(root.join("cas.db")).unwrap();
            db.execute_batch("CREATE TRIGGER refuse_bind BEFORE UPDATE OF metadata ON agents
                WHEN NEW.id='old-id' AND json_extract(NEW.metadata,'$.worker_task_id')='cas-first'
                BEGIN SELECT RAISE(ABORT,'fixture binding failure'); END;").unwrap();
            tick().await.unwrap();
            assert_eq!(tasks.get(&a).unwrap().status, TaskStatus::InProgress, "{:?}", order());
            assert!(order().current_started && order().starting);
            assert!(!agents.get(&worker.id).unwrap().metadata.contains_key("worker_task_id"));
            db.execute_batch("DROP TRIGGER refuse_bind").unwrap();
            tick().await.unwrap();
            assert!(!order().starting);
        } else {
            let start = if case == "claim-before-tick" {
                old.task(Parameters(task_req(serde_json::json!({"action":"claim","id":a})))).await.unwrap()
            } else {
                let start = start_head().await.unwrap();
                assert_eq!(agents.get(&worker.id).unwrap().metadata["worker_task_id"], a);
                start
            };
            assert_eq!(tasks.get(&a).unwrap().status, TaskStatus::InProgress, "{}", get_text(&start));
        }
        assert!(order().current_started, "{case}");
        // Release and unassignment can precede the daemon's first observation.
        if case != "direct" && !case.ends_with("-before-tick") {
            tick().await.unwrap();
            assert!(order().current_started, "{:?}", order());
        }
        if case == "daemon-bind" {
            let prompts = env.prompt_queue().peek_all(10).unwrap();
            assert_eq!(prompts.iter().filter(|p| p.source == "task-assignment" && p.target == "alpha").count(), 1);
        }
        let lease = || agents.get_lease(&a).unwrap().filter(|lease| lease.is_valid()).map(|lease| lease.agent_id);
        assert_eq!(lease().as_ref(), Some(&worker.id));
        let result = match case {
            "transfer" | "transfer-before-tick" => {
                let recipient = env.register_worker_in_session("recipient", "fixture");
                let transfer = env.service.task(Parameters(task_req(serde_json::json!({
                    "action":"transfer","id":a,"to_agent":"recipient"
                })))).await.unwrap();
                assert_eq!(lease().as_ref(), Some(&recipient), "{}", get_text(&transfer));
                tick().await.unwrap();
                assert_eq!(order().current_task.as_ref(), Some(&a));
                assert_eq!(agents.get(&worker.id).unwrap().metadata["worker_task_id"], a);
                assert!(env.spawn_queue().peek(10).unwrap().is_empty());
                service(&recipient).task(Parameters(task_req(serde_json::json!({"action":"release","id":a})))).await
            }
            "daemon-bind" | "block-before-tick" | "reserved-before-tick" | "claim-before-tick" | "lease-only-before-tick" => {
                let release = || env.service.task(Parameters(task_req(serde_json::json!({"action":"release","id":a}))));
                if case == "lease-only-before-tick" {
                    // A supervisor hold keeps the worker lease. The first release only yields that lease.
                    env.service.task(Parameters(task_req(serde_json::json!({
                        "action":"update","id":a,"status":"blocked","notes":"Supervisor hold"
                    })))).await.unwrap();
                    assert_eq!(lease().as_ref(), Some(&worker.id));
                    release().await.unwrap();
                } else {
                    hold().await.unwrap();
                }
                assert_eq!(tasks.get(&a).unwrap().status, TaskStatus::Blocked, "{case}");
                assert_eq!(lease(), None);
                if case != "block-before-tick" { tick().await.unwrap(); }
                assert_eq!(order().current_task.as_ref(), Some(&a), "{case}");
                assert!(order().current_started && !order().detached, "{case}");
                assert!(env.spawn_queue().peek(10).unwrap().is_empty());
                release().await
            }
            "direct" => old.task(Parameters(task_req(serde_json::json!({"action":"release","id":a})))).await,
            "unassign" | "unassign-before-tick" => old.task(Parameters(task_req(serde_json::json!({"action":"update","id":a,"assignee":""})))).await,
            "cancel" => {
                let mut conflict = tasks.get(&a).unwrap();
                conflict.status = TaskStatus::AwaitingMerge;
                conflict.deliverables.merge_conflicted = true;
                tasks.update(&conflict).unwrap();
                env.service.task(Parameters(task_req(serde_json::json!({
                    "action":"cancel","id":a,"reason":"Abandon conflicted delivery"
                })))).await
            }
            _ => {
                agents.unregister(&worker.id).unwrap();
                let now = chrono::Utc::now();
                let pass = cas_store::open_qa_pass(root, &cas_store::NewQaPass {
                    task_id: "cas-source", implementer_agent_id: "producer", branch: "factory/producer",
                    bound_head: &git_stdout(&checkout, &["rev-parse", "HEAD"]),
                    deadline_at: now + chrono::Duration::hours(1), max_rounds: 2,
                }, now).unwrap();
                let cas_store::QaPassOpen::Dispatched(pass) = pass else { panic!("expected QA pass") };
                cas_store::set_qa_task(root, &pass.id, &a).unwrap();
                cas_store::claim_qa_pass(root, "cas-source", "alpha", now).unwrap();
                env.service.task(Parameters(task_req(serde_json::json!({"action":"reset","id":a})))).await
            }
        }.unwrap();
        assert!(!result.is_error.unwrap_or(false), "{case}: {}", get_text(&result));
        let mut first = tasks.get(&a).unwrap();
        if case != "cancel" { assert_eq!(first.assignee, None, "{case}"); }
        if case == "reset" {
            let pass = cas_store::latest_qa_pass(root, "cas-source", chrono::Utc::now()).unwrap().unwrap();
            assert_eq!(pass.state, cas_types::QaPassState::Pending);
            assert_eq!(pass.reviewer_agent_id, None);
        }
        if case.starts_with("unassign") {
            for _ in 0..2 {
                tick().await.unwrap();
                assert_eq!(lease().as_ref(), Some(&worker.id));
                assert_eq!(order().current_task.as_ref(), Some(&a), "{case}");
                assert!(env.spawn_queue().peek(10).unwrap().is_empty());
            }
            first.execution_note = Some("no-code".into());
            first.external_ref = Some("fixture:held-head".into());
            tasks.update(&first).unwrap();
            let close = env.service.inner.cas_task_close(Parameters(serde_json::from_value(serde_json::json!({
                "id":a,"reason":"Completed fixture with live lease","supervisor_override":true
            })).unwrap())).await.unwrap();
            assert_eq!(tasks.get(&a).unwrap().status, TaskStatus::Closed, "{}", get_text(&close));
        }
        if case == "cancel" {
            assert_eq!(first.status, TaskStatus::Cancelled);
            assert!(first.deliverables.merge_conflicted);
        }
        if case == "cancel" || case.starts_with("unassign") {
            let shutdown = env.spawn_queue().poll("fixture", 10).unwrap();
            assert_eq!(shutdown.len(), 1);
            assert_eq!(shutdown[0].action, cas_store::SpawnAction::Shutdown);
        } else {
            assert_eq!(first.status, TaskStatus::Open, "{case}");
            assert_eq!(order().current_task, None, "{case}");
            assert!(order().detached, "{case}");
            let plan = cas_workflow::start_advice::staffing_plan(root, std::slice::from_ref(&a)).unwrap();
            assert_eq!(plan.start.first().map(|row| &row.0), Some(&a), "{plan:?}");
        }
        assert_eq!(lease(), None, "{case}");
        let mut next = tasks.get(&b).unwrap();
        next.labels.push(cas_store::FIXY_DRAFT_HOLD.into());
        tasks.update(&next).unwrap();
        tick().await.unwrap();
        assert!(env.spawn_queue().peek(10).unwrap().is_empty());
        assert_eq!(order().pending, [b.clone(), c.clone()], "{case}");
        next.labels.clear();
        tasks.update(&next).unwrap();
        start_fresh_successor(&env, &b).await;
        assert_eq!(order().pending, [b.clone(), c.clone()], "{case}");
        assert_eq!(tasks.get(&c).unwrap().assignee, None);
        assert!(agents.get_lease(&c).unwrap().is_none());
    }
}
