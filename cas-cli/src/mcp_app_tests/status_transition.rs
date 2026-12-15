//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/update/status_transition_tests.rs` that need the `cas` application.

use crate::mcp::CasCore;
use crate::mcp::tools::core::task::lifecycle::close_ops::{
    epic_branch_status::EpicCloseGateOutcome, run_epic_close_merge_gate,
};
use crate::mcp::tools::types::{TaskCloseRequest, TaskReopenRequest, TaskUpdateRequest};
use cas_types::{Agent, AgentRole, Priority, Task, TaskStatus, TaskType};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::ErrorCode;
use tempfile::TempDir;

fn git(repo: &std::path::Path, args: &[&str]) -> String {
    let out = crate::bounded_process::Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}


#[tokio::test]
async fn finding_priority_stays_derived_and_the_reply_says_why_gh1636() {
    let temp = TempDir::new().unwrap();
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    let tasks = core.open_task_store().unwrap();
    tasks.init().unwrap();
    let agents = core.open_agent_store().unwrap();
    agents.init().unwrap();
    let sup = Agent::new_with_role("sup-id".into(), "sup".into(), AgentRole::Supervisor);
    agents.register(&sup).unwrap();
    core.set_agent_id_for_testing(sup.id);

    let mut task = Task::new("cas-finding-p".into(), "finding".into());
    task.priority = Priority(2);
    task.notes = "Repro: task update priority=1 keeps P2 while saving design".into();
    task.labels = vec!["from-finding".into(), "severity:broken".into(), "reach:secondary".into()];
    tasks.add(&task).unwrap();

    // GH #1781: mismatched priority rejects the whole mixed-field update.
    for requested in [1, 0] {
        let request: TaskUpdateRequest = serde_json::from_value(serde_json::json!({
            "id": task.id, "priority": requested, "labels": "incident", "design": "x",
        })).unwrap();
        let error = core.cas_task_update(Parameters(request)).await.expect_err("derived priority must refuse an override");
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
        let data = error.data.unwrap();
        assert_eq!(data["rule_id"], "finding_priority_derived");
        assert_eq!(data["requested_priority"], requested);
        assert_eq!(data["derived_priority"], 2);
        assert_eq!(data["applied_fields"], serde_json::json!([]));
        for axis in ["severity:broken", "reach:secondary"] {
            assert!(data["labels"].as_array().unwrap().contains(&serde_json::json!(axis)));
        }
        let stored = tasks.get(&task.id).unwrap();
        assert_eq!(stored.priority, task.priority);
        assert_eq!(stored.labels, task.labels);
        assert_eq!(stored.design, task.design);
        assert_eq!(stored.updated_at, task.updated_at);
    }
    // Retry without the conflicting field, then accept an agreeing value.
    for priority in [None, Some(2)] {
        let request: TaskUpdateRequest = serde_json::from_value(serde_json::json!({
            "id": task.id, "priority": priority, "labels": "incident", "design": "x",
        })).unwrap();
        let result = core.cas_task_update(Parameters(request)).await.unwrap();
        assert_eq!(result.structured_content.unwrap()["priority"], 2);
    }
    let stored = tasks.get(&task.id).unwrap();
    assert_eq!(stored.priority, Priority(2));
    assert!(stored.labels.iter().any(|l| l == "incident"));
    assert_eq!(stored.design, "x");
    let observations = || -> i64 {
        let db = rusqlite::Connection::open(temp.path().join("cas.db")).unwrap();
        if !db.table_exists(None, "efficiency_observations").unwrap() {
            return 0;
        }
        db.query_row(
            "SELECT count(*) FROM efficiency_observations WHERE kind='finding_judged_theoretical'
                 AND json_extract(payload,'$.task_id')=?1",
            [&task.id], |row| row.get(0),
        ).unwrap()
    };
    assert_eq!(observations(), 0);
    let theoretical: TaskUpdateRequest = serde_json::from_value(serde_json::json!({
        "id": task.id, "labels": "reach:theoretical",
    })).unwrap();
    core.cas_task_update(Parameters(theoretical)).await.unwrap();
    assert!(tasks.get(&task.id).unwrap().labels.iter().any(|label| label == "reach:theoretical"));
    assert_eq!(observations(), 1);
}

