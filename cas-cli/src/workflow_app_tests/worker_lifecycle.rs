//! `worker_lifecycle` through the `cas` application: MCP task and factory
//! handlers, queue delivery and close continuation.

use crate::worker_lifecycle::*;
use crate::test_env_guard::TestEnvGuard;
use std::fs::File;
use std::path::Path;

use cas_types::{Agent, AgentRole, Task, TaskStatus};
use rmcp::{ErrorData as McpError, handler::server::wrapper::Parameters, model::CallToolResult};
use serde_json::Value;

use crate::mcp::tools::core::task::lifecycle::supervisor_push;
use crate::mcp::tools::service::close_continuation;
use crate::mcp::{CasCore, CasService, tools::IdRequest};

type ToolResult = Result<CallToolResult, McpError>;

trait LifecycleTestHooks {
    fn test_core(&self, root: &Path, agent: &str) -> impl TestCore;
    fn request_changes(&self, root: &Path, task: &Task, decision: &str, branch: &str) -> Result<i64, String>;
    fn shutdown_guards(&self, root: &Path, worker: &str) -> Result<Vec<File>, String>;
}

trait TestCore {
    fn service(self) -> impl TestService;
    async fn start(&self, id: &str) -> ToolResult;
    async fn close(&self, request: Value) -> ToolResult;
    async fn advance_queue_after_delivery(&self, id: &str) -> Result<Option<String>, McpError>;
}

trait TestService {
    async fn task_request(&self, request: Value) -> ToolResult;
    async fn factory_request(&self, request: Value) -> ToolResult;
}

impl LifecycleTestHooks for Application {
    fn test_core(&self, root: &Path, agent: &str) -> impl TestCore {
        let core = CasCore::with_daemon(root.to_path_buf(), None, None);
        core.set_agent_id_for_testing(agent.into());
        core
    }

    fn request_changes(
        &self,
        root: &Path,
        task: &Task,
        decision: &str,
        branch: &str,
    ) -> Result<i64, String> {
        supervisor_push::queue_request_changes_notice(root, task, decision, branch)
    }

    fn shutdown_guards(&self, root: &Path, worker: &str) -> Result<Vec<File>, String> {
        close_continuation::shutdown_guards(root, [worker])
    }
}

impl TestCore for CasCore {
    fn service(self) -> impl TestService {
        CasService::new(
            self,
            #[cfg(feature = "mcp-proxy")]
            None,
        )
    }

    async fn start(&self, id: &str) -> ToolResult {
        self.cas_task_start(Parameters(IdRequest { id: id.into() }))
            .await
    }

    async fn close(&self, request: Value) -> ToolResult {
        self.cas_task_close(Parameters(serde_json::from_value(request).unwrap()))
            .await
    }

    async fn advance_queue_after_delivery(&self, id: &str) -> Result<Option<String>, McpError> {
        CasCore::advance_queue_after_delivery(self, id).await
    }
}

impl TestService for CasService {
    async fn task_request(&self, request: Value) -> ToolResult {
        self.task(Parameters(serde_json::from_value(request).unwrap()))
            .await
    }

    async fn factory_request(&self, request: Value) -> ToolResult {
        self.factory(Parameters(serde_json::from_value(request).unwrap()))
            .await
    }
}

