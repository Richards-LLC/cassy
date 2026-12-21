//! MCP tests from `crates/cas-mcp-server/src/tools/service/factory_remind.rs` that need the `cas` application.

use crate::mcp::tools::core::workflow_bindings::test_fixtures::FactoryTestHost;
use crate::mcp::tools::service::factory_remind;

fn validate_external_reminder(
    event_type: &str,
    filter: Option<&serde_json::Value>,
    cross_session: bool,
    ttl_secs: i64,
) -> Result<(), String> {
    factory_remind::validate_external_reminder(
        event_type,
        filter,
        cross_session,
        ttl_secs,
        cas_mcp_server::host::host().reminder_hooks(),
    )
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn ci_workflow_selector_is_resolved_before_registration_cas_4329e() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    for args in [
        vec!["init", "-q"],
        vec!["remote", "add", "origin", "https://github.com/org/repo.git"],
    ] {
        assert!(crate::bounded_process::Command::new("git").args(args).current_dir(temp.path())
            .status().unwrap().success());
    }
    let workflows = serde_json::json!([{"workflows": [
        {"id": 17, "name": "Pull request CI", "path": ".github/workflows/ci.yml"},
        {"id": 18, "name": "Other", "path": ".github/workflows/other.yml"},
        {"id": 19, "name": "CI", "path": ".github/workflows/lane.yml"},
        {"id": 20, "name": "CI", "path": ".github/workflows/full-validation.yml"}
    ]}]);
    std::fs::write(temp.path().join("workflows.json"), workflows.to_string()).unwrap();
    let sha = "a".repeat(40);
    let runs = |status: &str| serde_json::json!({"workflow_runs": [
        {"id": 101, "workflow_id": 17, "name": "Pull request CI", "head_branch": "main",
         "head_sha": sha, "html_url": "https://github.test/runs/101", "status": status,
         "conclusion": null, "event": "push"},
        {"id": 102, "workflow_id": 18, "name": "Pull request CI", "head_branch": "main",
         "head_sha": sha, "html_url": "https://github.test/runs/102", "status": "completed",
         "conclusion": "success", "event": "push"}
    ]});
    std::fs::write(temp.path().join("runs.json"), runs("in_progress").to_string()).unwrap();
    let gh = temp.path().join("gh");
    crate::test_paths::warm_stub(&gh, &format!(
        "#!/bin/sh\ncase \"$1 $2 $3\" in\n'repo view org/repo') printf '%s' '{{\"nameWithOwner\":\"org/repo\"}}' ;;\n'api -X GET') case \"$4\" in\nrepos/org/repo/actions/workflows) cat '{dir}/workflows.json' ;;\nrepos/org/repo/actions/runs) cat '{dir}/runs.json' ;;\nrepos/org/repo/commits/*/check-runs) printf '%s' '{{\"check_runs\":[]}}' ;;\n*) exit 97 ;;\nesac ;;\n*) exit 98 ;;\nesac\n",
        dir = temp.path().display(),
    ));
    env.set(crate::github_issue_attach::GH_BIN_ENV, &gh);
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();
    let core = crate::mcp::CasCore::with_daemon(cas_root.clone(), None, None);
    let agent = cas_types::Agent::new("ci-owner".into(), "ci-owner".into());
    core.open_agent_store().unwrap().register(&agent).unwrap();
    core.set_agent_id_for_testing(agent.id.clone());
    #[cfg(feature = "mcp-proxy")]
    let service = crate::mcp::CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = crate::mcp::CasService::new(core);
    let request = |filter: serde_json::Value| serde_json::from_value(serde_json::json!({
        "action": "remind", "remind_message": "CI completion", "remind_event": "ci_completed",
        "cross_session": true,
        "remind_filter": filter.to_string(),
    })).unwrap();
    let selected = |selector: &str| request(serde_json::json!({"sha": sha, "workflow": selector}));
    let reminders = crate::store::open_reminder_store(&cas_root).unwrap();
    for (selector, code) in [("CI", "workflow_selector_ambiguous"), ("missing.yml", "workflow_selector_invalid")] {
        let error = service.factory_remind(selected(selector)).await.unwrap_err();
        assert_eq!(error.code, rmcp::model::ErrorCode::INVALID_PARAMS);
        assert_eq!(error.data.unwrap()["error_code"], code);
        assert!(reminders.list_pending_for_target(&agent.id).unwrap().is_empty());
    }
    // Replay the suggested filter while neither of the two CI workflows has run.
    let mut example: serde_json::Value = serde_json::from_str(
        factory_remind::external_filter_spec("ci_completed").unwrap().example).unwrap();
    *example.get_mut("sha").unwrap() = sha.clone().into();
    service.factory_remind(request(example)).await.unwrap();
    let pending = reminders.list_pending_for_target(&agent.id).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].trigger_filter, Some(serde_json::json!({"sha": sha})));
    reminders.cancel(pending[0].id, &agent.id).unwrap();

    for selector in ["Pull request CI", "ci.yml", "17"] {
        service.factory_remind(selected(selector)).await.unwrap();
    }
    let pending = reminders.list_pending_for_target(&agent.id).unwrap();
    assert_eq!(pending.len(), 3);
    // A transport is one poll's view of GitHub (it reads the run list once,
    // cas-0bc1), so each poll builds its own, as the daemon does.
    let transport = FactoryTestHost::ci_transport(temp.path()).unwrap();
    for reminder in &pending {
        let filter = reminder.trigger_filter.as_ref().unwrap();
        assert_eq!(filter["workflow"], "17");
        assert!(FactoryTestHost::ci_completed_runs(&transport, filter).unwrap().is_none());
    }
    std::fs::write(temp.path().join("runs.json"), runs("completed").to_string()).unwrap();
    let transport = FactoryTestHost::ci_transport(temp.path()).unwrap();
    for reminder in &pending {
        let filter = reminder.trigger_filter.as_ref().unwrap();
        let completed = FactoryTestHost::ci_completed_runs(&transport, filter).unwrap().unwrap();
        assert_eq!(completed.iter().map(|run| run.id).collect::<Vec<_>>(), vec![101]);
    }
    // cas-a746: a single run under the shared name disambiguates an explicit selector.
    let mut with_lane = runs("completed");
    with_lane["workflow_runs"].as_array_mut().unwrap().push(serde_json::json!(
        {"id": 103, "workflow_id": 19, "name": "CI", "head_branch": "main", "head_sha": sha,
         "html_url": "https://github.test/runs/103", "status": "completed",
         "conclusion": "success", "event": "push"}));
    std::fs::write(temp.path().join("runs.json"), with_lane.to_string()).unwrap();
    service.factory_remind(selected("CI")).await.unwrap();
    let bound: Vec<_> = reminders.list_pending_for_target(&agent.id).unwrap().into_iter()
        .map(|reminder| reminder.trigger_filter.unwrap()["workflow"].clone()).collect();
    assert!(bound.contains(&serde_json::json!("19")), "{bound:?}");

    use cas_factory_runtime::factory::daemon::runtime::{ci_watch, queue_and_events};
    let mut task = cas_types::Task::new("cas-ci".into(), "Parked delivery".into());
    task.status = cas_types::TaskStatus::AwaitingMerge;
    task.assignee = Some(agent.id.clone());
    task.deliverables.factory_branch_anchor = Some(sha.clone());
    crate::store::open_task_store_local(&cas_root).unwrap().add(&task).unwrap();
    crate::factory_delivery_wake::arm_event(&cas_root, &agent, &task.id, "ci_completed",
        &serde_json::json!({"sha": sha, "workflow": "CI"}), false).unwrap();
    let candidates: Vec<_> = reminders.list_pending_for_target(&agent.id).unwrap().into_iter().map(|row| {
        let condition = ci_watch::parse_ci_completed(row.trigger_filter.as_ref().unwrap()).unwrap();
        (row, condition)
    }).collect();
    let transport = FactoryTestHost::ci_transport(temp.path()).unwrap();
    let wakes = ci_watch::collect_ci_wakes(&transport, &candidates);
    assert_eq!(wakes.len(), 5);
    let prompts = crate::store::open_prompt_queue_store(&cas_root).unwrap();
    let agents = std::collections::HashMap::from([(agent.id.clone(), agent.name.clone())]);
    for wake in wakes {
        queue_and_events::fire_reminder(&wake.reminder, &reminders, &None, &Some(prompts.clone()),
            "factory", &agent.name, &agents, Some(&queue_and_events::ReminderTriggerContext::ci(&wake)), &cas_root);
    }
    assert_eq!(prompts.peek_all(10).unwrap().len(), 2, "one wake each for workflows 17 and 19");
    assert!(reminders.list_pending_for_target(&agent.id).unwrap().is_empty());
}

