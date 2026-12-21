//! Consume either an immediate merge result or its durable continuation.
use std::path::Path;

use rmcp::model::CallToolResult;
use serde_json::Value;

pub async fn completed(root: &Path, task: &str, answer: CallToolResult) -> (CallToolResult, Option<Value>) {
    let Some(data) = answer.structured_content.as_ref().filter(|data| data["receipt_path"].is_string()) else {
        return (answer, None);
    };
    let saved = late_receipt(root, task, data).await;
    let result = serde_json::from_value(saved["result"]["ok"].clone())
        .unwrap_or_else(|error| panic!("merge continuation did not return a tool result: {error}; {saved}"));
    (result, Some(saved))
}

async fn late_receipt(root: &Path, task: &str, data: &Value) -> Value {
    assert!(matches!((data["mutation_outcome"].as_str(), data["state"].as_str()),
        (Some("COMMITTED"), Some("merged")) | (Some("IN_PROGRESS"), Some("preparing"))));
    let path = data["receipt_path"].as_str().unwrap();
    let id = data["receipt_id"].as_str().unwrap();
    let store = cas::store::open_task_store(root).unwrap();
    let notices = cas::store::open_prompt_queue_store(root).unwrap();
    let saved = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            let saved: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            // Keep the fixture alive through both durable outcome channels.
            if matches!(saved["state"].as_str(), Some("completed" | "held" | "refused"))
                && store.get(task).unwrap().notes.contains(id)
                && notices.peek_all(1000).unwrap().iter().any(|notice| notice.prompt.contains(id)) {
                break saved;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }).await.expect("merge continuation must persist its result and task citation");
    assert_eq!(saved["receipt_id"], id);
    assert!(matches!((saved["mutation_outcome"].as_str(), saved["state"].as_str()),
        (Some("COMMITTED"), Some("completed")) | (Some("NOT_COMMITTED"), Some("held" | "refused"))));
    saved
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Landing { Explicit, WorkerOnly, ConcurrentClose }

pub async fn check_contained_close(
    cas_root: &Path,
    service: &cas::mcp::CasService,
    mut request: cas_mcp::types::CoordinationRequest,
    case: Landing,
) -> String {
    use cas::mcp::tools::core::task::lifecycle::close_ops::lifecycle_race_hook;
    use cas::types::TaskStatus;
    use rmcp::handler::server::wrapper::Parameters;

    let tasks = cas::store::open_task_store(cas_root).unwrap();
    let id = request.task_id.clone().unwrap();
    if case == Landing::WorkerOnly {
        request.task_id = None;
    } else if case == Landing::ConcurrentClose {
        let root = cas_root.to_owned();
        let task_id = id.clone();
        lifecycle_race_hook::before_terminal_write(&id, move || {
            let store = cas::store::open_task_store(&root).unwrap();
            let mut task = store.get(&task_id).unwrap();
            task.proof_targets = vec!["corrected::scope".into()];
            store.update(&task).unwrap();
        });
        let root = cas_root.to_owned();
        let task_id = id.clone();
        lifecycle_race_hook::before_queue_handoff(&id, move || {
            let store = cas::store::open_task_store(&root).unwrap();
            let mut task = store.get(&task_id).unwrap();
            assert_ne!(task.status, TaskStatus::Closed);
            task.status = TaskStatus::Closed;
            store.update(&task).unwrap();
        });
    }

    let late = async |error: Option<rmcp::ErrorData>| {
        let mut args = serde_json::json!({"action":"worktree_merge", "id":request.id});
        if let Some(task) = &request.task_id {
            args["task_id"] = task.clone().into();
        }
        let (resume, held) = tokio::sync::oneshot::channel();
        let (handler, request) = (service.clone(), request.clone());
        let answer = service.call_with_deadline("factory", args.as_object(), std::time::Duration::from_secs(1), async move {
            held.await.unwrap();
            match error {
                Some(lock) => Err(lock),
                None => handler.factory(Parameters(request)).await,
            }
        }).await.unwrap();
        resume.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(20), service.tool_work.wait_idle()).await.unwrap();
        let data = answer.structured_content.unwrap();
        let saved: Value = serde_json::from_slice(&std::fs::read(data["receipt_path"].as_str().unwrap()).unwrap()).unwrap();
        assert_eq!(saved["receipt_id"], data["receipt_id"]);
        assert_eq!(saved["mutation_outcome"], "NOT_COMMITTED");
        assert!(saved["commit"].is_null());
        let db = rusqlite::Connection::open(cas_root.join("cas.db")).unwrap();
        let (count, kind): (i64, Option<String>) = db.query_row(
            "SELECT count(*), min(kind) FROM prompt_queue WHERE source LIKE 'supervisor-notice:%' AND instr(prompt, ?1)>0",
            [saved["receipt_id"].as_str().unwrap()], |row| Ok((row.get(0)?, row.get(1)?)),
        ).unwrap();
        assert_eq!(count, 1, "one supervisor notice per receipt");
        let task = tasks.get(&id).unwrap();
        assert_eq!(task.status, TaskStatus::Closed);
        let noted = task.notes.contains(saved["receipt_id"].as_str().unwrap());
        eprintln!("{case:?} state={} task={} status={} note={noted} kind={kind:?} action_wakes={} close={}", saved["state"], saved["task_id"], saved["task_status"], u8::from(kind.is_none()), saved["merge_close_outcome"]);
        (saved, kind)
    };
    let (saved, kind) = late(None).await;
    assert_eq!(saved["state"], "held");
    let contained: CallToolResult = serde_json::from_value(saved["result"]["ok"].clone()).unwrap();
    let result = super::get_text(&contained);
    assert!(result.contains("Already contained"), "{result}");
    assert!(saved["merge_close_outcome"].as_str().is_some_and(|line| result.contains(line)));
    assert!(!tasks.get(&id).unwrap().notes.contains("Merge refused"));
    if case == Landing::Explicit {
        assert_eq!(kind.as_deref(), Some("state:merge_outcome_held"), "{saved}");
        assert!(result.contains("Cassy closed"), "{result}");
        let lock = rmcp::ErrorData::invalid_request("Target lock busy", Some(serde_json::json!({"reason":"target_lock_wait_expired"})));
        let (failed, kind) = late(Some(lock)).await;
        assert_eq!(failed["state"], "refused");
        assert_eq!(kind, None);
    }
    result
}