fn fixture(env: &mut TestEnvGuard, cli: &str) -> (std::path::PathBuf, Agent, Task) {
    let project = env.home().join(cli);
    let root = project.join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    env.set("CAS_ROOT", &root);
    env.set("CAS_FACTORY_SESSION", "lifecycle-factory");
    env.set("CAS_FACTORY_MODE", "1");
    env.remove(crate::internal_llm::INTERNAL_LLM_ENV);
    std::fs::write(root.join("config.toml"), format!(
        "[project]\ncanonical_id='lifecycle-fixture'\n[factory]\nartifacts_root={:?}\n[orchestration.auto_prompt]\nenabled=true\non_task_assigned=true\n",
        project.join("artifacts").to_string_lossy(),
    )).unwrap();
    let tasks = crate::store::open_task_store(&root).unwrap();
    tasks.init().unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    agents.init().unwrap();
    let mut worker = Agent::new_with_role(
        format!("{cli}-session"),
        format!("{cli}-worker"),
        AgentRole::Worker,
    );
    worker.factory_session = Some("lifecycle-factory".into());
    worker.metadata.insert("worker_cli".into(), cli.into());
    worker
        .metadata
        .insert("clone_path".into(), project.to_string_lossy().into());
    worker.metadata.insert(
        "worker_model".into(),
        if cli == "codex" {
            "gpt-6.1-sol"
        } else {
            "claude-sonnet-5-5"
        }
        .into(),
    );
    agents.register(&worker).unwrap();
    let mut owner = Agent::new_with_role("owner".into(), "owner".into(), AgentRole::Supervisor);
    owner.factory_session = worker.factory_session.clone();
    agents.register(&owner).unwrap();
    let mut task = Task::new(format!("cas-{cli}"), "Work".into());
    task.assignee = Some(worker.name.clone());
    task.status = TaskStatus::InProgress;
    tasks.add(&task).unwrap();
    (root, worker, task)
}

#[tokio::test]
async fn assignment_and_start_require_a_fresh_worker_cas_8d7a() {
    let mut env = TestEnvGuard::temp_home();
    for cli in ["claude", "codex"] {
        let (root, worker, first) = fixture(&mut env, cli);
        let tasks = crate::store::open_task_store(&root).unwrap();
        let agents = crate::store::open_agent_store(&root).unwrap();
        let core = Application.test_core(&root, "owner");
        let service = core.service();
        let second = Task::new(format!("cas-{cli}-second"), "Next".into());
        tasks.add(&second).unwrap();
        for state in [
            TaskStatus::InProgress,
            TaskStatus::AwaitingMerge,
            TaskStatus::Closed,
            TaskStatus::Cancelled,
        ] {
            let mut first = first.clone();
            first.status = state;
            tasks.update(&first).unwrap();
            let request = serde_json::json!({
                "action":"update", "id":second.id, "assignee":worker.name,
            });
            assert!(service.task_request(request).await.is_err());
            assert!(tasks.get(&second.id).unwrap().assignee.is_none());
            let mut assigned = second.clone();
            assigned.assignee = Some(worker.name.clone());
            assert!(crate::task_assignment::enqueue(&root, &assigned).is_err());
            let worker_core = Application.test_core(&root, &worker.id);
            assert!(worker_core.start(&second.id).await.is_err());
            assert_eq!(tasks.get(&second.id).unwrap().status, TaskStatus::Open);
        }
        let mut fresh = worker.clone();
        fresh.id = format!("{cli}-fresh-session");
        fresh.name = format!("{cli}-fresh-worker");
        agents.register(&fresh).unwrap();
        let request = serde_json::json!({
            "action":"update", "id":second.id, "assignee":fresh.name,
        });
        service.task_request(request).await.unwrap();
        assert_eq!(
            tasks.get(&second.id).unwrap().assignee.as_deref(),
            Some(fresh.name.as_str())
        );
        // A Fixy Draft is held out of ready: a fresh worker is neither assigned
        // nor started on it until the hold lifts.
        let mut held = worker.clone();
        held.id = format!("{cli}-held-session");
        held.name = format!("{cli}-held-worker");
        agents.register(&held).unwrap();
        let mut draft = Task::new(format!("cas-{cli}-draft"), "Plan".into());
        draft.status = TaskStatus::Blocked;
        draft.labels.push(cas_store::FIXY_DRAFT_HOLD.into());
        tasks.add(&draft).unwrap();
        let assign = || serde_json::json!({
            "action":"update", "id":draft.id, "assignee":held.name,
        });
        assert!(service.task_request(assign()).await.is_err());
        assert!(tasks.get(&draft.id).unwrap().assignee.is_none());
        // Assigned before sync held it, the worker's start still refuses.
        draft.assignee = Some(held.name.clone());
        tasks.update(&draft).unwrap();
        let held_core = Application.test_core(&root, &held.id);
        assert!(held_core.start(&draft.id).await.is_err());
        assert_eq!(tasks.get(&draft.id).unwrap().status, TaskStatus::Blocked);
        draft.assignee = None;
        draft.labels.clear();
        tasks.update(&draft).unwrap();
        service.task_request(assign()).await.unwrap();
        assert_eq!(tasks.get(&draft.id).unwrap().assignee.as_deref(), Some(held.name.as_str()));
        for request in [
            serde_json::json!({"action":"update", "assignee":fresh.name, "task_ids":[first.id, second.id]}),
            serde_json::json!({"action":"spawn_workers", "task_ids":[first.id, second.id]}),
        ] {
            if request["action"] == "update" {
                assert!(service.task_request(request).await.is_err());
            } else {
                assert!(service.factory_request(request).await.is_err());
            }
        }
    }
}

