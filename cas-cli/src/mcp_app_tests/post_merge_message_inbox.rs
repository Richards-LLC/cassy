//! MCP tests from `crates/cas-mcp-server/src/tools/service/agent_search_system/message/cas_89e1_post_merge_message_type_tests.rs` that need the `cas` application.

use cas_types::{Agent, AgentRole, Task, TaskStatus};
use rmcp::model::ErrorCode;

use crate::cli::coordination::message_test_hooks::MessageTestHooks;
use crate::mcp::CasService;
use crate::mcp::tools::service::agent_search_system::message::{
    INBOX_REDELIVERY_MARKER, response_text,
};
use crate::mcp::tools::service::{AgentRequest, Application};
use crate::prompt_revalidation::assignment_solicited_task_id;
use crate::test_env_guard::TestEnvGuard;

fn register_gh_1171_fleet(core: &crate::mcp::CasCore, with_b: bool) -> Agent {
    let agents = core.open_agent_store().expect("agent store");
    let mut worker = Agent::new("worker-id".to_string(), "worker-a".to_string());
    worker.role = AgentRole::Worker;
    worker.factory_session = Some("factory-a".to_string());
    agents.register(&worker).expect("register worker");
    let mut supervisor_a = Agent::new("supervisor-a-id".to_string(), "supervisor-a".to_string());
    supervisor_a.role = AgentRole::Supervisor;
    // Registered from a process without CAS_FACTORY_SESSION.
    supervisor_a.factory_session = None;
    agents.register(&supervisor_a).expect("register unstamped supervisor");
    if with_b {
        let mut supervisor_b =
            Agent::new("supervisor-b-id".to_string(), "supervisor-b".to_string());
        supervisor_b.role = AgentRole::Supervisor;
        supervisor_b.factory_session = Some("factory-b".to_string());
        agents.register(&supervisor_b).expect("register sibling supervisor");
    }
    worker
}

fn gh_1171_service(core: &crate::mcp::CasCore) -> CasService {
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core.clone(), None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core.clone());
    service
}