#[tokio::test]
async fn worker_cannot_raise_priority_of_own_in_progress_task() {
    let temp = TempDir::new().unwrap();
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    let tasks = core.open_task_store().unwrap();
    tasks.init().unwrap();
    let agents = core.open_agent_store().unwrap();
    agents.init().unwrap();

    let mut worker = Agent::new_with_role(
        "priority-worker-id".into(),
        "priority-worker".into(),
        AgentRole::Worker,
    );
    worker.factory_session = Some("priority-session".into());
    agents.register(&worker).unwrap();
    let mut task = Task::new("cas-priority-worker".into(), "worker task".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some(worker.name.clone());
    task.priority = Priority::MEDIUM;
    tasks.add(&task).unwrap();
    agents
        .try_claim(&task.id, &worker.id, 3600, Some("working"))
        .unwrap();
    core.set_agent_id_for_testing(worker.id);

    let request: TaskUpdateRequest = serde_json::from_value(serde_json::json!({
        "id": task.id,
        "priority": 0,
    }))
    .unwrap();
    let error = core
        .cas_task_update(Parameters(request))
        .await
        .expect_err("a worker must not promote its active task");

    assert_eq!(tasks.get(&task.id).unwrap().priority, Priority::MEDIUM);

    // Taking the real update path back to Open must not unlock a P0
    // promotion before the worker starts its task again.
    let reopen: TaskUpdateRequest = serde_json::from_value(serde_json::json!({
        "id": task.id, "status": "open",
    }))
    .unwrap();
    core.cas_task_update(Parameters(reopen)).await.unwrap();
    assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::Open);
    let promotion: TaskUpdateRequest = serde_json::from_value(serde_json::json!({
        "id": task.id, "priority": 0,
    }))
    .unwrap();
    let result = core.cas_task_update(Parameters(promotion)).await;
    assert!(result.is_err(), "reopen -> P0 must be refused: {result:?}");
    assert_eq!(tasks.get(&task.id).unwrap().priority, Priority::MEDIUM);
}

#[tokio::test]
async fn worker_cannot_promote_priority_when_starting_or_blocked() {
    let temp = TempDir::new().unwrap();
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    let tasks = core.open_task_store().unwrap();
    tasks.init().unwrap();
    let agents = core.open_agent_store().unwrap();
    agents.init().unwrap();
    let mut worker = Agent::new_with_role(
        "priority-transition-worker-id".into(),
        "priority-transition-worker".into(),
        AgentRole::Worker,
    );
    worker.factory_session = Some("priority-transition-session".into());
    agents.register(&worker).unwrap();
    core.set_agent_id_for_testing(worker.id);

    let mut starting = Task::new("cas-priority-starting".into(), "starting task".into());
    starting.assignee = Some("priority-transition-worker".into());
    starting.priority = Priority::MEDIUM;
    tasks.add(&starting).unwrap();
    let start_request: TaskUpdateRequest = serde_json::from_value(serde_json::json!({
        "id": starting.id,
        "status": "in_progress",
        "priority": 0,
    }))
    .unwrap();
    let start_error = core
        .cas_task_update(Parameters(start_request))
        .await
        .expect_err("a worker cannot combine task start with a priority promotion");

    let unchanged = tasks.get(&starting.id).unwrap();
    assert_eq!(unchanged.status, TaskStatus::Open);
    assert_eq!(unchanged.priority, Priority::MEDIUM);

    let mut blocked = Task::new("cas-priority-blocked".into(), "blocked task".into());
    blocked.status = TaskStatus::Blocked;
    blocked.assignee = Some("priority-transition-worker".into());
    blocked.priority = Priority::MEDIUM;
    tasks.add(&blocked).unwrap();
    let blocked_request: TaskUpdateRequest = serde_json::from_value(serde_json::json!({
        "id": blocked.id,
        "priority": 0,
    }))
    .unwrap();
    let blocked_error = core
        .cas_task_update(Parameters(blocked_request))
        .await
        .expect_err("a worker cannot promote priority while its task is blocked");

    let unchanged = tasks.get(&blocked.id).unwrap();
    assert_eq!(unchanged.status, TaskStatus::Blocked);
    assert_eq!(unchanged.priority, Priority::MEDIUM);

    // Cover every other non-terminal state without a combined status
    // update; those states were previously outside the priority guard.
    let mut failures = Vec::new();
    for status in [TaskStatus::Open, TaskStatus::AwaitingMerge] {
        let mut task = Task::new(format!("cas-priority-{status}"), "parked task".into());
        task.status = status;
        task.assignee = Some("priority-transition-worker".into());
        task.priority = Priority::MEDIUM;
        tasks.add(&task).unwrap();
        let request = serde_json::from_value(serde_json::json!({
            "id": task.id, "priority": 0, "title": "must not change",
        })).unwrap();
        let result = core.cas_task_update(Parameters(request)).await;
        let stored = tasks.get(&task.id).unwrap();
        if result.is_ok() || stored.priority != Priority::MEDIUM || stored.title != task.title {
            failures.push(format!("{status}: result={result:?}, priority={}, title={}", stored.priority.0, stored.title));
        }
    }
    assert!(failures.is_empty(), "non-terminal priority bypass: {}", failures.join("; "));
}

