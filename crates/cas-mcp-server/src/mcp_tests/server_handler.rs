//! `server_handler` tests that need nothing from the `cas` application.

#[tokio::test]
async fn message_timeout_after_commit_reports_notification_id_cas_e4a8() {
    use crate::CasCore;
    use crate::tools::service::CasService;
    use crate::test_env_guard::TestEnvGuard;
    use rmcp::handler::server::wrapper::Parameters;
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_NAME", "timeout-supervisor");
    env.set("CAS_AGENT_ROLE", "supervisor");
    let temp = tempfile::tempdir().unwrap();
    let core = CasCore::with_daemon(temp.path().join(".cas"), None, None);
    std::fs::create_dir_all(&core.cas_root).unwrap();
    core.register_agent("timeout-sender".into(), "timeout-supervisor".into(), None)
        .unwrap();
    // Unknown targets are refused before enqueue (cas-a19b). This
    // post-commit timeout fixture needs a routable local recipient.
    crate::store::open_agent_store(&core.cas_root)
        .unwrap()
        .register(&crate::types::Agent::new(
            "timeout-recipient-id".into(),
            "timeout-recipient".into(),
        ))
        .unwrap();
    let service = CasService::new(
        core,
        #[cfg(feature = "mcp-proxy")]
        None,
    );
    let arguments = serde_json::json!({
        "action": "message", "target": "timeout-recipient",
        "summary": "committed before slow handoff", "message": "durable message"
    });
    let sender = service.clone();
    let request = serde_json::from_value(arguments.clone()).unwrap();
    let call = async move {
        sender.coordination(Parameters(request)).await.unwrap();
        // Simulate post-commit work that outlives the response budget.
        std::future::pending::<Result<rmcp::model::CallToolResult, rmcp::ErrorData>>().await
    };
    let started = std::time::Instant::now();
    let error = service
        .call_with_deadline(
            "coordination",
            arguments.as_object(),
            std::time::Duration::from_millis(50),
            call,
        )
        .await
        .unwrap_err();
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "post-commit work blocked response"
    );
    let rows = crate::store::open_prompt_queue_store(&service.inner.cas_root)
        .unwrap()
        .peek_all(10)
        .unwrap();
    let row = rows
        .iter()
        .find(|row| row.target == "timeout-recipient")
        .unwrap();
    let outcome = error.message.to_string();
    assert_eq!(
        error.data.as_ref().unwrap()["mutation_outcome"],
        "COMMITTED"
    );
    assert_eq!(error.data.as_ref().unwrap()["notification_id"], row.id);
}

#[tokio::test]
async fn task_create_and_notes_timeouts_confirm_only_their_write_cas_e4a8() {
    use crate::CasCore;
    use crate::tools::service::CasService;
    use crate::test_env_guard::TestEnvGuard;
    use rmcp::handler::server::wrapper::Parameters;
    let _env = TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let core = CasCore::with_daemon(temp.path().join(".cas"), None, None);
    std::fs::create_dir_all(&core.cas_root).unwrap();
    // Start must observe its own commit even without a notifying/syncing
    // wrapper marking the SQLite write for it (cas-d5f4).
    std::fs::write(core.cas_root.join("config.toml"), "[notifications]\nenabled=false\n").unwrap();
    let agent = crate::types::Agent::new_with_role("start-agent".into(), "start-agent".into(), crate::types::AgentRole::Standard);
    core.open_agent_store().unwrap().register(&agent).unwrap();
    core.set_agent_id_for_testing(agent.id.clone());
    let tasks = core.open_task_store().unwrap();
    tasks
        .add(&crate::types::Task::new(
            "cas-note".into(),
            "existing".into(),
        ))
        .unwrap();
    let service = CasService::new(
        core,
        #[cfg(feature = "mcp-proxy")]
        None,
    );
    for arguments in [
        serde_json::json!({"action":"create", "title":"timeout creation", "risk":"none"}),
        serde_json::json!({"action":"notes", "id":"cas-note", "notes":"committed note"}),
        serde_json::json!({"action":"start", "id":"cas-note", "brief":true}),
    ] {
        let sender = service.clone();
        let request = serde_json::from_value(arguments.clone()).unwrap();
        let call = async move {
            sender.task(Parameters(request)).await.unwrap();
            std::future::pending().await
        };
        let result = service
            .call_with_deadline(
                "task",
                arguments.as_object(),
                std::time::Duration::from_millis(100),
                call,
            )
            .await;

        let data = if arguments["action"] == "start" {
            // A terminal start now acknowledges assignment acceptance.
            // Create/note deadline errors still report their own commits.
            let answer = result.unwrap();
            assert_eq!(answer.is_error, Some(false));
            let data = answer.structured_content.unwrap();
            assert_eq!(data["action"], "start");
            assert_eq!(data["task_id"], "cas-note");
            assert_eq!(data["recovery"]["kind"], "start_context");
            data
        } else {
            result.unwrap_err().data.unwrap()
        };
        assert_eq!(data["mutation_outcome"], "COMMITTED");
    }
    assert_eq!(tasks.list(None).unwrap().len(), 2);
    assert_eq!(tasks.get("cas-note").unwrap().status, crate::types::TaskStatus::InProgress);
    assert!(
        tasks
            .get("cas-note")
            .unwrap()
            .notes
            .contains("committed note")
    );
}