#[tokio::test]
async fn a_close_during_a_checkpoint_never_parks_the_task_cas_669fc() {
    let mut env = TestEnvGuard::temp_home();
    let (root, worker, task) = fixture(&mut env, "claude");
    let agents = crate::store::open_agent_store(&root).unwrap();
    // The daemon's pass reads the worker's own transcript, found only once
    // Claude has written it under HOME's projects folder.
    let slug = crate::factory_context_reset::claude_project_slug(&worker.metadata["clone_path"]);
    let session = worker.cc_session_id.as_deref().unwrap_or(&worker.id);
    let written = env.home().join(".claude/projects").join(slug).join(format!("{session}.jsonl"));
    std::fs::create_dir_all(written.parent().unwrap()).unwrap();
    std::fs::write(&written, format!("{}\n", serde_json::json!({"type":"assistant", "message":{"usage":{
        "input_tokens":100, "cache_creation_input_tokens":100, "cache_read_input_tokens":UNKNOWN_WINDOW_LIMIT - 200}}}))).unwrap();
    let transcript = crate::mcp::tools::service::factory_ops::worker_transcript_path_for_agent(&root, &worker).unwrap();
    assert_eq!(transcript, written);
    assert!(!checkpoint_in_flight(&agents.get(&worker.id).unwrap()));
    // cas-f030: unrecorded, the next agent on the task would be asked at once,
    // so a checkpoint record that cannot be written asks nothing, and the
    // failure stays with this worker instead of ending the daemon's pass.
    let asked = || crate::store::open_prompt_queue_store(&root).unwrap()
        .peek_for_targets(&[&worker.name], Some("lifecycle-factory"), 100).unwrap();
    std::fs::write(root.join("worker-checkpoints"), "not a directory").unwrap();
    assert!(reconcile_context(&root, &worker, &task, Some(&transcript)).is_err());
    reconcile(&root, "lifecycle-factory").unwrap();
    assert!(!checkpoint_in_flight(&agents.get(&worker.id).unwrap()));
    assert!(asked().is_empty());
    std::fs::remove_file(root.join("worker-checkpoints")).unwrap();
    reconcile(&root, "lifecycle-factory").unwrap();
    assert!(checkpoint_in_flight(&agents.get(&worker.id).unwrap()));
    assert_eq!(asked().len(), 1);

    // The worker follows its checkpoint with a close.
    let core = Application.test_core(&root, &worker.id);
    let refused = core
        .close(serde_json::json!({"id": task.id, "reason": "partial"}))
        .await
        .unwrap();
    let text: String = refused
        .content
        .iter()
        .filter_map(|block| match block {
            rmcp::model::ContentBlock::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(refused.is_error, Some(true), "{text}");
    assert_eq!(crate::gates::codes_in(&text), ["G-181"], "{text}");
    let after = crate::store::open_task_store(&root).unwrap().get(&task.id).unwrap();
    assert_eq!(after.status, TaskStatus::InProgress);
    assert_eq!(after.assignee.as_deref(), Some(worker.name.as_str()));

    // Negative control: a checkpoint whose recycle never came stops holding the close.
    let mut lapsed = agents.get(&worker.id).unwrap();
    let requested = chrono::Utc::now() - chrono::Duration::minutes(CHECKPOINT_HOLD_MINUTES + 1);
    lapsed.metadata.insert(CHECKPOINT_REQUEST.into(), requested.to_rfc3339());
    assert!(!checkpoint_in_flight(&lapsed));
}

#[tokio::test]
async fn close_and_cancel_retire_workers_but_park_keeps_them_for_review_cas_22cf() {
    let mut env = TestEnvGuard::temp_home();
    for cli in ["claude", "codex"] {
        let (root, worker, mut task) = fixture(&mut env, cli);
        let tasks = crate::store::open_task_store(&root).unwrap();
        let core = Application.test_core(&root, "owner");
        let pending = Task::new(format!("cas-{cli}-tail"), "Legacy tail".into());
        tasks.add(&pending).unwrap();
        let queues =
            cas_store::worker_task_queue_store::SqliteWorkerTaskQueueStore::open(&root)
                .unwrap();
        let mut queue = queues.get("lifecycle-factory", &worker.name).unwrap();
        queue.current_task = Some(task.id.clone());
        queue.current_started = true;
        queue.pending.push(pending.id.clone());
        queues
            .save("lifecycle-factory", &worker.name, &mut queue)
            .unwrap();
        for status in [
            TaskStatus::InProgress,
            TaskStatus::AwaitingMerge,
            TaskStatus::Closed,
        ] {
            task.status = status;
            tasks.update(&task).unwrap();
            core.advance_queue_after_delivery(&task.id).await.unwrap();
            reconcile(&root, "lifecycle-factory").unwrap();
            let requests = crate::store::open_spawn_queue_store(&root)
                .unwrap()
                .peek(100)
                .unwrap();
            assert_eq!(requests.len(), usize::from(status == TaskStatus::Closed));
            if status == TaskStatus::AwaitingMerge {
                task.status = TaskStatus::Open;
                tasks.update(&task).unwrap();
                let prompt = Application.request_changes(
                    &root, &tasks.get(&task.id).unwrap(), "fix the finding", "keep the branch",
                )
                .unwrap();
                let prompts = crate::store::open_prompt_queue_store(&root).unwrap();
                let notices = prompts
                    .peek_for_targets(&[&worker.name], Some("lifecycle-factory"), 10)
                    .unwrap();
                assert!(notices.iter().any(|row| row.id == prompt));
                let worker_core = Application.test_core(&root, &worker.id);
                let start = || worker_core.start(&task.id);
                let _ = start().await;
                start().await.unwrap();
                assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::InProgress);
                task = tasks.get(&task.id).unwrap();
            }
            if let Some(request) = requests.first() {
                assert_eq!(request.action, cas_store::SpawnAction::Shutdown);
                assert_eq!(request.worker_names, vec![worker.name.clone()]);
                assert!(!request.force);
            }
            assert_eq!(tasks.get(&pending.id).unwrap().status, TaskStatus::Open);
        }
        let spawns = crate::store::open_spawn_queue_store(&root).unwrap();
        task.status = TaskStatus::InProgress;
        tasks.update(&task).unwrap();
        let service = core.service();
        service
            .task_request(serde_json::json!({
                "action":"cancel", "id":task.id, "reason":"Disposable task cancelled",
            }))
            .await
            .unwrap();
        assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::Cancelled);
        assert_eq!(
            spawns.peek(100).unwrap()[0].action,
            cas_store::SpawnAction::Shutdown
        );
        reconcile(&root, "lifecycle-factory").unwrap();
        assert_eq!(spawns.peek(100).unwrap().len(), 1);
    }
}