#[tokio::test(flavor = "current_thread")]
async fn cas_ad3d_named_long_poll_does_not_repeat_the_consumed_body() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "factory-a");
    env.set("CAS_AGENT_NAME", "supervisor-a");
    env.set("CAS_AGENT_ROLE", "supervisor");
    for claimed in [false, true] {
        env.set("CAS_FACTORY_SUPERVISOR_CLI", if claimed { "claude" } else { "codex" });
        let temp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let core = crate::mcp::CasCore::with_daemon(root.clone(), None, None);
        register_gh_1171_fleet(&core, false);
        let agents = core.open_agent_store().unwrap();
        let mut supervisor = agents.get("supervisor-a-id").unwrap();
        supervisor.factory_session = Some("factory-a".into());
        agents.update(&supervisor).unwrap();
        core.set_agent_id_for_testing(supervisor.id.clone());
        let queue = crate::store::open_prompt_queue_store(&root).unwrap();
        let long = "Complete delivery evidence. ".repeat(110);
        let id = queue
            .enqueue_with_session("worker-a", "supervisor-a", &long, "factory-a")
            .unwrap();
        let untouched = queue
            .enqueue_with_session("worker-a", "supervisor-a", "Another request", "factory-a")
            .unwrap();
        let held = queue
            .surface_for_recipient_within_budget(
                "supervisor-a",
                Some("factory-a"),
                cas_store::HookDrain::Unseen,
                1,
                1_000,
            )
            .unwrap();
        assert!(held.rows.is_empty());
        assert_eq!(held.over_budget.first().map(|(row, _)| *row), Some(id));
        if claimed {
            assert!(queue.claim_recipient_transport(id, "supervisor-a").unwrap());
        }
        let service = gh_1171_service(&core);
        let named_poll = async |notification_id| {
            response_text(service
                .inbox_poll(
                    serde_json::from_value(serde_json::json!({
                        "action":"inbox_poll", "notification_id":notification_id, "limit":1
                    }))
                    .unwrap(),
                )
                .await
                .unwrap())
        };
        let response = named_poll(id).await;
        assert!(response.contains(&long));
        let repeat = named_poll(id).await;
        assert!(!repeat.contains(&long), "settled named read: {repeat}");
        assert!(repeat.contains(&format!("[{id}]")), "{repeat}");
        // A scan may have read the old transport claim while this named poll
        // consumed it. Its delayed receipt must not replace the poll or its
        // settlement, including the next-turn recovery decision.
        queue
            .record_recipient_surfaced(id, "supervisor-a", cas_store::SurfacingSource::ObservedWake)
            .unwrap();
        assert_eq!(
            queue.recipient_receipt(id, "supervisor-a").unwrap(),
            Some(cas_store::SurfacingSource::InboxPoll)
        );
        let input = cas_core::hooks::HookInput {
            agent_role: Some("supervisor".into()),
            session_id: "sup-session".into(),
            ..Default::default()
        };
        let mut budget = cas_store::HOOK_SURFACE_BUDGET_CHARS;
        let next = crate::hooks::handlers::handlers_middle::factory_inbox::surface_polled_unacked(
            &root,
            &input,
            chrono::Utc::now() + chrono::Duration::seconds(1),
            &mut budget,
        );
        assert!(
            next.and_then(|out| out.text).is_none(),
            "a named body read must not be injected at the next turn"
        );
        assert!(
            queue
                .peek_for_targets(&["supervisor-a"], Some("factory-a"), 10)
                .unwrap()
                .iter()
                .all(|row| row.id != id)
        );
        assert!(
            queue
                .recipient_receipt(untouched, "supervisor-a")
                .unwrap()
                .is_none(),
            "named consumption must not settle other mail"
        );
        assert!(
            queue
                .message_delivery_report(id)
                .unwrap()
                .unwrap()
                .confirmed_at
                .is_none()
        );
        let blocker = "<cas-blocker worker=\"worker-a\" task_id=\"cas-proof\">Choose a repair.</cas-blocker>";
        let blocker_id = queue
            .enqueue_with_session("worker-a", "supervisor-a", blocker, "factory-a")
            .unwrap();
        let merge = "<cas-merge-request>{\"task_id\":\"cas-proof\",\"branch_tip\":\"abc\",\"target_branch\":\"main\",\"target_branch_tip\":\"def\"}</cas-merge-request>";
        let merge_id = queue
            .enqueue_with_session("worker-a", "supervisor-a", merge, "factory-a")
            .unwrap();
        let poll_turn = chrono::Utc::now();
        let batch = response_text(
            service
                .inbox_poll(
                    serde_json::from_value(serde_json::json!({
                        "action":"inbox_poll", "limit":3
                    }))
                    .unwrap(),
                )
                .await
                .unwrap(),
        );
        assert_eq!(batch.matches("Another request").count(), 1, "{batch}");
        assert_eq!(batch.matches(blocker).count(), 1, "{batch}");
        assert_eq!(batch.matches(merge).count(), 1, "{batch}");
        assert_eq!(batch.lines().filter(|line| line.starts_with("**[")).count(), 3, "{batch}");
        assert!(batch.lines().next().unwrap().chars().count() <= 80, "{batch}");
        let same_turn =
            crate::hooks::handlers::handlers_middle::factory_inbox::surface_polled_unacked(
                &root, &input, poll_turn, &mut budget,
            );
        assert!(same_turn.and_then(|out| out.text).is_none());
        let repeated =
            crate::hooks::handlers::handlers_middle::factory_inbox::surface_polled_unacked(
                &root,
                &input,
                chrono::Utc::now() + chrono::Duration::seconds(1),
                &mut budget,
            )
            .and_then(|out| out.text)
            .unwrap();
        assert!(!repeated.contains("Another request")); // pin: an ordinary polled body is recovered by reference.
        assert!(repeated.contains(&format!("Message {untouched}:")), "{repeated}");
        assert_eq!(repeated.matches(blocker).count(), 1, "{repeated}");
        assert_eq!(repeated.matches(merge).count(), 1, "{repeated}");
        assert!(!repeated.contains(&long));

        for (id, body) in [(blocker_id, blocker), (merge_id, merge)] {
            queue.acknowledge_for_recipients(id, &["supervisor-a".into()], None).unwrap();
            let acknowledged = named_poll(id).await;
            assert!(!acknowledged.contains(body), "{acknowledged}");
            assert!(acknowledged.contains(&format!("[{id}]")), "{acknowledged}");
        }
    }
}

/// cas-bfef: a supervisor pane that was handed only a wake line has not had
/// the body. Its first named poll delivers it; the next names the receipt.
#[tokio::test(flavor = "current_thread")]
async fn cas_bfef_named_poll_after_a_wake_line_is_the_first_delivery() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "factory-a");
    env.set("CAS_AGENT_NAME", "supervisor-a");
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_SUPERVISOR_CLI", "claude");
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let core = crate::mcp::CasCore::with_daemon(root.clone(), None, None);
    register_gh_1171_fleet(&core, false);
    let agents = core.open_agent_store().unwrap();
    let mut supervisor = agents.get("supervisor-a-id").unwrap();
    supervisor.factory_session = Some("factory-a".into());
    agents.update(&supervisor).unwrap();
    core.set_agent_id_for_testing(supervisor.id.clone());
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    let body = "choose retry or abandon";
    let id = queue
        .enqueue_with_session(
            "worker-a",
            "supervisor",
            &crate::supervisor_message_wakes::attach_waking_kind(body, "ask"),
            "factory-a",
        )
        .unwrap();
    // The daemon's handoff, then the turn its pointer wake started.
    assert!(queue.claim_recipient_transport(id, "supervisor").unwrap());
    queue.mark_transport_delivered(id).unwrap();
    let hook: cas_core::hooks::HookInput = serde_json::from_value(serde_json::json!({
        "session_id": "sup-session", "hook_event_name": "UserPromptSubmit",
        "agent_role": "supervisor", "agent_id": "supervisor@factory-a", "cwd": "/tmp",
        "prompt": Application::pointer_wake_payload("worker-a", Some(id)),
    }))
    .unwrap();
    let surfaced =
        crate::hooks::handlers::handlers_middle::factory_inbox::surface_factory_inbox(Some(&root), &hook)
            .unwrap();
    assert!(surfaced.contains(&format!("(msg {id})")), "{surfaced}"); // pin: the hook handed over the wake line.
    assert!(!surfaced.contains(body), "{surfaced}"); // pin: and not the body.
    assert_eq!(
        queue.recipient_receipt(id, "supervisor-a").unwrap(),
        Some(cas_store::SurfacingSource::HookSurfaced)
    );

    let service = gh_1171_service(&core);
    let poll = async || {
        response_text(
            service
                .inbox_poll(
                    serde_json::from_value(serde_json::json!({
                        "action":"inbox_poll", "notification_id":id, "limit":1
                    }))
                    .unwrap(),
                )
                .await
                .unwrap(),
        )
    };
    let header = |response: &str| {
        response
            .lines()
            .find(|line| line.starts_with(&format!("**[{id}]")))
            .unwrap_or_else(|| panic!("no row header: {response}"))
            .to_string()
    };
    let provenance = |response: &str| {
        response
            .lines()
            .find(|line| line.starts_with(&format!("[cas #{id} ")))
            .unwrap_or_else(|| panic!("no provenance line: {response}"))
            .to_string()
    };
    let first = poll().await;
    assert!(first.contains(body), "{first}");
    assert!(!header(&first).contains(INBOX_REDELIVERY_MARKER), "{first}");
    assert!(!first.contains(&format!("marked {INBOX_REDELIVERY_MARKER}")), "{first}");
    assert!(provenance(&first).contains(" first]"), "{first}");
    let second = poll().await;
    assert!(!second.contains(body), "{second}");
    assert!(header(&second).contains(&format!("[{id}]")), "{second}");
}

