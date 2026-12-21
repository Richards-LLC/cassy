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

/// Exercise a verified landing and replay competing results through the same response deadline.
pub async fn check_contained_close(
    cas_root: &Path,
    service: &cas::mcp::CasService,
    request: cas_mcp::types::CoordinationRequest,
) -> String {
    use cas::types::{Task, TaskStatus};
    use rmcp::handler::server::wrapper::Parameters;
    let tasks = cas::store::open_task_store(cas_root).unwrap();
    let task_id = request.task_id.as_deref().unwrap();
    // Let the response expire before releasing either the real merge or a competing result.
    let late = async |id: &str, replay: Option<Result<CallToolResult, rmcp::ErrorData>>| {
        let args = serde_json::json!({"action":"worktree_merge", "id":request.id, "task_id":id});
        let (resume, held) = tokio::sync::oneshot::channel();
        let (handler, request) = (service.clone(), request.clone());
        let answer = service.call_with_deadline("factory", args.as_object(), std::time::Duration::from_secs(1), async move {
            held.await.unwrap();
            match replay {
                Some(result) => result,
                None => handler.factory(Parameters(request)).await,
            }
        }).await.unwrap();
        resume.send(()).unwrap();
        let saved = late_receipt(cas_root, id, answer.structured_content.as_ref().unwrap()).await;
        assert_eq!(saved["task_status"], "closed", "{saved}");
        assert_eq!(saved["mutation_outcome"], "NOT_COMMITTED");
        assert!(saved["commit"].is_null());
        let db = rusqlite::Connection::open(cas_root.join("cas.db")).unwrap();
        let (count, kind): (i64, Option<String>) = db.query_row(
            "SELECT count(*), min(kind) FROM prompt_queue WHERE source LIKE 'supervisor-notice:%' AND instr(prompt, ?1)>0",
            [saved["receipt_id"].as_str().unwrap()], |row| Ok((row.get(0)?, row.get(1)?)),
        ).unwrap();
        assert_eq!(count, 1, "one supervisor notice per receipt");
        (saved, kind)
    };
    let (saved, kind) = late(task_id, None).await;
    assert_eq!(kind.as_deref(), Some("state:merge_outcome_held"), "{saved}");
    assert_eq!(saved["state"], "held");
    let mut contained: CallToolResult = serde_json::from_value(saved["result"]["ok"].clone()).unwrap();
    let result = super::get_text(&contained);
    assert!(result.contains("Already contained") && result.contains("Cassy closed"), "{result}");
    assert!(saved["merge_close_outcome"].as_str().is_some_and(|line| result.contains(line)));
    assert!(!tasks.get(task_id).unwrap().notes.contains("Merge refused"));

    // The quiet notice must not consume a real failure's wake at the same closed tip.
    let lock = rmcp::ErrorData::invalid_request("Target lock busy", Some(serde_json::json!({"reason":"target_lock_wait_expired"})));
    let (failed, kind) = late(task_id, Some(Err(lock))).await;
    assert_eq!(failed["state"], "refused");
    assert_eq!(kind, None);

    let mut raced = Task::new("cas-raced".into(), "Concurrent close".into());
    raced.status = TaskStatus::Closed;
    tasks.add(&raced).unwrap();
    contained.content = vec![rmcp::model::ContentBlock::text("Close is waiting on a gate")];
    contained.structured_content.as_mut().unwrap()["closed"] = false.into();
    let (held, kind) = late(&raced.id, Some(Ok(contained))).await;
    assert_eq!(held["state"], "held");
    assert_eq!(kind, None);
    result
}