/// The idle director tick runs both polls every 2 s. Opening a task store
/// runs `init`, which checks every task for its revision row, so a tick
/// must reuse the process's initialized store rather than open one.
#[test]
fn idle_tick_polls_never_reinitialize_the_task_store() {
    let mut env = TestEnvGuard::temp_home();
    let (root, _worker, task) = fixture(&mut env, "codex");
    let tick = || {
        crate::qa_walk_progress::read(&root, Some("lifecycle-factory"), chrono::Utc::now()).unwrap();
        reconcile(&root, "lifecycle-factory").unwrap();
    };
    tick();
    let db = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    let revisions = || -> i64 {
        db.query_row(
            "SELECT COUNT(*) FROM task_mutation_revisions WHERE entity_id = ?1",
            [&task.id],
            |row| row.get(0),
        )
        .unwrap()
    };
    db.execute("DELETE FROM task_mutation_revisions WHERE entity_id = ?1", [&task.id]).unwrap();
    tick();
    assert_eq!(revisions(), 0, "a tick reopened the task store and re-ran init");
    crate::store::open_task_store_local(&root).unwrap();
    assert_eq!(revisions(), 1, "a fresh open's init restores the revision row");
}

#[test]
fn latest_call_requests_checkpoint_then_recycles_same_task_cas_8d7a() {
    let mut env = TestEnvGuard::temp_home();
    for cli in ["claude", "codex"] {
        let (root, worker, task) = fixture(&mut env, cli);
        let project = root.parent().unwrap();
        for args in [
            vec!["init", "-q"],
            vec![
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.test",
                "commit",
                "--allow-empty",
                "-qm",
                "seed",
            ],
        ] {
            assert!(
                crate::bounded_process::Command::new("git")
                    .current_dir(project)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        std::fs::write(project.join(".git/info/exclude"), ".cas/\nartifacts/\n").unwrap();
        let transcript = root.join("usage.jsonl");
        let prompts = crate::store::open_prompt_queue_store(&root).unwrap();
        let spawns = crate::store::open_spawn_queue_store(&root).unwrap();
        for input in [199_999, 200_000, 200_000] {
            let row = if cli == "codex" {
                serde_json::json!({"type":"event_msg", "payload":{"type":"token_count", "info":{
                "total_token_usage":{"input_tokens":9000000}, "last_token_usage":{"input_tokens":input}}}})
            } else {
                serde_json::json!({"type":"assistant", "message":{"usage":{
                "input_tokens":100, "cache_creation_input_tokens":100, "cache_read_input_tokens":input - 200}}})
            };
            std::fs::write(&transcript, format!("{row}\n")).unwrap();
            let current = crate::store::open_agent_store(&root)
                .unwrap()
                .get(&worker.id)
                .unwrap();
            reconcile_context(&root, &current, &task, Some(&transcript)).unwrap();
            let rows = prompts
                .peek_for_targets(&[&worker.name], Some("lifecycle-factory"), 100)
                .unwrap();
            assert_eq!(rows.len(), usize::from(input >= 200_000));
            if let Some(row) = rows.first() {
                assert!(row.urgent);
            }
            assert!(spawns.peek(100).unwrap().is_empty());
        }
        let config = crate::config::Config::load(&root).unwrap();
        let artifacts = crate::config::resolved_factory_artifacts_root(
            config.factory().artifacts_root.as_deref(),
        );
        let handoff = crate::config::factory_task_artifact_dirs(&root, &artifacts, &task.id)[0]
            .join("HANDOFF.md");
        std::fs::create_dir_all(handoff.parent().unwrap()).unwrap();
        std::fs::write(&handoff, "Checkpoint saved; resume the same task.").unwrap();
        std::fs::write(project.join("unfinished.rs"), "work").unwrap();
        reconcile_context(&root, &worker, &task, Some(&transcript)).unwrap();
        assert!(spawns.peek(100).unwrap().is_empty());
        std::fs::remove_file(project.join("unfinished.rs")).unwrap();
        reconcile_context(&root, &worker, &task, Some(&transcript)).unwrap();
        reconcile_context(&root, &worker, &task, Some(&transcript)).unwrap();
        let requests = spawns.peek(100).unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].action, cas_store::SpawnAction::Recycle);
        assert_eq!(requests[0].worker_names, vec![worker.name.clone()]);
        assert_eq!(
            crate::store::open_task_store(&root)
                .unwrap()
                .get(&task.id)
                .unwrap()
                .assignee,
            Some(worker.name.clone())
        );
        let recipe: cas_mux::WorkerSpec =
            serde_json::from_str(requests[0].worker_spec.as_deref().unwrap()).unwrap();
        assert_eq!(
            recipe.cli,
            if cli == "codex" {
                cas_mux::SupervisorCli::Codex
            } else {
                cas_mux::SupervisorCli::Claude
            }
        );
        assert!(handoff.is_file());
    }
}

