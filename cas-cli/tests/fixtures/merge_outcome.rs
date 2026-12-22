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
    let path = Path::new(data["receipt_path"].as_str().unwrap());
    let id = data["receipt_id"].as_str().unwrap();
    let encoded_id = serde_json::to_vec(id).unwrap();
    let running = std::fs::read_dir(path.parent().unwrap()).unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|entry| {
            entry.extension().is_some_and(|ext| ext == "active")
                && std::fs::read(entry).is_ok_and(|receipt| receipt == encoded_id)
        })
        .map(|active| std::fs::OpenOptions::new().read(true).write(true)
            .open(active.with_extension("running")).unwrap());
    let store = cas::store::open_task_store(root).unwrap();
    let notices = cas::store::open_prompt_queue_store(root).unwrap();
    let saved = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            let saved: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            // The writer can still cause a replay after publishing the outcome.
            if matches!(saved["state"].as_str(), Some("completed" | "held" | "refused"))
                && store.get(task).unwrap().notes.contains(id)
                && notices.peek_all(1000).unwrap().iter().any(|notice| notice.prompt.contains(id))
                && running.as_ref().is_none_or(|lock| match fs2::FileExt::try_lock_exclusive(lock) {
                    Ok(()) => true,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => false,
                    Err(error) => panic!("could not check merge receipt {id} lock: {error}"),
                }) {
                break saved;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }).await.expect("merge continuation must publish its outcome and release its running lock");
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
        let store = tasks.clone();
        let task_id = id.clone();
        lifecycle_race_hook::before_terminal_write(&id, move || {
            let mut task = store.get(&task_id).unwrap();
            task.proof_targets = vec!["corrected::scope".into()];
            store.update(&task).unwrap();
        });
        let store = tasks.clone();
        let task_id = id.clone();
        lifecycle_race_hook::before_queue_handoff(&id, move || {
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
        let saved = late_receipt(cas_root, &id, answer.structured_content.as_ref().unwrap()).await;
        assert_eq!(saved["task_id"], id);
        assert_eq!(saved["task_status"], "closed");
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
        eprintln!("{case:?} state={} task={} status={} kind={kind:?} action_wakes={} close={}",
            saved["state"], saved["task_id"], saved["task_status"], u8::from(kind.is_none()), saved["merge_close_outcome"]);
        (saved, kind)
    };
    let (saved, kind) = late(None).await;
    assert_eq!(saved["state"], "held");
    let contained: CallToolResult = serde_json::from_value(saved["result"]["ok"].clone()).unwrap();
    let result = super::get_text(&contained);
    assert!(result.contains("Already contained"), "{result}");
    assert!(saved["merge_close_outcome"].as_str().is_some_and(|line| result.contains(line)));
    assert!(!tasks.get(&id).unwrap().notes.contains("Merge refused"));
    if case == Landing::ConcurrentClose {
        assert_eq!(kind, None);
        assert!(saved["merge_close_outcome"].as_str().unwrap().contains("G-84"), "{result}");
    } else {
        assert_eq!(kind.as_deref(), Some("state:merge_outcome_held"), "{saved}");
        assert!(result.contains("Cassy closed"), "{result}");
        assert!(tasks.get(&id).unwrap().notes.contains("Merge already contained"));
    }
    if case == Landing::Explicit {
        let lock = rmcp::ErrorData::invalid_request("Target lock busy", Some(serde_json::json!({"reason":"target_lock_wait_expired"})));
        let (failed, kind) = late(Some(lock)).await;
        assert_eq!(failed["state"], "refused");
        assert_eq!(kind, None);
    }
    result
}
