//! MCP tests from `crates/cas-mcp-server/src/tools/service/server_handler/tests.rs` that need the `cas` application.

fn result_text(result: &rmcp::model::CallToolResult) -> String {
    serde_json::to_string(result).unwrap()
}

const SPAWN_FIXTURE_SESSION: &str = "spawn-receipt-fixture";

fn task_scoped_spawn_fixture(
    env: &mut crate::test_env_guard::TestEnvGuard,
    task_id: &str,
) -> (tempfile::TempDir, std::path::PathBuf, crate::mcp::CasService) {
    use crate::mcp::{CasCore, CasService};

    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_AGENT_NAME", SPAWN_FIXTURE_SESSION);
    env.set("CAS_FACTORY_SESSION", SPAWN_FIXTURE_SESSION);
    env.set("CAS_FACTORY_BUILD_GUARD", "off");
    let temp = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git").args(args)
            .current_dir(temp.path()).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    };
    git(&["init", "-b", "main"]);
    git(&["-c", "user.name=Fixture", "-c", "user.email=fixture@example.test",
        "commit", "--allow-empty", "-m", "fixture"]);
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let tasks = crate::store::open_task_store(&root).unwrap();
    tasks.add(&cas_types::Task::new(task_id.into(), "Spawn receipt fixture".into())).unwrap();
    let service = CasService::new(CasCore::with_daemon(root.clone(), None, None),
        #[cfg(feature = "mcp-proxy")] None);
    (temp, root, service)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_scoped_spawn_can_restaff_after_shutdown_cas_3a51() {
    use crate::mcp::tools::Application;
    use cas_store::{SpawnLifecycleState, SpawnRequest};
    use std::time::Duration;

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let task_id = "cas-restaff";
    let (_temp, root, service) = task_scoped_spawn_fixture(&mut env, task_id);
    let queue = crate::store::open_spawn_queue_store(&root).unwrap();
    let spawn = async || {
        let request = serde_json::from_value(serde_json::json!({
            "action":"spawn_workers", "isolate":true, "task_id":task_id, "cli":"grok"
        })).unwrap();
        let answer = service
            .factory_with_budget_for_testing(request, Duration::from_secs(5), Duration::ZERO)
            .await.unwrap();
        assert_ne!(answer.is_error, Some(true), "{answer:?}");
        tokio::time::timeout(Duration::from_secs(10), service.tool_work.wait_idle())
            .await.unwrap();
        answer
    };

    spawn().await;
    let [admitted]: [SpawnRequest; 1] = queue.poll(SPAWN_FIXTURE_SESSION, 10).unwrap().try_into().unwrap();
    let worker = &admitted.worker_names[0];
    queue.record_spawn_state(admitted.id, SpawnLifecycleState::Launched, Some(worker), None).unwrap();
    assert_eq!(spawn().await.structured_content.unwrap()["request_id"], admitted.id);
    assert!(queue.peek(10).unwrap().is_empty());

    let agents = crate::store::open_agent_store(&root).unwrap();
    let mut agent = cas_types::Agent::new_with_role("registered-worker".into(), worker.clone(), cas_types::AgentRole::Worker);
    agent.agent_type = cas_types::AgentType::Worker;
    agent.factory_session = Some(SPAWN_FIXTURE_SESSION.into());
    agents.register(&agent).unwrap();
    Application::assign_worker(&root, task_id, worker);
    queue.record_spawn_state(admitted.id, SpawnLifecycleState::Registered, Some(worker), None).unwrap();

    agents.unregister(&agent.id).unwrap();
    assert_eq!(Application::settle_shutdown(&root, agents.as_ref(), &agent), 1);

    spawn().await;
    let [queued]: [SpawnRequest; 1] = queue.peek(10).unwrap().try_into().unwrap();
    assert_ne!(queued.id, admitted.id);
    assert_eq!(queued.task_id.as_deref(), Some(task_id));
}

/// cas-badb (GH #1302): a subagent (here a task-verifier) shares its
/// parent's MCP server. Its CAS tool calls must neither show nor consume
/// the parent's mail; the parent's own next call still receives it.
#[tokio::test]
async fn subagent_mcp_call_does_not_consume_parent_mail_cas_badb() {
    use crate::mcp::{CasCore, CasService};
    use crate::test_env_guard::TestEnvGuard;
    use cas_store::{DeliveryStage, PromptQueueStore, SqlitePromptQueueStore, SurfacingSource};
    let temp = tempfile::tempdir().unwrap();
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_NAME", Some("parent-supervisor")),
        ("CAS_AGENT_ROLE", Some("supervisor")),
        ("CAS_FACTORY_SUPERVISOR_CLI", Some("claude")),
        ("CAS_FACTORY_SESSION", Some("badb-factory")),
        (crate::internal_llm::INTERNAL_LLM_ENV, None),
    ]);
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    core.register_agent("parent-session".into(), "parent-supervisor".into(), None)
        .unwrap();
    let service = CasService::new(
        core,
        #[cfg(feature = "mcp-proxy")]
        None,
    );
    let account = temp.path().join("account");
    let slug = crate::factory_context_reset::claude_project_slug(
        &std::env::current_dir().unwrap().to_string_lossy(),
    );
    let transcripts = account.join("projects").join(slug);
    let subagents = transcripts.join("parent-session").join("subagents");
    std::fs::create_dir_all(&subagents).unwrap();
    let tool_use = |id: &str, sidechain: bool| {
        serde_json::json!({
            "type": "assistant",
            "isSidechain": sidechain,
            "message": {"content": [{"type": "tool_use", "id": id, "name": "mcp__cas__task"}]},
        })
        .to_string()
    };
    // The parent's transcript names the verifier's call only inside a
    // sidechain record and a tool result, never as its own tool_use.
    let parent = [
        serde_json::json!({"type":"user", "promptId":"parent-turn",
            "timestamp": (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339(),
            "message":{"content":"continue"}})
        .to_string(),
        tool_use("toolu_parent", false),
        tool_use("toolu_sidechain", true),
        serde_json::json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "toolu_verifier"}]}})
        .to_string(),
    ]
    .join("\n");
    std::fs::write(transcripts.join("parent-session.jsonl"), &parent).unwrap();
    std::fs::write(
        subagents.join("agent-verifier.jsonl"),
        tool_use("toolu_verifier", false),
    )
    .unwrap();
    let store = service.inner.open_agent_store().unwrap();
    let mut agent = store.get("parent-session").unwrap();
    agent.metadata.insert(
        "worker_account_dir".into(),
        account.to_string_lossy().into_owned(),
    );
    agent.metadata.insert("worker_cli".into(), "claude".into());
    store.update(&agent).unwrap();
    let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
    queue.init().unwrap();
    let first_body = "peer ask for the parent ".to_owned() + &"a".repeat(2_600);
    let first = queue
        .enqueue_with_summary(
            "worker-a",
            "parent-supervisor",
            &crate::supervisor_message_wakes::attach_waking_kind(&first_body, "ask"),
            Some("badb-factory"),
            Some("review the pending branch"),
        )
        .unwrap();
    // The harness accepted the transport, but no recipient turn carried the body.
    queue.mark_transport_delivered(first).unwrap();
    queue
        .record_recipient_surfaced(
            first,
            "parent-supervisor",
            SurfacingSource::TransportDelivered,
        )
        .unwrap();
    let second_body = "next pending request ".to_owned() + &"b".repeat(2_600);
    let second = queue
        .enqueue_with_summary(
            "worker-b",
            "parent-supervisor",
            &crate::supervisor_message_wakes::attach_waking_kind(&second_body, "ask"),
            Some("badb-factory"),
            Some("second pending decision"),
        )
        .unwrap();
    let before = queue.message_delivery_report(first).unwrap().unwrap();
    assert_eq!(before.stage, DeliveryStage::Delivered);
    assert!(before.confirmed_at.is_none());
    // pin: the existing message_status JSON field must distinguish handoff from rendering.
    assert_eq!(
        serde_json::to_value(&before).unwrap()["recipient_receipt"],
        "transport_delivered"
    );
    let budget = std::time::Duration::from_millis(500);

    for caller in [
        Some("toolu_verifier"),
        Some("toolu_sidechain"),
        Some("toolu_unknown"),
        None,
    ] {
        let output = service
            .append_factory_context_for_caller(
                Ok(CasCore::success("verifier result")),
                budget,
                caller.map(str::to_owned),
            )
            .await
            .unwrap();
        assert_eq!(
            output.content.len(),
            1,
            "{caller:?} must not see the parent's mail"
        );
        assert_eq!(
            queue.recipient_receipt(first, "parent-supervisor").unwrap(),
            Some(SurfacingSource::TransportDelivered)
        );
        assert!(
            queue
                .message_delivery_report(first)
                .unwrap()
                .unwrap()
                .confirmed_at
                .is_none()
        );
    }
    // The next real parent turn automatically takes the provisional handoff.
    let next = serde_json::json!({"type":"user", "promptId":"parent-next-turn",
        "timestamp": chrono::Utc::now().to_rfc3339(), "message":{"content":"continue again"}});
    let transcript = transcripts.join("parent-session.jsonl");
    std::fs::write(
        &transcript,
        format!("{parent}\n{next}\n{}", tool_use("toolu_parent_next", false)),
    )
    .unwrap();
    let hook = cas_core::hooks::HookInput {
        session_id: "parent-session".into(),
        agent_role: Some("supervisor".into()),
        transcript_path: Some(transcript.to_string_lossy().into_owned()),
        ..Default::default()
    };
    let block = crate::hooks::handlers::handlers_middle::factory_inbox::surface_factory_inbox(
        Some(temp.path()),
        &hook,
    )
    .unwrap();
    assert!(block.contains(&format!("(msg {first})")));
    assert!(!block.contains(&first_body));
    let snapshot_fields = block[block.find("<cas-state>").unwrap()..].trim().splitn(3, '\n').nth(2).unwrap();
    assert!(!block.contains(&second_body), "overflow must remain unread");
    assert!(block.contains(&second.to_string()));
    // pin: overflow is actionable by id and original summary, not an anonymous count.
    assert!(block.contains("second pending decision"), "{block}");
    let rendered = queue.message_delivery_report(first).unwrap().unwrap();
    assert_eq!(
        rendered.recipient_receipt,
        Some(SurfacingSource::HookSurfaced)
    );
    assert!(rendered.confirmed_at.is_some());
    assert!(
        queue
            .message_delivery_report(second)
            .unwrap()
            .unwrap()
            .confirmed_at
            .is_none()
    );
    // The parent's next tool boundary recovers overflow without an explicit inbox poll.
    assert!(crate::state_snapshot::reset(temp.path(), &hook).is_none());
    let output = service
        .append_factory_context_for_caller(
            Ok(CasCore::success("parent result")),
            budget,
            Some("toolu_parent_next".into()),
        )
        .await
        .unwrap();
    assert_eq!(output.content.len(), 2);
    assert!(result_text(&output).contains(&format!("(msg {second})")));
    assert!(!result_text(&output).contains(&second_body));
    assert!(output.content.iter().filter_map(|block| block.as_text()).any(|text| text.text.contains(snapshot_fields)));
    assert_eq!(
        queue
            .recipient_receipt(second, "parent-supervisor")
            .unwrap(),
        Some(SurfacingSource::HookSurfaced)
    );
}
