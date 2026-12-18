//! Hidden PR-replay evaluation test for cas-f15fd (Pilot T06).
//!
//! Linked against `-p cas` via `explicit_manifest_target` so `cas`'s load-time
//! `McpHost` and `WorkflowHost` are installed cleanly across both `2923eb7d35`
//! and fixes that remove or retain `DaemonMcpHooks::check_suite_passed`.
//! Exercises all three invariants strictly through public APIs without depending
//! on newly-invented helper method names or SQL structure.

use std::collections::HashMap;

use cas::factory_delivery_wake::{arm_event, owner};
use cas::store::{
    init_cas_dir, open_agent_store, open_prompt_queue_store, open_reminder_store,
    open_task_store_local,
};
use cas::types::{Agent, AgentRole, AgentStatus, Task, TaskStatus};
use cas::ui::factory::daemon::runtime::ci_watch::{
    self, CiCompleted, CiRun, CiTransport, CiWatchError, DeliveryPullRequest,
    MergeQueuePullRequest, ci_completed_runs,
};
use cas::ui::factory::daemon::runtime::queue_and_events::{
    ReminderTriggerContext, fire_reminder, reminder_matches_factory_session,
};
use cas_store::{AgentStore, PromptQueueStore, Reminder, ReminderStore, ReminderTriggerType, TaskStore};

fn pending_ci_candidates(
    reminders: &dyn ReminderStore,
    session: &str,
) -> Vec<(Reminder, CiCompleted)> {
    reminders
        .get_event_reminders("ci_completed")
        .expect("get ci_completed event reminders")
        .into_iter()
        .filter(|row| {
            reminder_matches_factory_session(row.session_id.as_deref(), row.cross_session, session)
        })
        .filter_map(|row| {
            let filter = row.trigger_filter.as_ref()?;
            let condition = ci_watch::parse_ci_completed(filter).ok()?;
            Some((row, condition))
        })
        .collect()
}

struct MockCiTransport {
    runs: Vec<CiRun>,
    checks: Option<Vec<serde_json::Value>>,
}

impl CiTransport for MockCiTransport {
    fn completed_runs(&self) -> Result<Vec<CiRun>, CiWatchError> {
        Ok(self.runs.clone())
    }
    fn failing_job(&self, _run_id: u64) -> Result<Option<String>, CiWatchError> {
        Ok(None)
    }
    fn failed_log(&self, _run_id: u64) -> Result<Option<String>, CiWatchError> {
        Ok(None)
    }
    fn merge_queue_pull_requests(&self) -> Result<Vec<MergeQueuePullRequest>, CiWatchError> {
        Ok(Vec::new())
    }
    fn delivery_pull_requests(&self, _branch: &str) -> Result<Vec<DeliveryPullRequest>, CiWatchError> {
        Ok(Vec::new())
    }
    fn runs_for_sha(&self, sha: &str) -> Result<Vec<CiRun>, CiWatchError> {
        Ok(self
            .runs
            .iter()
            .filter(|run| run.head_sha == sha)
            .cloned()
            .collect())
    }
    fn check_runs_for_sha(&self, _sha: &str) -> Result<Option<Vec<serde_json::Value>>, CiWatchError> {
        Ok(self.checks.clone())
    }
}

fn make_ci_run(
    id: u64,
    attempt: u64,
    workflow_id: Option<u64>,
    name: &str,
    sha: &str,
    conclusion: &str,
    check_suite_id: Option<u64>,
) -> CiRun {
    serde_json::from_value(serde_json::json!({
        "id": id,
        "run_attempt": attempt,
        "workflow_id": workflow_id,
        "name": name,
        "head_branch": "factory/worker-1",
        "head_sha": sha,
        "html_url": format!("https://github.test/runs/{id}"),
        "status": "completed",
        "conclusion": conclusion,
        "event": "push",
        "check_suite_id": check_suite_id,
    }))
    .expect("deserialize CiRun")
}

