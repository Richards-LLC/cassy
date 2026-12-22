//! `server_handler` tests that need nothing from the `cas` application.

use crate::test_fixtures::server_handler::*;

/// cas-b1dd: a note append commits, then post-commit work stalls. The
/// caller is answered COMMITTED (a success, no retry invited) once the
/// grace elapses, well inside the budget; the stalled work is not dropped
/// and finishes in the background; the note exists exactly once.
#[tokio::test]
async fn stalled_post_commit_work_after_a_note_answers_committed_and_keeps_running_cas_b1dd() {
    use crate::CasCore;
    use crate::tools::service::CasService;
    use rmcp::handler::server::wrapper::Parameters;
    use std::sync::atomic::{AtomicBool, Ordering};
    let temp = tempfile::tempdir().unwrap();
    let core = CasCore::with_daemon(temp.path().join(".cas"), None, None);
    std::fs::create_dir_all(&core.cas_root).unwrap();
    let tasks = core.open_task_store().unwrap();
    tasks
        .add(&crate::types::Task::new("cas-note".into(), "existing".into()))
        .unwrap();
    let service = CasService::new(
        core,
        #[cfg(feature = "mcp-proxy")]
        None,
    );
    let arguments = serde_json::json!({"action":"notes", "id":"cas-note", "notes":"progress after the commit"});
    let finished = std::sync::Arc::new(AtomicBool::new(false));
    let sender = service.clone();
    let request = serde_json::from_value(arguments.clone()).unwrap();
    let done = finished.clone();
    let call = async move {
        let result = sender.task(Parameters(request)).await;
        // Post-commit work that outlives the grace (a blocked lock, the network).
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        done.store(true, Ordering::SeqCst);
        result
    };
    let started = std::time::Instant::now();
    let answered = service
        .call_with_deadline_and_grace(
            "task",
            arguments.as_object(),
            std::time::Duration::from_secs(10),
            std::time::Duration::from_millis(50),
            call,
        )
        .await
        .expect("a committed note is a success, not a tool error");
    assert!(started.elapsed() < std::time::Duration::from_secs(2), "answered within the grace, not the 10s budget");
    let text = result_text(&answered);
    assert_eq!(answered.is_error, Some(false));
    assert!(text.contains("cas-note"), "{text}");

    assert!(!finished.load(Ordering::SeqCst), "answered while post-commit work was still running");
    for _ in 0..50 {
        if finished.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(finished.load(Ordering::SeqCst), "post-commit work kept running after the answer");
    let notes = tasks.get("cas-note").unwrap().notes;
    assert_eq!(notes.matches("progress after the commit").count(), 1, "{notes}");
}

/// cas-b1dd: the terminal mark belongs to the close's Closed write. A
/// close that commits and then stalls is answered COMMITTED within the
/// grace, and the task is Closed exactly once.
#[tokio::test]
async fn stalled_post_commit_work_after_a_close_answers_committed_once_cas_b1dd() {
    use crate::CasCore;
    use crate::tools::service::CasService;
    use rmcp::handler::server::wrapper::Parameters;
    let temp = tempfile::tempdir().unwrap();
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();
    std::fs::write(cas_root.join("config.toml"), "[verification]\nenabled = false\n").unwrap();
    let core = CasCore::with_daemon(cas_root, None, None);
    let tasks = core.open_task_store().unwrap();
    let mut task = crate::types::Task::new("cas-done".into(), "planning chore".into());
    task.task_type = crate::types::TaskType::Chore;
    task.status = crate::types::TaskStatus::InProgress;
    task.execution_note = Some("no-code".into());
    task.external_ref = Some("https://example.com/runbook".into());
    tasks.add(&task).unwrap();
    let service = CasService::new(
        core,
        #[cfg(feature = "mcp-proxy")]
        None,
    );

    // The close commits its Closed write, then its post-commit work stalls past the grace.
    let arguments = serde_json::json!({"action":"close", "id":"cas-done", "reason":"runbook updated"});
    let sender = service.clone();
    let request = serde_json::from_value(arguments.clone()).unwrap();
    let close = async move {
        let result = sender.task(Parameters(request)).await;
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        result
    };
    let answered = service
        .call_with_deadline_and_grace(
            "task",
            arguments.as_object(),
            std::time::Duration::from_secs(10),
            std::time::Duration::from_millis(50),
            close,
        )
        .await;
    let closed = tasks.get("cas-done").unwrap();
    if closed.status == crate::types::TaskStatus::Closed {
        let text = result_text(&answered.expect("a committed close is a success"));
        assert!(text.contains("cas-done"), "{text}");
        assert_eq!(closed.notes.matches("Closed: runbook updated").count(), 1, "{}", closed.notes);
    } else {
        // A close the gates refused never committed its Closed write, so
        // nothing may claim COMMITTED.
        let text = match &answered {
            Ok(result) => result_text(result),
            Err(error) => error.message.to_string(),
        };
        assert!(!text.contains("COMMITTED"), "{text}");
        panic!("fixture close was refused, so the close path was not exercised: {text}");
    }
}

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

#[tokio::test]
async fn concurrent_timeout_receipts_do_not_turn_unknown_into_committed_cas_e4a8() {
    use crate::CasCore;
    use crate::tools::service::CasService;
    let temp = tempfile::tempdir().unwrap();
    let service = CasService::new(
        CasCore::with_daemon(temp.path().to_path_buf(), None, None),
        #[cfg(feature = "mcp-proxy")]
        None,
    );
    let arguments = serde_json::json!({"action":"message"});
    let budget = std::time::Duration::from_millis(10);
    let committed = async {
        crate::tools::service::mutation_receipt::message_committed(42);
        std::future::pending().await
    };
    let (committed, unknown) = tokio::join!(
        service.call_with_deadline("coordination", arguments.as_object(), budget, committed),
        service.call_with_deadline(
            "coordination",
            arguments.as_object(),
            budget,
            std::future::pending()
        ),
    );
    let committed = committed.unwrap_err().data.unwrap();
    assert_eq!(committed["mutation_outcome"], "COMMITTED");
    assert_eq!(committed["notification_id"], 42);
    let unknown = unknown.unwrap_err();
    let data = unknown.data.unwrap();
    // cas-cd0f: the uncommitted send keeps running under its continuation.
    assert_eq!(data["mutation_outcome"], "IN_PROGRESS");
    assert!(data["notification_id"].is_null());
    assert_eq!(data["budget_ms"], 10);
    assert!(data["elapsed_ms"].as_u64().unwrap() >= 10);
}