#[tokio::test]
async fn unregistered_priority_reopen_refusal_names_priority_and_preserves_task() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = TempDir::new().unwrap();
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    let tasks = core.open_task_store().unwrap();
    tasks.init().unwrap();
    core.open_agent_store().unwrap().init().unwrap();

    let mut failures = Vec::new();
    for (status, status_name, refusal) in [
        (
            TaskStatus::Blocked,
            "blocked",
            "TASK PRIORITY UPDATE REJECTED",
        ),
        (
            TaskStatus::Closed,
            "closed",
            "TASK UPDATE REJECTED: terminal task",
        ),
    ] {
        let mut task = Task::new(
            format!("cas-priority-reopen-{status_name}"),
            "reopen with priority".into(),
        );
        task.status = status;
        task.priority = Priority::MEDIUM;
        tasks.add(&task).unwrap();

        let request = serde_json::from_value(serde_json::json!({
            "id": task.id,
            "status": "open",
            "priority": 0,
        }))
        .unwrap();
        let result = core.cas_task_update(Parameters(request)).await;
        let stored = tasks.get(&task.id).unwrap();
        match result {
            Err(error)
                if error.message.contains(refusal)
                    && stored.status == status
                    && stored.priority == Priority::MEDIUM => {}
            Err(error) => failures.push(format!("{status_name}: {}", error.message)),
            Ok(response) => failures.push(format!(
                "{status_name}: unexpectedly accepted {response:?}"
            )),
        }
    }
    assert!(
        failures.is_empty(),
        "priority reopen refusals: {}",
        failures.join("; ")
    );
}