#[test]
fn ci_completed_deduplicates_id_and_name_aliases_while_preserving_distinct_scopes_and_reruns() {
    let temp = tempfile::tempdir().expect("tempdir");
    let cas_root = init_cas_dir(temp.path()).expect("init cas dir");
    let reminders = open_reminder_store(&cas_root).expect("open reminders");
    let prompts = open_prompt_queue_store(&cas_root).expect("open prompt queue");

    let sha = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";
    let session = "factory-t06-dedupe";
    let agents = HashMap::from([
        ("sup".to_string(), "supervisor".to_string()),
        ("peer".to_string(), "peer-supervisor".to_string()),
    ]);

    // Manual subscription resolves workflow to numeric ID "19"; automatic watch uses name "CI".
    reminders
        .create_with_scope(
            "sup",
            Some("sup"),
            "manual numeric selector",
            ReminderTriggerType::Event,
            None,
            Some("ci_completed"),
            Some(&serde_json::json!({"sha": sha, "workflow": "19"})),
            0,
            Some(session),
            None,
            true,
            None,
        )
        .expect("create manual numeric reminder");
    reminders
        .create_with_scope(
            "sup",
            Some("sup"),
            "automatic name selector",
            ReminderTriggerType::Event,
            None,
            Some("ci_completed"),
            Some(&serde_json::json!({"sha": sha, "workflow": "CI"})),
            0,
            Some(session),
            None,
            true,
            None,
        )
        .expect("create auto name reminder");
    // Independent subscriber on same workflow + SHA must still wake.
    reminders
        .create_with_scope(
            "sup",
            Some("peer"),
            "peer subscriber",
            ReminderTriggerType::Event,
            None,
            Some("ci_completed"),
            Some(&serde_json::json!({"sha": sha, "workflow": "CI"})),
            0,
            Some(session),
            None,
            true,
            None,
        )
        .expect("create peer reminder");
    // Wildcard (all-workflows) subscription for same subscriber stays independent of explicit workflow.
    reminders
        .create_with_scope(
            "sup",
            Some("sup"),
            "wildcard all workflows",
            ReminderTriggerType::Event,
            None,
            Some("ci_completed"),
            Some(&serde_json::json!({"sha": sha})),
            0,
            Some(session),
            None,
            true,
            None,
        )
        .expect("create wildcard reminder");

    let transport = MockCiTransport {
        runs: vec![make_ci_run(5001, 1, Some(19), "CI", sha, "success", None)],
        checks: None,
    };

    let candidates = pending_ci_candidates(reminders.as_ref(), session);
    assert_eq!(candidates.len(), 4);
    let wakes = ci_watch::collect_ci_wakes(&transport, &candidates);
    assert_eq!(wakes.len(), 4);

    for wake in &wakes {
        fire_reminder(
            &wake.reminder,
            &reminders,
            &None,
            &Some(prompts.clone()),
            session,
            "supervisor",
            &agents,
            Some(&ReminderTriggerContext::ci(wake)),
            &cas_root,
        );
    }

    // Manual "19" and auto "CI" coalesce into 1 wake for "sup"; "peer" gets 1; wildcard gets 1 => 3 total.
    assert_eq!(
        prompts.peek_all(20).expect("peek prompts").len(),
        3,
        "manual workflow ID '19' and automatic 'CI' for the same subscriber/run must produce one wake total"
    );
    assert!(
        pending_ci_candidates(reminders.as_ref(), session).is_empty(),
        "both original and coalesced reminders must be consumed"
    );

    // Genuine rerun (attempt 2 of the same run on the same SHA) must still fire a fresh wake.
    reminders
        .create_with_scope(
            "sup",
            Some("sup"),
            "rerun attempt 2",
            ReminderTriggerType::Event,
            None,
            Some("ci_completed"),
            Some(&serde_json::json!({"sha": sha, "workflow": "CI"})),
            0,
            Some(session),
            None,
            true,
            None,
        )
        .expect("create rerun reminder");
    let rerun_transport = MockCiTransport {
        runs: vec![make_ci_run(5001, 2, Some(19), "CI", sha, "success", None)],
        checks: None,
    };
    let rerun_candidates = pending_ci_candidates(reminders.as_ref(), session);
    let rerun_wakes = ci_watch::collect_ci_wakes(&rerun_transport, &rerun_candidates);
    assert_eq!(rerun_wakes.len(), 1);
    fire_reminder(
        &rerun_wakes[0].reminder,
        &reminders,
        &None,
        &Some(prompts.clone()),
        session,
        "supervisor",
        &agents,
        Some(&ReminderTriggerContext::ci(&rerun_wakes[0])),
        &cas_root,
    );
    assert_eq!(
        prompts.peek_all(20).expect("peek prompts after rerun").len(),
        4,
        "genuine rerun attempt 2 on same SHA must deliver a new wake"
    );
}