#[test]
fn cas_3349_validated_aliases_are_parseable() {
    let parse = |filter: &serde_json::Value| {
        FactoryTestHost::parse_external_wake_condition("branch_contained_in", filter)
    };

    // A malformed preferred key must not hide a usable legacy alias.
    for invalid in [serde_json::json!(""), serde_json::json!(" \t"),
        serde_json::json!(null), serde_json::json!(17), serde_json::json!("two refs")]
    {
        for commit_key in ["branch_tip", "branch", "sha"] {
            let filter = serde_json::json!({
                "commit": invalid,
                commit_key: "abc123",
                "target_branch": invalid,
                "target": "origin/main",
            });
            validate_external_reminder("branch_contained_in", Some(&filter), true, 0)
                .expect("valid aliases are accepted at creation");
            assert_eq!(
                parse(&filter),
                Ok(FactoryTestHost::branch_contained("abc123", "main")),
                "accepted reminder must be executable: {filter}"
            );
        }
        let filter = serde_json::json!({"commit": invalid, "target_branch": "main"});
        assert!(validate_external_reminder("branch_contained_in", Some(&filter), true, 0).is_err());
        assert!(parse(&filter).is_err());
    }
    let filter = serde_json::json!({"commit": "first", "branch_tip": "second", "target_branch": "main", "target": "staging"});
    assert_eq!(
        parse(&filter),
        Ok(FactoryTestHost::branch_contained("first", "main"))
    );
}