fn assert_queued_receipt(response: &str) {
    // pin: ordinary successful sends expose one compact id, target, and current stage.
    assert!(response.starts_with("queued #"), "{response}");
    assert_eq!(response.lines().count(), 1, "{response}");
}

fn message_request_to(target: &str) -> AgentRequest {
    serde_json::from_value(serde_json::json!({
        "action": "message",
        "target": target,
        "summary": "shared-clone routing regression",
        "message": "Route this message to the intended live supervisor.",
    }))
    .expect("static routing message request")
}

fn assignment_message_fixture() -> (tempfile::TempDir, CasService) {
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    for (id, name, role) in [
        ("supervisor-id", "supervisor", AgentRole::Supervisor),
        ("worker-id", "eager-cobra-57", AgentRole::Worker),
    ] {
        let mut agent = Agent::new(id.into(), name.into());
        agent.role = role;
        agent.factory_session = Some("assignment-test".into());
        agents.register(&agent).unwrap();
    }
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    for (id, status) in [
        ("cas-3e24", TaskStatus::Closed),
        ("cas-fba9", TaskStatus::Open),
    ] {
        let mut task = Task::new(id.into(), "assignment regression".into());
        task.status = status;
        task.assignee = Some("eager-cobra-57".into());
        tasks.add(&task).unwrap();
    }
    let core = crate::mcp::CasCore::with_daemon(root, None, None);
    core.set_agent_id_for_testing("supervisor-id".into());
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    (temp, service)
}

