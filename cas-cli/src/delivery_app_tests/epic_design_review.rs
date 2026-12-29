//! `epic_design_review` through the `cas` application: task starts, creates
//! and updates go through the MCP core, staffing through the factory service,
//! and the lift through the operator-only CLI path.

use std::collections::BTreeMap;
use std::path::Path;

use cas_delivery::epic_design_review::test_support::{Pause, STATE_FILE, read_map, record_lift, refresh_at};
use cas_types::{Agent, Dependency, DependencyType, Priority, Task, TaskStatus, TaskType};
use chrono::{Duration, Utc};
use rmcp::{ErrorData, handler::server::wrapper::Parameters};
use serde_json::Value;

use crate::epic_design_review::*;
use crate::mcp::{CasCore, CasService, tools::TaskStartRequest};

fn mcp_core(root: &Path) -> CasCore {
    CasCore::with_daemon(root.to_path_buf(), None, None)
}

fn staffing_service(root: &Path) -> CasService {
    CasService::new(
        mcp_core(root),
        #[cfg(feature = "mcp-proxy")]
        None,
    )
}

async fn task_start(core: &CasCore, id: &str) -> Result<(), ErrorData> {
    core.cas_task_start_with_options(Parameters(TaskStartRequest {
        id: id.into(),
        brief: Some(true),
        force: None,
    }))
    .await
    .map(drop)
}

async fn task_create(core: &CasCore, request: Value) -> Result<(), ErrorData> {
    core.cas_task_create(Parameters(serde_json::from_value(request).unwrap()))
        .await
        .map(drop)
}

async fn task_update(core: &CasCore, request: Value) -> Result<(), ErrorData> {
    core.cas_task_update(Parameters(serde_json::from_value(request).unwrap()))
        .await
        .map(drop)
}

async fn spawn_workers(service: &CasService, session: &str, request: Value) -> Result<(), ErrorData> {
    service
        .factory_spawn_workers_in(
            &crate::ops::fleet::FleetContext::operator(session),
            serde_json::from_value(request).unwrap(),
        )
        .await
        .map(drop)
}