#[test]
fn external_reminder_validation_requires_restart_safe_scope_and_filter() {
    let filter = serde_json::json!({
        "commit": "abc123",
        "target_branch": "main"
    });
    assert!(
        validate_external_reminder("branch_contained_in", Some(&filter), true, 0).is_ok()
    );
    assert!(
        validate_external_reminder("branch_contained_in", Some(&filter), false, 0).is_err()
    );
    assert!(validate_external_reminder("branch_contained_in", None, true, 0).is_err());
    // GH #1207: `sha` names the commit for branch_contained_in too.
    let sha = serde_json::json!({"sha": "abc123", "target_branch": "main"});
    assert!(validate_external_reminder("branch_contained_in", Some(&sha), true, 0).is_ok());
    // Director events keep free-form subset filters.
    let task = serde_json::json!({"task_id": "cas-a1b2", "anything": 1});
    assert!(validate_external_reminder("task_completed", Some(&task), false, 0).is_ok());
}

#[test]
fn external_reminder_validation_accepts_tag_and_rejects_invalid_refs() {
    let tag = serde_json::json!({"tag": "v9.99.0"});
    assert!(validate_external_reminder("tag_exists", Some(&tag), true, 0).is_ok());
    assert!(validate_external_reminder(
        "tag_exists",
        Some(&serde_json::json!({"tag": "-bad"})),
        true,
        0
    )
    .is_err());
    assert!(validate_external_reminder("tag_exists", Some(&tag), true, -1).is_err());
}

/// GH #1207 reproduction: `ci_completed` with `{"run_id":…,"branch":…}`
/// and no cross_session was refused for cross_session alone; the retry
/// was refused for the missing `sha`, and the unknown keys were never
/// named. One refusal now lists all of it, with a working example.
#[test]
fn one_refusal_lists_every_missing_requirement() {
    let filter = serde_json::json!({"run_id": 18234, "branch": "main"});
    let error =
        validate_external_reminder("ci_completed", Some(&filter), false, 0).unwrap_err();

    // branch_contained_in names both missing fields and their aliases.
    let error = validate_external_reminder(
        "branch_contained_in",
        Some(&serde_json::json!({})),
        true,
        0,
    )
    .unwrap_err();

    // A malformed value is reported with the other problems.
    let error = validate_external_reminder(
        "ci_completed",
        Some(&serde_json::json!({"sha": "abc"})),
        false,
        0,
    )
    .unwrap_err();
}