#[tokio::test(flavor = "current_thread")]
async fn cas_f17b_successor_reads_abandoned_content() {
    use cas_store::{HOOK_SURFACE_BUDGET_CHARS, HookDrain, QueueOrigin};
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "new-factory");
    env.set("CAS_AGENT_NAME", "zealous-tiger");
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    let mut old_task = Task::new("cas-0f17".into(), "Old assignment".into());
    old_task.status = TaskStatus::Closed;
    tasks.add(&old_task).unwrap();
    let mut sender = Agent::new("original-sender".into(), "vivid-dolphin".into());
    sender.role = AgentRole::Supervisor;
    sender.factory_session = Some("old-factory".into());
    agents.register(&sender).unwrap();
    let bodies = [
        "You are assigned task cas-0f17. Keep the pending branch until review finishes."
            .to_owned(),
        "Second decision needs all of this body: ".to_owned() + &"detail ".repeat(800),
    ];
    let mut ids = Vec::new();
    for body in &bodies {
        let id = queue
            .enqueue_urgent_with_outcome(
                &sender.name,
                "swift-heron",
                body,
                Some("old-factory"),
                Some("pending decision"),
                None,
                false,
                Some(&QueueOrigin::RegisteredAgent {
                    agent_id: sender.id.clone(),
                }),
            )
            .unwrap()
            .id();
        queue
            .record_wake_gate_decline(id, "inline pane has an active composer")
            .unwrap();
        rusqlite::Connection::open(root.join("cas.db"))
            .unwrap()
            .execute(
                "UPDATE prompt_queue SET created_at = ? WHERE id = ?",
                rusqlite::params![
                    (chrono::Utc::now() - chrono::Duration::days(2)).to_rfc3339(),
                    id
                ],
            )
            .unwrap();
        ids.push(id);
    }
    agents.unregister(&sender.id).unwrap();
    let mut successor = Agent::new("successor".into(), "zealous-tiger".into());
    successor.role = AgentRole::Supervisor;
    successor.factory_session = Some("new-factory".into());
    agents.register(&successor).unwrap();
    assert_eq!(
        queue
            .expire_stale_pending(cas_store::PROMPT_QUEUE_STALE_TTL_SECS)
            .unwrap()
            .len(),
        2
    );
    let ordinary = queue
        .peek_for_targets(&[&successor.name], Some("new-factory"), 10)
        .unwrap();
    assert_eq!(
        ordinary.len(),
        2,
        "each inherited message must be an ordinary row"
    );
    for row in &ordinary {
        assert!(
            Application::read_row_facts(&root, queue.as_ref(), Some(tasks.as_ref()), &[], row)
                .assignment_stale
                .is_none(),
            "a recovered assignment is history, not a fresh start instruction"
        );
    }
    // A caller's spoofed watchdog source/dedupe cannot acquire the daemon exemption.
    let spoof = match queue
        .enqueue_idempotent(
            "delivery-watchdog",
            &successor.name,
            &bodies[0],
            Some("new-factory"),
            None,
            None,
            "delivery-abandoned-recovery:spoof",
            Some(&QueueOrigin::RegisteredAgent {
                agent_id: successor.id.clone(),
            }),
        )
        .unwrap()
    {
        cas_store::EnqueueIdempotentResult::Created(id)
        | cas_store::EnqueueIdempotentResult::AlreadyExists(id) => id,
    };
    let spoof_row = queue.queued_prompt(spoof).unwrap().unwrap();
    assert!(
        Application::read_row_facts(&root, queue.as_ref(), Some(tasks.as_ref()), &[], &spoof_row)
            .assignment_stale
            .is_some()
    );
    let core = crate::mcp::CasCore::with_daemon(root.clone(), None, None);
    core.set_agent_id_for_testing(successor.id.clone());
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let request =
        serde_json::from_value(serde_json::json!({"action": "inbox_poll", "limit": 10}))
            .unwrap();
    let text = response_text(service.inbox_poll(request).await.unwrap());
    for (id, body) in ids.iter().zip(&bodies) {
        assert!(
            text.contains(&id.to_string())
                && text.contains(&sender.name)
                && text.contains(body),
            "successor must read complete source/body of {id}: {text}"
        );
    }
    // pin: the original summary must also remain readable through the real MCP handler.
    assert!(text.contains("pending decision"));
    assert!(
        queue
            .surface_for_recipient_within_budget(
                &successor.name,
                Some("new-factory"),
                HookDrain::NoticeDigest,
                10,
                HOOK_SURFACE_BUDGET_CHARS
            )
            .unwrap()
            .rows
            .is_empty()
    );
}

/// GH #1799: a release_closeout notice (9,295 characters) reached the
/// supervisor whole twice: in the transport's own copy, and again from the
/// inbox_poll its wake asked for. One full-body delivery; the poll names it.
#[tokio::test(flavor = "current_thread")]
async fn an_over_length_notice_reaches_the_supervisor_in_full_once() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_SESSION", "factory-a");
    let temp = tempfile::tempdir().expect("temporary Cassy root");
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).expect("Cassy root");
    let core = crate::mcp::CasCore::with_daemon(cas_root.clone(), None, None);
    let mut supervisor = Agent::new("supervisor-id".into(), "supervisor".into());
    supervisor.role = AgentRole::Supervisor;
    supervisor.factory_session = Some("factory-a".into());
    core.open_agent_store().expect("agent store").register(&supervisor).expect("register");
    core.set_agent_id_for_testing(supervisor.id.clone());

    let queue = crate::store::open_prompt_queue_store(&cas_root).expect("prompt queue");
    let closeout = format!("<cas-supervisor-notice kind=\"release_closeout\">\n{}", "- cas-0288: residual\n".repeat(450));
    assert!(!cas_store::fits_hook_surface(&closeout));
    let id = queue
        .enqueue_with_session("supervisor-notice:102539", "supervisor", &closeout, "factory-a")
        .expect("enqueue closeout");
    // The daemon hands it over: the transport's copy carries the whole body.
    let transport = Application::claude_teams_inbox_text(
        &closeout, &closeout, "director", id);
    assert!(transport.contains(&closeout));
    queue.mark_transport_delivered(id).expect("transport delivered");

    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let poll = || serde_json::from_value(serde_json::json!({"action": "inbox_poll", "notification_id": id})).unwrap();
    let response = response_text(service.inbox_poll(poll()).await.expect("named read"));
    assert!(response.contains(&id.to_string()), "{response}");
    assert!(!response.contains("- cas-0288: residual"), "the poll names the row, not a second body: {response}");
}