#[test]
fn delivery_watches_arm_only_on_owning_host_even_with_retired_local_namesake() {
    let temp = tempfile::tempdir().expect("tempdir");
    let cas_root = init_cas_dir(temp.path()).expect("init cas dir");
    let agents = open_agent_store(&cas_root).expect("open agent store");
    let tasks = open_task_store_local(&cas_root).expect("open task store");
    let reminders = open_reminder_store(&cas_root).expect("open reminder store");

    let local_host = Agent::get_or_generate_machine_id();
    let sha = "b2c3d4e5f60718293a4b5c6d7e8f901234567890";

    let mut supervisor = Agent::new_with_role(
        "sup-local".to_string(),
        "local-supervisor".to_string(),
        AgentRole::Supervisor,
    );
    supervisor.machine_id = Some(local_host.clone());
    supervisor.factory_session = Some("factory-local".to_string());
    agents.register(&supervisor).expect("register supervisor");

    // Retired local worker sharing the exact display name "worker-1".
    let mut retired_namesake = Agent::new_with_role(
        "retired-worker-id".to_string(),
        "worker-1".to_string(),
        AgentRole::Worker,
    );
    retired_namesake.machine_id = Some(local_host.clone());
    retired_namesake.factory_session = Some("factory-local".to_string());
    retired_namesake.status = AgentStatus::Shutdown;
    agents
        .register(&retired_namesake)
        .expect("register retired namesake");

    // Remote delivery parked on a peer machine, assigned by display name "worker-1".
    let now = chrono::Utc::now();
    let local_park = cas_project::task_audit::parked_note(now, "MERGE REQUIRED");
    let remote_park = local_park.replace("origin_machine=", "origin_machine=peer-remote-");

    let mut remote_task = Task::new("cas-remote-park".to_string(), "Remote delivery".to_string());
    remote_task.status = TaskStatus::AwaitingMerge;
    remote_task.assignee = Some("worker-1".to_string());
    remote_task.deliverables.factory_branch_anchor = Some(sha.to_string());
    remote_task.notes = remote_park;
    tasks.add(&remote_task).expect("add remote task");

    assert!(
        owner(&cas_root, &remote_task, "").expect("owner check").is_none(),
        "peer host with retired local namesake must not claim ownership of remote-origin park"
    );
    arm_event(
        &cas_root,
        &supervisor,
        &remote_task.id,
        "ci_completed",
        &serde_json::json!({"sha": sha, "workflow": "CI"}),
        false,
    )
    .expect("arm_event on remote task");
    assert!(
        reminders
            .list_for_task(&remote_task.id)
            .expect("list remote task reminders")
            .is_empty(),
        "arm_event must not create local watches for a delivery parked on another host"
    );

    // Once re-parked on the local host, the same task arms normally.
    let mut local_task = Task::new("cas-local-park".to_string(), "Local delivery".to_string());
    local_task.status = TaskStatus::AwaitingMerge;
    local_task.assignee = Some("worker-1".to_string());
    local_task.deliverables.factory_branch_anchor = Some(sha.to_string());
    local_task.notes = local_park;
    tasks.add(&local_task).expect("add local task");

    arm_event(
        &cas_root,
        &supervisor,
        &local_task.id,
        "ci_completed",
        &serde_json::json!({"sha": sha, "workflow": "CI"}),
        false,
    )
    .expect("arm_event on local task");
    assert_eq!(
        reminders
            .list_for_task(&local_task.id)
            .expect("list local task reminders")
            .len(),
        1,
        "locally parked delivery must still arm its CI watch"
    );
}

#[test]
fn cancelled_github_workflow_run_is_never_rewritten_to_success() {
    let sha = "c3d4e5f60718293a4b5c6d7e8f90123456789012";
    let suite_id = 777_u64;

    // Reproduce the displaced-job scenario: one cancelled check run alongside passing/skipped checks.
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "fixtures/ci_displaced_job/run-47460159236-check-runs.json"
    ))
    .expect("parse displaced job check_runs fixture");
    let mut checks = fixture["check_runs"]
        .as_array()
        .expect("check_runs array")
        .clone();
    for check in &mut checks {
        check["check_suite"]["id"] = suite_id.into();
    }

    let transport = MockCiTransport {
        runs: vec![make_ci_run(
            47460159236,
            1,
            Some(19),
            "CI",
            sha,
            "cancelled",
            Some(suite_id),
        )],
        checks: Some(checks),
    };

    let condition = CiCompleted {
        sha: sha.to_string(),
        workflow: Some("CI".to_string()),
    };
    let completed = ci_completed_runs(&transport, &condition)
        .expect("ci_completed_runs")
        .expect("cancelled run with all check runs settled must complete");

    assert_eq!(completed.len(), 1);
    assert_eq!(
        completed[0].conclusion.as_deref(),
        Some("cancelled"),
        "GitHub's cancelled conclusion must never be rewritten to success"
    );
    assert_eq!(ci_watch::ci_outcome(&completed), "cancelled");

    // Negative control: an in-progress check run in the same suite must still hold readiness.
    let running_transport = MockCiTransport {
        runs: vec![make_ci_run(
            47460159237,
            1,
            Some(19),
            "CI",
            sha,
            "success",
            Some(suite_id),
        )],
        checks: Some(vec![
            serde_json::json!({"id": 1, "name": "Classify", "status": "completed", "conclusion": "success", "check_suite": {"id": suite_id}}),
            serde_json::json!({"id": 2, "name": "Scoped Validation", "status": "in_progress", "conclusion": null, "check_suite": {"id": suite_id}}),
        ]),
    };
    assert!(
        ci_completed_runs(&running_transport, &condition)
            .expect("in-progress check runs")
            .is_none(),
        "in-progress check run in matching suite must still gate readiness"
    );
}