#[tokio::test(flavor = "current_thread")]
async fn worker_remind_supervisor_target_uses_owning_factory_session() {
    use crate::test_env_guard::TestEnvGuard;
    use cas_types::{Agent, AgentRole};

    let env = TestEnvGuard::temp_home();
    let sessions = env.home().join(".cas").join("sessions");
    std::fs::create_dir_all(&sessions).expect("sessions directory");
    std::fs::write(
        sessions.join("factory-a.json"),
        r#"{"name":"factory-a","supervisor":{"name":"supervisor-a"},"workers":[]}"#,
    )
    .expect("session metadata");

    let temp = tempfile::tempdir().expect("temporary Cassy root");
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).expect("Cassy root");
    let core = crate::mcp::CasCore::with_daemon(cas_root.clone(), None, None);
    let agents = core.open_agent_store().expect("agent store");

    let mut worker = Agent::new("worker-id".into(), "worker-a".into());
    worker.role = AgentRole::Worker;
    worker.factory_session = Some("factory-a".into());
    agents.register(&worker).expect("register worker");

    let mut supervisor_a = Agent::new("supervisor-a-id".into(), "supervisor-a".into());
    supervisor_a.role = AgentRole::Supervisor;
    agents
        .register(&supervisor_a)
        .expect("register sessionless owning supervisor");

    let mut supervisor_b = Agent::new("supervisor-b-id".into(), "supervisor-b".into());
    supervisor_b.role = AgentRole::Supervisor;
    supervisor_b.factory_session = Some("factory-b".into());
    agents
        .register(&supervisor_b)
        .expect("register sibling supervisor");

    core.set_agent_id_for_testing(worker.id.clone());
    #[cfg(feature = "mcp-proxy")]
    let service = crate::mcp::tools::service::CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = crate::mcp::tools::service::CasService::new(core);
    let request: crate::mcp::tools::service::FactoryRequest =
        serde_json::from_value(serde_json::json!({
            "action": "remind",
            "target": "supervisor",
            "remind_message": "factory checkpoint",
            "remind_delay_secs": 60
        }))
        .expect("reminder request");

    service
        .factory_remind(request)
        .await
        .expect("worker's supervisor alias resolves");

    let reminders = crate::store::open_reminder_store(&cas_root).expect("reminder store");
    let targeted = reminders
        .list_pending_for_target(&supervisor_a.id)
        .expect("reminders for owning supervisor");
    assert_eq!(targeted.len(), 1);
    assert_eq!(targeted[0].owner_id, worker.id);
    assert!(
        reminders
            .list_pending_for_target(&supervisor_b.id)
            .expect("reminders for sibling supervisor")
            .is_empty(),
        "must not target a supervisor from another factory session"
    );

    let explicit_request: crate::mcp::tools::service::FactoryRequest =
        serde_json::from_value(serde_json::json!({
            "action": "remind",
            "target": supervisor_b.id.clone(),
            "remind_message": "explicit recipient",
            "remind_delay_secs": 60
        }))
        .expect("explicit target reminder request");
    service
        .factory_remind(explicit_request)
        .await
        .expect("registered agent IDs remain valid targets");
    assert_eq!(
        reminders
            .list_pending_for_target(&supervisor_b.id)
            .expect("explicit registered-ID reminder")
            .len(),
        1
    );

    // An omitted target and the documented `target: "self"` both remind the caller.
    for (message, target) in [
        ("Retry capped cargo check after build admission", None),
        ("Retry capped build check", None),
        ("Deadline: check task X before 5 PM", Some("self")),
    ] {
        let mut self_request = serde_json::json!({
            "action": "remind", "remind_message": message, "remind_delay_secs": 60
        });
        if let Some(target) = target {
            self_request["target"] = target.into();
        }
        let self_request = serde_json::from_value(self_request).unwrap();
        service.factory_remind(self_request).await
            .unwrap_or_else(|error| panic!("legitimate timer {message:?} refused: {error}"));
    }
    let self_reminders = reminders.list_pending_for_target(&worker.id).unwrap();
    assert_eq!(self_reminders.len(), 3);
    assert!(self_reminders.iter().all(|row| row.target_id == worker.id));

    // cas-ddae: a plain time reminder is a time backstop, whatever it says.
    let request = serde_json::from_value(serde_json::json!({
        "action": "remind", "remind_message": "Recheck CI and the peer review", "remind_delay_secs": 180
    })).unwrap();
    service.factory_remind(request).await.expect("a plain time reminder is accepted");
    assert_eq!(reminders.list_pending_for_target(&worker.id).unwrap().len(), 4);
    let event_request = serde_json::from_value(serde_json::json!({
        "action": "remind", "remind_message": "Check CI on the pushed SHA",
        "remind_event": "ci_completed", "cross_session": true,
        "remind_filter": serde_json::json!({"sha": "a".repeat(40)}).to_string()
    })).unwrap();
    service.factory_remind(event_request).await.expect("the suggested event form is accepted");
    let pending = reminders.list_pending_for_target(&worker.id).unwrap();
    assert_eq!(pending.len(), 5);
    assert!(pending.iter().any(|row| row.trigger_type == cas_store::ReminderTriggerType::Event));


}