#[tokio::test(flavor = "current_thread")]
async fn typed_worker_respawn_queues_one_recycle_cas_53ed() {
    let _env = TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    let core = crate::mcp::CasCore::with_daemon(root.clone(), None, None);
    let agents = core.open_agent_store().unwrap();
    let mut worker = Agent::new("worker-id".into(), "worker-a".into());
    worker.role = AgentRole::Worker;
    worker.factory_session = Some("factory-a".into());
    for (key, value) in [("worker_cli", "codex"), ("worker_model", "gpt-6.1-sol"),
        ("worker_effort", "high"), ("worker_account_dir", "/fixture/.codex-work")] {
        worker.metadata.insert(key.into(), value.into());
    }
    agents.register(&worker).unwrap();
    let mut owner = Agent::new("owner-id".into(), "owner".into());
    owner.role = AgentRole::Supervisor;
    owner.factory_session = worker.factory_session.clone();
    agents.register(&owner).unwrap();
    let mut sibling = Agent::new("sibling-id".into(), "sibling".into());
    sibling.role = AgentRole::Supervisor;
    sibling.factory_session = Some("factory-b".into());
    agents.register(&sibling).unwrap();
    let tasks = core.open_task_store().unwrap();
    let mut task = Task::new("cas-respawn".into(), "Resume checkpoint".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some(worker.name.clone());
    tasks.add(&task).unwrap();
    let artifacts = crate::config::resolved_factory_artifacts_root(None);
    let handoff = crate::config::factory_task_artifact_dirs(&root, &artifacts, &task.id)[0].join("HANDOFF.md");
    std::fs::create_dir_all(handoff.parent().unwrap()).unwrap();
    std::fs::write(&handoff, "next command: finish the focused test\n").unwrap();
    core.set_agent_id_for_testing(worker.id.clone());
    let service = gh_1171_service(&core);
    let mut request = message_request_to("supervisor");
    request.kind = Some("respawn".into());
    request.urgent = Some(true);
    request.wake = Some(true);
    request.task_id = Some(task.id.clone());
    request.message = Some("status: in_progress\nneed: respawn from HANDOFF.md".into());
    let mut foreign = request.clone();
    foreign.target = Some(sibling.name.clone());
    assert!(service.message_send(foreign).await.is_err());
    let owner_core = crate::mcp::CasCore::with_daemon(root.clone(), None, None);
    owner_core.set_agent_id_for_testing(owner.id.clone());
    assert!(gh_1171_service(&owner_core).message_send(request.clone()).await.is_err());
    let response = service.message_send(request.clone()).await.expect("typed respawn accepted");
    assert_eq!(response.structured_content.unwrap()["respawn_queued"], true);
    let spawns = crate::store::open_spawn_queue_store(&root).unwrap();
    let queued = spawns.peek(10).unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].action, cas_store::SpawnAction::Recycle);
    assert_eq!(queued[0].worker_names, [worker.name.clone()]);
    assert_eq!(queued[0].factory_session, worker.factory_session);
    let recipe: cas_mux::WorkerSpec = serde_json::from_str(queued[0].worker_spec.as_deref().unwrap()).unwrap();
    assert_eq!(recipe.cli, cas_mux::SupervisorCli::Codex);
    assert_eq!(recipe.model.as_deref(), Some("gpt-6.1-sol"));
    assert_eq!(recipe.effort, Some(cas_mux::Effort::High));
    assert_eq!(recipe.config_dir.as_deref(), Some("/fixture/.codex-work"));
    // Consume the lifecycle row: rate limiting must survive dequeue and a new service.
    spawns.mark_processed(queued[0].id).unwrap();
    let restarted = gh_1171_service(&core);
    let response = restarted.message_send(request).await.unwrap();
    assert_eq!(response.structured_content.unwrap()["respawn_queued"], false);
    assert!(spawns.peek(10).unwrap().is_empty());
    assert_eq!(tasks.get(&task.id).unwrap().assignee, task.assignee);
    assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::InProgress);
    let messages = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(10).unwrap();
    assert!(!messages.is_empty());
    assert!(messages.iter().all(|row| row.target == owner.name
        && !row.urgent
        && crate::supervisor_message_wakes::quiet(&row.prompt)
        && crate::prompt_revalidation::parse_worker_action_envelope(&row.prompt).is_none()));
    let resume = Application::enqueue_context_resume_brief(
        &root, &owner.name, worker.factory_session.as_deref(), &worker.name,
    ).unwrap().unwrap();
    let messages = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(10).unwrap();
    let brief = messages.iter().find(|row| row.id == resume).unwrap();
    assert_eq!(brief.target, worker.name);
    // The replacement consumes this exact checkpoint path from its resume brief.
    assert!(brief.prompt.contains(handoff.to_str().unwrap()));
}