#[tokio::test]
async fn nth_stakeholder_bug_pauses_only_its_epic() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let project = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(project.path()).unwrap();
    let core = mcp_core(&root);
    let tasks = core.open_task_store().unwrap();
    tasks.init().unwrap();
    core.open_agent_store()
        .unwrap()
        .register(&Agent::new("review-caller".into(), "caller".into()))
        .unwrap();
    core.set_agent_id_for_testing("review-caller".into());
    let mut supervisor = Agent::new_with_role(
        "review-lead".into(),
        "lead".into(),
        cas_types::AgentRole::Supervisor,
    );
    supervisor.factory_session = Some("design-review-session".into());
    core.open_agent_store()
        .unwrap()
        .register(&supervisor)
        .unwrap();
    for id in ["epic-risk", "epic-other"] {
        let mut epic = Task::new(id.into(), id.into());
        epic.task_type = TaskType::Epic;
        tasks.add(&epic).unwrap();
    }
    let add_child = |id: &str, epic: &str, hours: i64, priority: i32, stakeholder: bool| {
        let mut task = Task::new(id.into(), id.into());
        task.task_type = TaskType::Bug;
        task.priority = Priority(priority);
        task.created_at = Utc::now() - Duration::hours(hours);
        if stakeholder {
            task.labels.push("stakeholder-reported".into());
        }
        tasks.add(&task).unwrap();
        tasks
            .add_dependency(&Dependency::new(
                id.into(),
                epic.into(),
                DependencyType::ParentChild,
            ))
            .unwrap();
    };
    for id in ["report-1", "report-2", "report-3", "report-4"] {
        add_child(id, "epic-risk", 1, 0, true);
    }
    let mut closed_report = tasks.get("report-4").unwrap();
    closed_report.status = TaskStatus::Closed;
    tasks.update(&closed_report).unwrap();
    // Neither an expired report, a P2 nor an internal finding is the fifth report.
    add_child("expired", "epic-risk", 49, 0, true);
    add_child("future", "epic-risk", -1, 0, true);
    add_child("minor", "epic-risk", 0, 2, true);
    add_child("internal", "epic-risk", 0, 0, false);
    add_child("first-start", "epic-risk", 0, 2, false);
    task_start(&core, "first-start").await.unwrap();
    let report = serde_json::json!({
        "title": "Stakeholder checkout tax is applied twice", "task_type": "bug", "priority": 1,
        "risk": "none", "labels": "stakeholder-reported", "epic": "epic-risk"
    });
    task_create(&core, report).await.unwrap();
    let report_id = tasks
        .list(None)
        .unwrap()
        .into_iter()
        .find(|task| task.title == "Stakeholder checkout tax is applied twice")
        .unwrap()
        .id;
    let paused: BTreeMap<String, Pause> = read_map(&root.join(STATE_FILE)).unwrap();
    assert!(
        paused["epic-risk"].reports.contains(&report_id),
        "the report mutation must latch the pause before any start"
    );
    add_child("next-start", "epic-risk", 0, 2, false);
    let refusal = task_start(&core, "next-start")
        .await
        .expect_err("the fifth stakeholder P0/P1 must stop new starts");
    assert!(
        refusal.message.contains("epic-risk")
            && refusal.message.contains(&report_id),
        "{refusal}"
    );
    assert_eq!(tasks.get("next-start").unwrap().status, TaskStatus::Open);
    add_child("unrelated", "epic-other", 0, 2, false);
    let plan = cas_workflow::start_advice::staffing_plan(&root, &["next-start".into(), "unrelated".into()]).unwrap();
    assert_eq!(plan.start.len(), 1, "{plan:?}");
    assert_eq!(plan.start[0].0, "unrelated");
    assert_eq!(plan.waits[0].0, "next-start");
    assert!(plan.waits[0].2.contains("epic-risk"));
    task_start(&core, "unrelated").await.unwrap();

    let update = serde_json::json!({
        "id": "next-start", "status": "in_progress"
    });
    let update_error = task_update(&core, update).await.unwrap_err();

    add_child("moving-start", "epic-other", 0, 2, false);
    let update = serde_json::json!({
        "id": "moving-start", "status": "in_progress", "epic": "epic-risk"
    });
    let move_error = task_update(&core, update).await.unwrap_err();

    assert_eq!(
        tasks.get_parent_epic("moving-start").unwrap().unwrap().id,
        "epic-other",
        "a refused start-and-retarget must preserve epic membership"
    );

    let service = staffing_service(&root);
    for fields in [
        serde_json::json!({"task_id": "next-start"}),
        serde_json::json!({"task_ids": ["unrelated", "next-start"]}),
    ] {
        let mut request = fields;
        request["action"] = serde_json::json!("spawn_workers");
        request["force"] = serde_json::json!(true);
        let error = spawn_workers(&service, "design-review-session", request)
            .await
            .unwrap_err();
    }
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    let notices = queue
        .peek_unseen_for_recipient("lead", Some("design-review-session"), 20)
        .unwrap();
    assert_eq!(
        notices
            .iter()
            .filter(|notice| notice
                .prompt
                .contains("staffing paused for a design review"))
            .count(),
        1,
        "repeated admission checks must not spam the supervisor"
    );
    assert!(
        lift(&root, "epic-risk", "reviewed").is_err(),
        "agent contexts cannot lift a pause"
    );
    assert!(
        cas_delivery::epic_design_review::lift(&root, "epic-risk", "reviewed").is_err(),
        "nor can a direct caller of the delivery writer"
    );
    assert!(record_lift(&root, "epic-risk", "  ", Utc::now()).is_err());
    let lifted_at = Utc::now() + Duration::seconds(1);
    record_lift(
        &root,
        "epic-risk",
        "Reviewed plan; replace the tax calculation design",
        lifted_at,
    )
    .unwrap();
    let resumed = cas_workflow::start_advice::staffing_plan(&root, &["next-start".into()]).unwrap();
    assert_eq!(resumed.start[0].0, "next-start");
    task_start(&core, "next-start").await.unwrap();
    assert!(
        tasks
            .get("epic-risk")
            .unwrap()
            .notes
            .contains("Reviewed plan; replace the tax calculation design")
    );

    // Fake time proves a reasoned lift acknowledges old reports, then a
    // fresh cycle and even an expired window cannot silently clear a latch.
    let mut config = crate::config::Config::default();
    config
        .set("factory.design_review_bug_threshold", "2")
        .unwrap();
    config
        .set("factory.design_review_window_hours", "24")
        .unwrap();
    config.save(&root).unwrap();
    for (index, hours) in [(1, -25), (2, -24), (3, 0)] {
        let mut report =
            Task::new(format!("new-report-{index}"), format!("New report {index}"));
        report.task_type = TaskType::Bug;
        report.priority = Priority(1);
        report.labels.push("stakeholder-reported".into());
        report.created_at = lifted_at + Duration::hours(30 + hours);
        tasks.add(&report).unwrap();
        tasks
            .add_dependency(&Dependency::new(
                report.id.clone(),
                "epic-risk".into(),
                DependencyType::ParentChild,
            ))
            .unwrap();
        let pause = refresh_at(&root, "epic-risk", lifted_at + Duration::hours(30)).unwrap();
        if index < 3 {
            assert!(pause.is_none(), "outside-window reports must not count");
        } else {
            assert!(pause.is_some(), "the inclusive window boundary must count");
        }
    }
    assert!(
        refresh_at(&root, "epic-risk", lifted_at + Duration::hours(100))
            .unwrap()
            .is_some(),
        "only the operator's reasoned lift clears a latched pause"
    );
}
