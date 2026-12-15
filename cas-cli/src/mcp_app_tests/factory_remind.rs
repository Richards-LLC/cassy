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
    let request = |selector: &str| serde_json::from_value(serde_json::json!({
        "action": "remind", "remind_message": "CI completion", "remind_event": "ci_completed",
        "cross_session": true,
        "remind_filter": serde_json::json!({"sha": sha, "workflow": selector}).to_string(),
    })).unwrap();
    let reminders = crate::store::open_reminder_store(&cas_root).unwrap();
    for (selector, code) in [("CI", "workflow_selector_ambiguous"), ("missing.yml", "workflow_selector_invalid")] {
        let error = service.factory_remind(request(selector)).await.unwrap_err();
        assert_eq!(error.code, rmcp::model::ErrorCode::INVALID_PARAMS);
        assert_eq!(error.data.unwrap()["error_code"], code);
        assert!(reminders.list_pending_for_target(&agent.id).unwrap().is_empty());
    }
    for selector in ["Pull request CI", "ci.yml", "17"] {
        service.factory_remind(request(selector)).await.unwrap();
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
    // cas-a746: the refusal's own example selector resolves once the
    // commit has a run under that name, binding the workflow that ran.
    let example: serde_json::Value = serde_json::from_str(
        factory_remind::external_filter_spec("ci_completed").unwrap().example).unwrap();
    let mut with_lane = runs("completed");
    with_lane["workflow_runs"].as_array_mut().unwrap().push(serde_json::json!(
        {"id": 103, "workflow_id": 19, "name": "CI", "head_branch": "main", "head_sha": sha,
         "html_url": "https://github.test/runs/103", "status": "completed",
         "conclusion": "success", "event": "push"}));
    std::fs::write(temp.path().join("runs.json"), with_lane.to_string()).unwrap();
    service.factory_remind(request(example["workflow"].as_str().unwrap())).await.unwrap();
    let bound: Vec<_> = reminders.list_pending_for_target(&agent.id).unwrap().into_iter()
        .map(|reminder| reminder.trigger_filter.unwrap()["workflow"].clone()).collect();
    assert!(bound.contains(&serde_json::json!("19")), "{bound:?}");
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