#[tokio::test(flavor = "current_thread")]
async fn worker_status_and_ready_kinds_are_scoped_to_the_same_session_supervisor() {
    let _env = TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().expect("temporary Cassy root");
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).expect("Cassy root");
    let core = crate::mcp::CasCore::with_daemon(cas_root.clone(), None, None);
    let agents = core.open_agent_store().expect("agent store");

    let mut worker = Agent::new("worker-id".to_string(), "worker-a".to_string());
    worker.role = AgentRole::Worker;
    worker.factory_session = Some("factory-a".to_string());
    agents.register(&worker).expect("register worker");
    let mut supervisor_a =
        Agent::new("supervisor-a-id".to_string(), "supervisor-a".to_string());
    supervisor_a.role = AgentRole::Supervisor;
    supervisor_a.factory_session = Some("factory-a".to_string());
    agents
        .register(&supervisor_a)
        .expect("register owning supervisor");
    let mut supervisor_b =
        Agent::new("supervisor-b-id".to_string(), "supervisor-b".to_string());
    supervisor_b.role = AgentRole::Supervisor;
    supervisor_b.factory_session = Some("factory-b".to_string());
    agents
        .register(&supervisor_b)
        .expect("register sibling supervisor");
    core.set_agent_id_for_testing(worker.id.clone());

    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core.clone(), None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core.clone());

    for (kind, expected) in [
        (
            "status",
            crate::prompt_revalidation::WorkerActionKind::Status,
        ),
        ("ready", crate::prompt_revalidation::WorkerActionKind::Ready),
    ] {
        let mut request = message_request_to("supervisor");
        request.kind = Some(kind.to_string());
        if kind == "status" {
            request.summary = Some("status\nsummary\r\nline\tend".into());
        }
        let response = response_text(
            service
                .message_send(request)
                .await
                .expect("same-session worker action is queued"),
        );
        assert_queued_receipt(&response);
        let rows = crate::store::open_prompt_queue_store(&cas_root)
            .unwrap()
            .poll_all(10)
            .unwrap();
        let row = rows.last().expect("typed worker row");
        if kind == "status" {
            assert_eq!(
                row.summary.as_deref(),
                Some("status summary line end"),
                "message summaries remain one line and contain no controls"
            );
        }
        assert_eq!(row.target, "supervisor-a");
        assert_eq!(
            crate::prompt_revalidation::parse_worker_action_envelope(&row.prompt)
                .map(|envelope| envelope.kind),
            Some(expected)
        );
    }

    // cas-fc42: a typed ready message with a short SHA is recorded on the
    // worker's own task, and the director's readiness accepts that SHA as
    // the pushed tip it prefixes, never another tip.
    let tip = "abcdef1234567890abcdef1234567890abcdef12";
    let tasks = core.open_task_store().expect("task store");
    let mut task = Task::new("cas-fc42-test".to_string(), "ready by message".to_string());
    task.status = TaskStatus::InProgress;
    task.assignee = Some(worker.name.clone());
    tasks.add(&task).expect("add worker task");
    let mut ready = message_request_to("supervisor");
    ready.kind = Some("ready".to_string());
    ready.task_id = Some(task.id.clone());
    ready.message = Some(format!(
        "status: ready\ntip: {} on factory/worker-a-cas-fc42; worktree: clean\nproof: named tests pass",
        &tip[..9]
    ));
    service.message_send(ready).await.expect("ready message is queued");
    let task = tasks.get("cas-fc42-test").expect("task");
    assert!(Application::delivery_marked_ready(&task, tip), "{}", task.notes);
    assert!(!Application::delivery_marked_ready(
        &task,
        "abcdef1299999990abcdef1234567890abcdef12"
    ));

    for (kind,wake,body) in [
        ("receipt",None,"The delivery was received."),
        ("answer",Some(false),"A field report that can wait."),
    ] {
        let mut request=message_request_to("supervisor");
        request.kind=Some(kind.into());request.wake=wake;request.message=Some(body.into());
        service.message_send(request).await.expect("quiet message remains deliverable");
        let rows=crate::store::open_prompt_queue_store(&cas_root).unwrap().poll_all(10).unwrap();
        let row=rows.iter().find(|row|row.prompt.contains(body))
            .expect("quiet body retained");
        assert!(crate::supervisor_message_wakes::quiet(&row.prompt),"{kind}: {}",row.prompt);
    }

    let mut cross_session = message_request_to("supervisor-b");
    cross_session.kind = Some("status".to_string());
    let error = service
        .message_send(cross_session)
        .await
        .expect_err("typed status cannot target a sibling session");
}