#[tokio::test]
async fn priority_update_refuses_unreadable_agent_store_before_mutating_task() {
    let temp = TempDir::new().unwrap();
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    let tasks = core.open_task_store().unwrap();
    tasks.init().unwrap();
    let agents = core.open_agent_store().unwrap();
    agents.init().unwrap();
    let worker = Agent::new_with_role(
        "unreadable-priority-worker".into(), "unreadable-worker".into(), AgentRole::Worker,
    );
    agents.register(&worker).unwrap();
    core.set_agent_id_for_testing(worker.id.clone());
    let mut task = Task::new("cas-priority-unreadable".into(), "original title".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some(worker.name);
    task.priority = Priority::MEDIUM;
    tasks.add(&task).unwrap();

    // A real SQLite read failure at the existing cached store boundary,
    // while the task store remains usable. No mock authority can grant it.
    rusqlite::Connection::open(temp.path().join("cas.db")).unwrap()
        .execute("ALTER TABLE agents RENAME TO unavailable_agents", []).unwrap();
    assert!(agents.get(&worker.id).is_err());
    let request = serde_json::from_value(serde_json::json!({
        "id": task.id, "priority": 0, "title": "must not change",
    })).unwrap();
    let result = core.cas_task_update(Parameters(request)).await;
    let stored = tasks.get(&task.id).unwrap();
    assert!(result.is_err(), "unreadable authority must refuse: {result:?}");
    assert_eq!(stored.priority, Priority::MEDIUM, "refusal must precede task writes");
    assert_eq!(stored.title, task.title);

    // Notes do not acquire priority authority just because a client sends
    // its current priority too. Compare the persisted, normalized value;
    // an out-of-range input still writes BACKLOG, not a new priority.
    for (priority, requested) in [
        (Priority::MEDIUM, None),
        (Priority::MEDIUM, Some(2_u8)),
        (Priority::BACKLOG, Some(u8::MAX)),
    ] {
        let mut current = tasks.get(&task.id).unwrap();
        current.priority = priority;
        tasks.update(&current).unwrap();
        let note = format!("progress with unchanged priority {requested:?}");
        let request = serde_json::from_value(serde_json::json!({
            "id": task.id, "priority": requested, "notes": note,
        }))
        .unwrap();
        core.cas_task_update(Parameters(request))
            .await
            .expect("an unchanged priority must not require readable authority");
        let stored = tasks.get(&task.id).unwrap();
        assert_eq!(stored.priority, priority);
        assert_eq!(stored.title, task.title);
        assert!(stored.notes.contains(&note));
    }
}

#[tokio::test]
async fn supervisor_can_change_priority_of_in_progress_task() {
    let temp = TempDir::new().unwrap();
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    let tasks = core.open_task_store().unwrap();
    tasks.init().unwrap();
    let agents = core.open_agent_store().unwrap();
    agents.init().unwrap();

    let worker = Agent::new_with_role(
        "priority-managed-worker-id".into(),
        "priority-managed-worker".into(),
        AgentRole::Worker,
    );
    agents.register(&worker).unwrap();
    let supervisor = Agent::new_with_role(
        "priority-supervisor-id".into(),
        "priority-supervisor".into(),
        AgentRole::Supervisor,
    );
    agents.register(&supervisor).unwrap();
    let mut task = Task::new("cas-priority-managed".into(), "managed task".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some(worker.name.clone());
    task.priority = Priority::MEDIUM;
    tasks.add(&task).unwrap();
    agents
        .try_claim(&task.id, &worker.id, 3600, Some("working"))
        .unwrap();
    core.set_agent_id_for_testing(supervisor.id);

    let request: TaskUpdateRequest = serde_json::from_value(serde_json::json!({
        "id": task.id,
        "priority": 0,
    }))
    .unwrap();
    core.cas_task_update(Parameters(request))
        .await
        .expect("a live supervisor can reprioritize active work");
    assert_eq!(tasks.get(&task.id).unwrap().priority, Priority::CRITICAL);
}

#[tokio::test]
async fn task_update_rejects_terminal_status_changes_and_reopen_clears_factory_branch_anchor() {
    use futures::FutureExt;

    let _ambient = crate::test_env_guard::AmbientEnvRestore::set("CAS_AGENT_ROLE", "worker");
    for unwind in [false, true] {
        let result = std::panic::AssertUnwindSafe(task_update_reopen_fixture(unwind))
            .catch_unwind()
            .await;
        assert_eq!(result.is_err(), unwind);
        let _lock = crate::test_env_guard::test_env_lock();
        assert_eq!(
            std::env::var("CAS_AGENT_ROLE").as_deref(),
            Ok("worker"),
            "the actual update/reopen fixture must restore its caller's role (unwind={unwind})"
        );
    }
}

async fn task_update_reopen_fixture(unwind: bool) {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = TempDir::new().unwrap();
    let repo = temp.path();
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["config", "user.email", "cas@example.com"]);
    git(repo, &["config", "user.name", "Cassy Test"]);
    std::fs::write(repo.join("base.rs"), "// base\n").unwrap();
    git(repo, &["add", "base.rs"]);
    git(repo, &["commit", "-q", "-m", "base"]);
    git(repo, &["checkout", "-q", "-b", "factory/worker"]);
    std::fs::write(repo.join("first.rs"), "// first close cycle\n").unwrap();
    git(repo, &["add", "first.rs"]);
    git(repo, &["commit", "-q", "-m", "first close cycle"]);
    let already_merged_anchor = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-q", "main"]);
    git(repo, &["merge", "-q", "--no-ff", "factory/worker"]);

    let cas_dir = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    env.set("CAS_ROOT", &cas_dir);
    assert_eq!(crate::store::find_cas_root_from(repo).unwrap(), cas_dir);
    let core = CasCore::with_daemon(cas_dir, None, None);
    let store = core.open_task_store().unwrap();
    store.init().unwrap();
    let agent_store = core.open_agent_store().unwrap();
    agent_store.init().unwrap();
    agent_store
        .register(&Agent::new("supervisor-agent".into(), "supervisor".into()))
        .unwrap();
    core.set_agent_id_for_testing("supervisor-agent".into());

    let mut task = Task::new("cas-anchor".into(), "Anchored closed task".into());
    task.status = TaskStatus::Closed;
    task.terminal_outcome = Some(cas_types::TaskTerminalOutcome::Delivered);
    task.assignee = Some("worker".into());
    task.deliverables.factory_branch_anchor = Some(already_merged_anchor);
    task.deliverables.parked_branch = Some("factory/worker".into());
    store.add(&task).unwrap();

    for status in ["in_progress", "blocked"] {
        let req: TaskUpdateRequest = serde_json::from_value(serde_json::json!({
            "id": task.id,
            "status": status
        }))
        .unwrap();
        let error = core
            .cas_task_update(Parameters(req))
            .await
            .expect_err("generic update must not silently reopen a terminal task");

        assert_eq!(store.get("cas-anchor").unwrap().status, TaskStatus::Closed);
    }

    // The attributed supervisor-only reopen path remains the sanctioned
    // way to start a fresh close cycle.
    env.set("CAS_AGENT_ROLE", "supervisor");
    core.cas_task_reopen(Parameters(TaskReopenRequest {
        id: "cas-anchor".into(),
        reason: Some("delivery needs a fresh review cycle".into()),
    }))
    .await
    .unwrap();
    if unwind {
        panic!("exercise fixture restoration after the real reopen");
    }

    let updated = store.get("cas-anchor").unwrap();
    assert_eq!(updated.status, TaskStatus::Open);
    assert!(
        updated
            .notes
            .contains("actor=supervisor (supervisor-agent)")
    );
    assert!(
        updated
            .notes
            .contains("reason=delivery needs a fresh review cycle")
    );
    assert!(
        updated.deliverables.factory_branch_anchor.is_none(),
        "a Closed -> non-Closed transition must invalidate the prior close cycle's anchor"
    );
    assert_eq!(
        updated.terminal_outcome, None,
        "active work must not retain the prior terminal disposition"
    );

    git(repo, &["checkout", "-q", "factory/worker"]);
    std::fs::write(repo.join("rework.rs"), "// new unmerged work\n").unwrap();
    git(repo, &["add", "rework.rs"]);
    git(repo, &["commit", "-q", "-m", "new unmerged rework"]);

    let mut epic = Task::new("cas-epic".into(), "Parent epic".into());
    epic.task_type = TaskType::Epic;
    let close_req: TaskCloseRequest = serde_json::from_value(serde_json::json!({
        "id": epic.id
    }))
    .unwrap();
    let gate = run_epic_close_merge_gate(&epic, &close_req, "main", repo, &[updated]);
    assert!(
        matches!(gate, EpicCloseGateOutcome::Reject(_)),
        "after status-update rework, the epic gate must inspect the live branch and block; \
             got {gate:?}"
    );
}