/// cas-f030: a fixed 200,000-token limit checkpointed 1M-window workers at
/// 20%, and each restart crossed it again within the hour (23 nudges on one task).
#[test]
fn a_restart_near_the_limit_is_not_checkpointed_again_until_its_context_grows_cas_f030() {
    let mut env = TestEnvGuard::temp_home();
    let (root, mut worker, task) = fixture(&mut env, "claude");
    // 0% would checkpoint every restart on its first measurement; it reads as the default 80%.
    let config = root.join("config.toml");
    let text = std::fs::read_to_string(&config).unwrap()
        .replacen("[factory]\n", "[factory]\ncontext_recycle_threshold_percent = 0\n", 1);
    std::fs::write(&config, text).unwrap();
    let transcript = root.join("usage.jsonl");
    let name = worker.name.clone();
    let usage = |input: u64| std::fs::write(&transcript, format!("{}\n", serde_json::json!({"type":"assistant", "message":{"usage":{
        "input_tokens":100, "cache_creation_input_tokens":100, "cache_read_input_tokens":input - 200}}}))).unwrap();
    let measure = |agent: &Agent, input: u64| {
        usage(input);
        reconcile_context(&root, agent, &task, Some(&transcript)).unwrap();
        crate::store::open_prompt_queue_store(&root).unwrap()
            .peek_for_targets(&[&name], Some("lifecycle-factory"), 100).unwrap()
    };
    // A confirmed clear keeps the agent ID and moves the Claude session, whose
    // statusline reports the 1M model window. Claude compacts in the 400,000
    // its launch pins, so the limit stops at 80% of that (cas-36ded6aa).
    worker.cc_session_id = Some("claude-session-cleared".into());
    crate::store::open_agent_store(&root).unwrap().update(&worker).unwrap();
    crate::supervisor_auto_clear::record_harness_window(&root, "claude-session-cleared", 1_000_000);
    assert!(measure(&worker, 319_999).is_empty());
    let rows = measure(&worker, 320_000);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].origin, Some(cas_store::QueueOrigin::Daemon));
    assert!(rows[0].prompt.contains("(worker limit 320000; 80% of the 400000-token window Claude compacts in)"), "{}", rows[0].prompt);
    // The worker's MCP notice reads the same decision.
    let notice = |agent: &Agent| crate::mcp::tools::service::factory_ops::worker_context_notice(
        &root, agent, Some(&transcript));
    let told = notice(&worker).unwrap();
    assert!(told.contains("Checkpoint limit 320000 input tokens"), "{told}");

    // The restart on the same task starts with 200,000 tokens of context,
    // before its harness has reported a window.
    let mut restarted = Agent::new_with_role("claude-session-2".into(), worker.name.clone(), AgentRole::Worker);
    restarted.factory_session = worker.factory_session.clone();
    restarted.metadata = worker.metadata.clone();
    crate::store::open_agent_store(&root).unwrap().register(&restarted).unwrap();
    let told = |agent: &Agent| notice(agent).is_some_and(|text| text.contains("Checkpoint limit"));
    // Until the daemon measures the restart, its notice never says checkpoint,
    // even over a record that cannot be read.
    usage(200_000);
    assert!(!told(&restarted));
    std::fs::write(root.join("worker-checkpoints/lifecycle-factory").join(format!("{}.json", task.id)), "").unwrap();
    assert!(!told(&restarted));
    assert_eq!(measure(&restarted, 200_000).len(), 1, "the restart's baseline is recorded, not nudged");
    // The window arrives after the baseline: the threshold is 200,000 plus half
    // of 320,000, not the 300,000 the 200,000 fallback gave.
    crate::supervisor_auto_clear::record_harness_window(&root, &restarted.id, 1_000_000);
    for input in [320_000, 359_999] {
        assert_eq!(measure(&restarted, input).len(), 1, "{input}: within the margin over its restart");
        assert!(!told(&restarted), "{input}");
    }
    assert_eq!(measure(&restarted, 360_000).len(), 2, "grown by half the limit: checkpoint again");
    let told = notice(&restarted).unwrap();
    assert!(told.contains("Checkpoint limit 360000 input tokens"), "{told}");
}