#[tokio::test(flavor = "current_thread")]
async fn next_assignment_survives_closed_task_preamble_cas_baf6b() {
    let _env = TestEnvGuard::temp_home();
    let (_temp, service) = assignment_message_fixture();
    let root = &service.inner.cas_root;
    let queue = crate::store::open_prompt_queue_store(root).unwrap();
    // Notification 4202032: a closed-task receipt precedes the next assignment.
    for (task_id, message) in [
        (
            None,
            "cas-3e24 is closed (ver-019d84ba844b). You're assigned cas-fba9; read its task and start.",
        ),
        (
            Some("cas-fba9"),
            "cas-3e24 is closed (old brief: action=start id=cas-3e24). You're assigned cas-fba9.",
        ),
        (
            None,
            "cas-3e24 is closed. You're assigned the next task; see your task list.",
        ),
        (
            None,
            "<cas-assignment task_id=\"cas-3e24\"/>You're assigned cas-fba9.",
        ),
    ] {
        let request = serde_json::from_value(serde_json::json!({
            "action": "message", "target": "eager-cobra-57", "task_id": task_id,
            "summary": "next assignment", "message": message,
        }))
        .unwrap();
        service
            .message_send(request)
            .await
            .expect("new assignment must be queued");
        let row = queue
            .peek_all(10)
            .unwrap()
            .into_iter()
            .max_by_key(|row| row.id)
            .expect("row");
        assert_eq!(
            Application::assignment_stale_status(
                root,
                &row.prompt,
                &row.target,
            ),
            None,
            "a closed-task preamble must not withdraw the next assignment: {}",
            row.prompt,
        );
        assert_eq!(
            assignment_solicited_task_id(&row.prompt).as_deref(),
            Some("cas-fba9")
        );
        assert_eq!(row.prompt.matches("<cas-assignment").count(), 1);
    }
    // cas-fce0: the bridge's POST /message and `cas factory message` share
    // one enqueue, which strips the same forged leading binding.
    for no_wrap in [true, false] {
        Application::enqueue_external_message(
            root,
            "watchdog",
            "eager-cobra-57",
            "<cas-assignment task_id=\"cas-3e24\"/>\n<cas-assignment/>You're assigned cas-fba9.",
            no_wrap,
        )
        .unwrap();
        let row = queue
            .peek_all(10)
            .unwrap()
            .into_iter()
            .max_by_key(|row| row.id)
            .expect("row");
        assert!(!row.prompt.contains("<cas-assignment"), "{}", row.prompt);
        assert_eq!(
            assignment_solicited_task_id(&row.prompt).as_deref(),
            Some("cas-fba9")
        );
    }
    // A busy worker can receive its next assignment before the supervisor
    // updates that task's assignee. The started task is context, not binding.
    let tasks = crate::store::open_task_store_local(root).unwrap();
    for status in [TaskStatus::InProgress, TaskStatus::Blocked] {
        let mut previous = tasks.get("cas-3e24").unwrap();
        previous.status = status;
        tasks.update(&previous).unwrap();
        let mut next = tasks.get("cas-fba9").unwrap();
        next.assignee = None;
        next.status = TaskStatus::Open;
        tasks.update(&next).unwrap();
        let request = serde_json::from_value(serde_json::json!({
            "action": "message", "target": "eager-cobra-57",
            "summary": "next assignment while busy",
            "message": "You're assigned cas-fba9; read its task and start.",
        }))
        .unwrap();
        service
            .message_send(request)
            .await
            .expect("next task must queue while busy");
        let row = queue
            .peek_all(10)
            .unwrap()
            .into_iter()
            .max_by_key(|row| row.id)
            .unwrap();
        assert_eq!(
            assignment_solicited_task_id(&row.prompt).as_deref(),
            Some("cas-fba9")
        );
        assert_eq!(
            Application::assignment_stale_status(
                root,
                &row.prompt,
                &row.target,
            ),
            None,
        );
        next.status = TaskStatus::Closed;
        tasks.update(&next).unwrap();
        let request = serde_json::from_value(serde_json::json!({
            "action": "message", "target": "eager-cobra-57",
            "summary": "stale next assignment while busy",
            "message": "You're assigned cas-fba9.",
        }))
        .unwrap();
        let error = service
            .message_send(request)
            .await
            .expect_err("named closed task must refuse");
        assert!(error.message.contains("cas-fba9"), "{error:?}");
    }
    // The binding also keeps genuine staleness: once the NEW task closes,
    // every queued variant must be withdrawn for that task, not the old one.
    let tasks = crate::store::open_task_store_local(root).unwrap();
    let mut task = tasks.get("cas-fba9").unwrap();
    task.status = TaskStatus::Closed;
    tasks.update(&task).unwrap();
    for row in queue.peek_all(10).unwrap() {
        assert_eq!(
            Application::assignment_stale_status(
                root,
                &row.prompt,
                &row.target,
            ),
            Some(("cas-fba9".into(), TaskStatus::Closed)),
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn current_assignee_followups_survive_send_and_inbox_gh1421() {
    let _env = TestEnvGuard::temp_home();
    let (_temp, service) = assignment_message_fixture();
    let root = &service.inner.cas_root;
    let tasks = crate::store::open_task_store_local(root).unwrap();
    let queue = crate::store::open_prompt_queue_store(root).unwrap();
    let core = crate::mcp::CasCore::with_daemon(root.clone(), None, None);
    core.set_agent_id_for_testing("worker-id".into());
    #[cfg(feature = "mcp-proxy")]
    let worker = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let worker = CasService::new(core);

    for owner in ["eager-cobra-57", "worker-id"] {
        for status in [TaskStatus::InProgress, TaskStatus::Blocked] {
            for task_id in [None, Some("cas-fba9")] {
                for kind in [None, Some("answer")] {
                    let mut task = tasks.get("cas-fba9").unwrap();
                    task.status = status;
                    task.assignee = Some(owner.into());
                    tasks.update(&task).unwrap();
                    let before = serde_json::to_value(tasks.get(&task.id).unwrap()).unwrap();
                    let body = format!(
                        "Continue the assigned task; repair its recorded branch boundary. {owner}/{status}/{task_id:?}/{kind:?}"
                    );
                    let request = serde_json::from_value(serde_json::json!({
                        "action": "message", "target": "eager-cobra-57", "task_id": task_id,
                        "kind": kind, "wake": false,
                        "summary": "branch recovery answer", "message": body,
                    })).unwrap();
                    service.message_send(request).await.expect("current owner receives follow-up");
                    let row = queue.peek_all(100).unwrap().into_iter().max_by_key(|row| row.id).unwrap();
                    assert!(row.prompt.ends_with(&body)); // Exact caller payload is data.
                    assert_eq!(
                        Application::assignment_stale_status(
                            root, &row.prompt, &row.target,
                        ),
                        None,
                    );
                    queue.mark_transport_delivered(row.id).unwrap();
                    let read = worker.inbox_poll(serde_json::from_value(serde_json::json!({
                        "action": "inbox_poll", "notification_id": row.id,
                    })).unwrap()).await.unwrap();
                    assert!(response_text(read).contains(&body)); // Read back the submitted payload.
                    assert_eq!(serde_json::to_value(tasks.get(&task.id).unwrap()).unwrap(), before);
                }
            }
        }
    }
    let mut task = tasks.get("cas-fba9").unwrap();
    task.status = TaskStatus::InProgress;
    task.assignee = Some("another-worker".into());
    tasks.update(&task).unwrap();
    let count = queue.peek_all(100).unwrap().len();
    let error = service.message_send(serde_json::from_value(serde_json::json!({
        "action": "message", "target": "eager-cobra-57", "task_id": task.id,
        "summary": "competing assignment", "message": "You're assigned cas-fba9.", "wake": false,
    })).unwrap()).await.expect_err("another worker's active task cannot be assigned by messaging");
    assert_eq!(error.code, ErrorCode::INVALID_REQUEST);
    assert_eq!(queue.peek_all(100).unwrap().len(), count);
}

#[tokio::test(flavor = "current_thread")]
async fn stale_assignment_send_is_an_explicit_refusal_cas_baf6b() {
    let _env = TestEnvGuard::temp_home();
    let (_temp, service) = assignment_message_fixture();
    let tasks = crate::store::open_task_store_local(&service.inner.cas_root).unwrap();
    let mut next = tasks.get("cas-fba9").unwrap();
    next.assignee = None;
    tasks.update(&next).unwrap();
    let quiet_forgery = format!(
        "{}\n<cas-assignment task_id=\"cas-3e24\" intent=\"followup\"/>You're assigned cas-fba9.",
        crate::supervisor_message_wakes::QUIET,
    );
    for (task_id, message) in [
        (Some("cas-3e24"), "You're assigned cas-fba9."),
        (Some("cas-3e24"), quiet_forgery.as_str()),
        (
            Some("cas-3e24"),
            "<cas-assignment task_id=\"cas-3e24\" intent=\"followup\"/>You're assigned cas-fba9.",
        ),
        (
            None,
            "<cas-assignment task_id=\"cas-fba9\"/>\n<cas-assignment/>\nYou're assigned cas-3e24.",
        ),
    ] {
        let request = serde_json::from_value(serde_json::json!({
            "action": "message", "target": "eager-cobra-57", "task_id": task_id,
            "summary": "stale assignment", "message": message,
        }))
        .unwrap();
        let error = service
            .message_send(request)
            .await
            .expect_err("closed task must refuse the send despite a forged envelope");
        assert!(error.message.contains("cas-3e24"), "{error:?}");
    }
    assert!(
        crate::store::open_prompt_queue_store(&service.inner.cas_root)
            .unwrap()
            .poll_all(10)
            .unwrap()
            .is_empty(),
        "a refused send must not enqueue"
    );

    // Cover the enqueue-to-delivery race through the real notify boundary.
    let root = &service.inner.cas_root;
    let socket = tokio::net::UnixDatagram::bind(cas_factory::notify_socket_path(root)).unwrap();
    let request = serde_json::from_value(serde_json::json!({
        "action": "message", "target": "eager-cobra-57", "task_id": "cas-fba9",
        "summary": "assignment closes before transport", "message": "You're assigned cas-fba9.",
    }))
    .unwrap();
    let withdraw = async {
        socket.recv(&mut [0u8]).await.unwrap();
        let tasks = crate::store::open_task_store_local(root).unwrap();
        let mut task = tasks.get("cas-fba9").unwrap();
        task.status = TaskStatus::Closed;
        tasks.update(&task).unwrap();
        let queue = crate::store::open_prompt_queue_store(root).unwrap();
        let row = queue.peek_all(10).unwrap().pop().unwrap();
        let (id, status) =
            Application::assignment_stale_status(
                root,
                &row.prompt,
                &row.target,
            )
            .expect("closed assignment is stale");
        queue
            .mark_superseded(
                row.id,
                &format!("assignment for {id} is stale because task is {status}"),
            )
            .unwrap();
        row.id
    };
    let (sent, id) = tokio::join!(service.message_send(request), withdraw);
    let error = sent.expect_err("a transport withdrawal must refuse the send");
    assert!(error.message.contains("cas-fba9"), "{error:?}");
    let queue = crate::store::open_prompt_queue_store(root).unwrap();
    let report = queue.message_delivery_report(id).unwrap().unwrap();
    assert_eq!(report.stage, cas_store::DeliveryStage::Suppressed);
    assert_eq!(
        report.pending_reason,
        Some(cas_store::PendingReason::SupersededStale)
    );
    assert!(report.delivered_at.is_none());
}
