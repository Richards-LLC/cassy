//! MCP tests from `crates/cas-mcp-server/src/tools/service/factory_ops/gc_report_render_tests.rs` that need the `cas` application.

use crate::mcp::CasCore;
use crate::mcp::tools::service::CasService;
use crate::mcp::tools::service::factory_ops::gc_report::{GcReportView, render_gc_report_response};
use rmcp::handler::server::wrapper::Parameters;

#[tokio::test]
async fn tool_output_size_receipt_cas_06b1() {
    use cas_types::{Agent, AgentRole, Dependency, DependencyType, Task, TaskType};
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.remove("CAS_FACTORY_SESSION");
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    for args in [vec!["init", "-q", "-b", "main"], vec!["-c", "user.name=Fixture", "-c", "user.email=fixture@example.test", "commit", "-q", "--allow-empty", "-m", "fixture"]] {
        assert!(crate::bounded_process::Command::new("git").args(args).current_dir(dir.path()).status().unwrap().success());
    }
    let core = CasCore::with_daemon(root.clone(), None, None);
    core.register_agent("size-caller".into(), "size-caller".into(), None).unwrap();
    let agents = core.open_agent_store().unwrap();
    let mut caller = agents.get("size-caller").unwrap();
    caller.role = AgentRole::Supervisor;
    agents.update(&caller).unwrap();
    let tasks = core.open_task_store().unwrap();
    let reminders = crate::store::open_reminder_store(&root).unwrap();
    let fixed_time: chrono::DateTime<chrono::Utc> = "2035-01-01T00:00:00Z".parse().unwrap();
    let mut epic = Task::new("cas-size-epic".into(), "Output budget".into());
    epic.task_type = TaskType::Epic;
    epic.branch = Some("main".into());
    epic.created_at = fixed_time;
    epic.updated_at = fixed_time;
    tasks.add(&epic).unwrap();
    let payload = "caller-payload-α🧪".repeat(200);
    for index in 0..20 {
        let mut task = Task::new(format!("cas-size-child-{index:02}"), payload.clone());
        task.created_at = fixed_time;
        task.updated_at = fixed_time;
        tasks.add(&task).unwrap();
        tasks.add_dependency(&Dependency::new(task.id, epic.id.clone(), DependencyType::ParentChild)).unwrap();
        let mut agent = Agent::new_with_role(format!("size-worker-{index}"), format!("worker-{index}-{}", "x".repeat(100)), AgentRole::Worker);
        agent.last_heartbeat = fixed_time;
        agent.registered_at = fixed_time;
        agents.register(&agent).unwrap();
        reminders.create("size-caller", None, &payload, cas_store::ReminderTriggerType::Event,
            None, Some("worker_idle"), None, 3600, None).unwrap();
    }
    let service = CasService::new(core, None);
    let mut measurements = serde_json::Map::new();
    for (tool, action) in [("factory", "worker_status"), ("coordination", "remind_list"), ("factory", "epic_status")] {
        let mut args = serde_json::json!({"action": action});
        if action == "epic_status" { args["id"] = epic.id.clone().into(); }
        let result = if tool == "coordination" {
            service.coordination(Parameters(serde_json::from_value(args.clone()).unwrap())).await.unwrap()
        } else {
            service.factory(Parameters(serde_json::from_value(args.clone()).unwrap())).await.unwrap()
        };
        let text = result.content.iter().filter_map(|block| block.as_text().map(|value| value.text.as_str())).collect::<Vec<_>>().join("\n");
        measurements.insert(action.into(), serde_json::json!({"tool": tool, "arguments": args, "bytes": text.len(), "chars": text.chars().count(), "text": text}));
    }
    let gc_input = format!("Factory GC Report\n=================\n\nStale agents: 0\n\n{}",
        (0..40).map(|index| format!("Inventory {index}:\n  - /fixture/cache-{index} bytes=1234\n\n")).collect::<String>());
    let gc_text = render_gc_report_response(&gc_input, GcReportView::Summary);
    measurements.insert("gc_report".into(), serde_json::json!({"view": "summary", "bytes": gc_text.len(), "chars": gc_text.chars().count(), "text": gc_text}));
    let capture = serde_json::json!({
        "fixture": {"workers": 20, "children": 20, "reminders": 20, "payload": payload,
            "agent_time": fixed_time, "worker_name_suffix": "x".repeat(100), "gc_report": gc_input},
        "measurements": measurements,
    });
    let output = crate::test_paths::workspace_root().join("target/tool-output-size-receipt.json");
    std::fs::create_dir_all(output.parent().unwrap()).unwrap();
    std::fs::write(output, serde_json::to_vec_pretty(&capture).unwrap()).unwrap();
}