#[test]
fn a_pending_close_or_live_detached_run_holds_the_checkpoint_recycle_cas_4e18() {
    let mut env = TestEnvGuard::temp_home();
    let (root, worker, task) = fixture(&mut env, "claude");
    let project = root.parent().unwrap();
    for args in [
        vec!["init", "-q"],
        vec!["-c", "user.name=Test", "-c", "user.email=test@example.test",
             "commit", "--allow-empty", "-qm", "seed"],
    ] {
        assert!(crate::bounded_process::Command::new("git").current_dir(project).args(args).status().unwrap().success());
    }
    std::fs::write(project.join(".git/info/exclude"), ".cas/\nartifacts/\n").unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    let mut owner = agents.get(&worker.id).unwrap();
    owner.machine_id = Some(Agent::get_or_generate_machine_id());
    agents.update(&owner).unwrap();
    let transcript = root.join("usage.jsonl");
    std::fs::write(&transcript, format!("{}\n", serde_json::json!({"type":"assistant", "message":{"usage":{
        "input_tokens":100, "cache_creation_input_tokens":100, "cache_read_input_tokens":UNKNOWN_WINDOW_LIMIT - 200}}}))).unwrap();
    reconcile_context(&root, &worker, &task, Some(&transcript)).unwrap();
    let config = crate::config::Config::load(&root).unwrap();
    let artifacts = crate::config::resolved_factory_artifacts_root(config.factory().artifacts_root.as_deref());
    let handoff = crate::config::factory_task_artifact_dirs(&root, &artifacts, &task.id)[0].join("HANDOFF.md");
    std::fs::create_dir_all(handoff.parent().unwrap()).unwrap();
    std::fs::write(&handoff, "Checkpoint saved; resume the same task.").unwrap();
    // The request time has nanoseconds; a file mtime can be a clock tick
    // behind it, so a handoff written right after the request reads stale.
    std::fs::File::options().write(true).open(&handoff).unwrap()
        .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(60)).unwrap();

    // cas-8a12: the worker's close holds its lock shared until CLOSE_OUTCOME.
    let close = Application.shutdown_guards(&root, &worker.id).unwrap();
    fs2::FileExt::lock_shared(&close[0]).unwrap();
    let spawns = crate::store::open_spawn_queue_store(&root).unwrap();
    for _ in 0..3 {
        reconcile_context(&root, &worker, &task, Some(&transcript)).unwrap();
        assert!(spawns.peek(100).unwrap().is_empty(), "no recycle while the close is pending");
    }
    let run = crate::factory_worker_runs::attend(&root, project, None, std::process::id(), chrono::Utc::now())
        .unwrap().expect("the run belongs to the worker");
    drop(close);
    for _ in 0..3 {
        reconcile_context(&root, &worker, &task, Some(&transcript)).unwrap();
        assert!(spawns.peek(100).unwrap().is_empty(), "no recycle while the run owns the build");
    }
    crate::factory_worker_runs::finish(&root, &run, 0, chrono::Utc::now()).unwrap();
    // cas-f030: a window reported after the request raises the limit past this
    // context; the requested checkpoint still ends in its restart.
    crate::supervisor_auto_clear::record_harness_window(&root, &worker.id, 1_000_000);
    for _ in 0..3 {
        reconcile_context(&root, &agents.get(&worker.id).unwrap(), &task, Some(&transcript)).unwrap();
    }
    let requests = spawns.peek(100).unwrap();
    assert_eq!(requests.len(), 1, "one recycle once the run has exited");
    assert_eq!(requests[0].action, cas_store::SpawnAction::Recycle);
}
