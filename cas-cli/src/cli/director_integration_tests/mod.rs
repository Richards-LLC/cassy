//! Exercise CLI and MCP producers here. Director tests consume their output
//! through the private detector and prompt APIs.

use std::path::Path;

use cas_types::{Agent, AgentRole, QaPass, Task, TaskStatus};

pub(crate) fn assert_codex_rollout(root: &tempfile::TempDir, worker: &Agent, rollout: &Path) {
    assert_eq!(crate::cli::factory::wedged::resolve_worker(root.path(), &worker.name).unwrap().transcript_path.as_deref(), Some(rollout.canonicalize().unwrap().as_path()));
}

pub(crate) fn route_qa_rejection(root: &Path, rejected: &QaPass, reviewer: &str) -> String {
    let core = crate::mcp::CasCore::with_daemon(root.to_path_buf(), None, None);
    #[cfg(feature = "mcp-proxy")]
    let service = crate::mcp::CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = crate::mcp::CasService::new(core);
    service.route_qa_rejection(rejected, reviewer, "fix needed")
}

pub(crate) fn for_each_terminal_notice(
    check: impl Fn(cas_factory::DirectorData, Task, &str, bool),
) {
    use crate::mcp::tools::core::task::lifecycle::supervisor_push::{
        LifecycleTransition, emit_task_lifecycle_transition,
    };

    for (status, actor, shutdown) in [
        (TaskStatus::Closed, "supervisor", true),
        (TaskStatus::Closed, "swift-fox", false),
        (TaskStatus::Closed, "swift-fox", true),
        (TaskStatus::Cancelled, "supervisor", true),
    ] {
        let temp = tempfile::TempDir::new().unwrap();
        let dir = crate::store::init_cas_dir(temp.path()).unwrap();
        let agents = crate::store::open_agent_store(&dir).unwrap();
        let session = std::env::var("CAS_FACTORY_SESSION").unwrap_or("gh1124".into());
        for (id, name, role) in [
            ("sup-id", "supervisor", AgentRole::Supervisor),
            ("worker-id", "swift-fox", AgentRole::Worker),
        ] {
            let mut agent = Agent::new_with_role(id.into(), name.into(), role);
            agent.factory_session = Some(session.clone());
            if role == AgentRole::Worker && shutdown {
                agent.mark_shutdown();
            }
            agents.register(&agent).unwrap();
        }
        let tasks = crate::store::open_task_store_cached(&dir).unwrap();
        let mut task = Task::new("cas-gh1124".into(), "Delivered work".into());
        task.assignee = Some("swift-fox".into());
        task.status = TaskStatus::InProgress;
        tasks.add(&task).unwrap();
        task.status = status;
        task.closed_at = Some(chrono::Utc::now());
        task.updated_at = tasks.update(&task).unwrap();
        let sq = crate::store::open_supervisor_queue_store(&dir).unwrap();
        let pq = crate::store::open_prompt_queue_store(&dir).unwrap();
        if status == TaskStatus::Closed {
            // The real close handler calls this durable relay with its
            // authenticated actor; supervisor_override does not change it.
            emit_task_lifecycle_transition(
                sq.as_ref(),
                Some(pq.as_ref()),
                agents.as_ref(),
                &task.id,
                &task.title,
                TaskStatus::InProgress,
                status,
                actor,
                Some("supervisor_override=true: merged delivery verified"),
                LifecycleTransition::Closed,
                &task.updated_at.to_rfc3339(),
            )
            .unwrap();
            let durable = sq.peek("sup-id", 10).unwrap();
            assert_eq!(durable.len(), 1);
            let payload: serde_json::Value = serde_json::from_str(&durable[0].payload).unwrap();
            assert_eq!(payload["actor"], actor);
            assert!(durable[0].prompt_delivered_at.is_some());
        }
        let notices = pq.peek_all(10).unwrap();
        if status == TaskStatus::Closed && actor == "swift-fox" {
            assert_eq!(notices.len(), 1, "one authoritative worker-close notice");
            let envelope = crate::prompt_revalidation::parse_lifecycle_envelope(&notices[0].prompt).unwrap();
            assert_eq!(envelope.task_id, task.id);

            assert!(notices[0].prompt.contains(&format!("actor=\"{actor}\"")));
        } else {
            assert!(
                notices.is_empty(),
                "the supervisor gets no echo for their own close/cancel"
            );
        }
        let data = cas_factory::DirectorData::load_fast(&dir).unwrap();
        check(data, task, actor, shutdown);
    }
}
