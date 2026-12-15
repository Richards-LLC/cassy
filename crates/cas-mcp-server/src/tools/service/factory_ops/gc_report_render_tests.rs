use super::*;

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

#[test]
fn cleanup_summary_bounds_inventory_and_keeps_largest_items() {
    let artifacts = (0..1_000).map(|index| format!("  - /artifact-{index}")).collect::<Vec<_>>().join("\n");
    let items = (0..1_000)
        .map(|index| format!("  - /tmp/{}/cache-{index} bytes={index}", "long-path/".repeat(30)))
        .collect::<Vec<_>>()
        .join("\n");
    let status = serde_json::json!({"dry_run": true, "caches": ["all original data"]});
    let full = format!("Factory GC cleanup complete.\n\nStale agents marked: 0\n\nDurable task artifacts: root=/{} closed-task candidates=0 stray inventory=1000 mode=review-only\n{artifacts}\n\nCargo target caches: mode=dry-run\n{items}\nTARGET_CACHE_STATUS_JSON={status}\n", "é/".repeat(100));
    let summary = render_gc_report_response(&full, GcReportView::Summary);

    assert!(summary.is_ascii() && summary.lines().all(|line| line.len() <= 79));
    assert!(summary.lines().count() < 40, "inventory must stay bounded");
    assert!(regex::Regex::new(r"\b1000\b").unwrap().is_match(&summary));
    assert!(summary.contains("bytes=999") && summary.contains("bytes=998") && summary.contains("bytes=997"));
    assert!(!summary.contains("bytes=996") && !summary.contains("TARGET_CACHE_STATUS_JSON="));

    assert_eq!(render_gc_report_response(&full, GcReportView::Full), full);
    let json: serde_json::Value = serde_json::from_str(&render_gc_report_response(&full, GcReportView::Json)).unwrap();
    assert_eq!(json["full_report"], full);
    assert_eq!(json["machine_status"]["TARGET_CACHE_STATUS_JSON"], status);
}

#[test]
fn summary_bounds_inventory_and_preserves_opt_in_machine_status() {
    let caches = (0..1_000)
        .map(|index| {
            serde_json::from_value::<crate::factory_target_cache::TargetCacheRecord>(
                serde_json::json!({
                    "path": format!("/tmp/factory/cache-{index}"),
                    "worktree": "/tmp/factory",
                    "bytes": index,
                    "newest_write_unix_secs": null,
                    "disposition": "selected",
                    "reason": "stale regenerable cache; review before cleanup",
                    "interrupted_cleanup": false,
                }),
            )
            .unwrap()
        })
        .collect::<Vec<_>>();
    let machine_json = crate::factory_target_cache::TargetCacheReport {
        schema_version: 1,
        filesystem: crate::factory_target_cache::FilesystemCapacity {
            total_bytes: 10_000,
            available_bytes: 5_000,
            used_percent: 50,
            high_watermark_percent: 85,
            low_watermark_percent: 70,
            pressure: false,
        },
        filesystem_path: "/tmp/factory".into(),
        reserved_builders: 0,
        candidate_bytes: 499_500,
        inventory_complete: true,
        selected_bytes: 499_500,
        reclaimed_bytes: 0,
        pending_reclaim_bytes: 0,
        dry_run: true,
        remediation: "Review gc_report before cleanup.".into(),
        terminal_reclaim_command: None,
        caches,
        lane_previews: Vec::new(),
    }
    .machine_json();
    let status: serde_json::Value = serde_json::from_str(&machine_json).unwrap();
    let report = format!(
        "Factory GC Report\n=================\n\nStale agents: 0\n\nCargo target cache pressure:\n  - /tmp/factory/cache-0 bytes=0\nTARGET_CACHE_STATUS_JSON={machine_json}\n"
    );

    let report = format!("{report}\nPaths \u{00e9}:\n  - /{}\n\nNote: these are not auto-deleted. Inspect, then commit/salvage/discard.\n", "a".repeat(200));
    let summary = render_gc_report_response(&report, GcReportView::Summary);
    assert!(
        summary.is_ascii(),
        "shared human output has an ASCII fallback"
    );
    assert!(
        summary.lines().all(|line| line.len() <= 79),
        "human report overflows an 80-column terminal: {summary}"
    );
    assert!(
        !summary
            .lines()
            .any(|line| line.starts_with("TARGET_CACHE_STATUS_JSON=")),
        "raw status belongs behind the explicit machine/full view"
    );

    assert!(summary.contains("Cargo target cache pressure"));
    assert!(summary.contains("Note: these are not auto-deleted."));

    assert!(summary.len() < 1_500);
    let many = format!("{report}{}", "\n\nExtra inventory:\n  - /tmp/α🧪\n".repeat(200));
    assert!(render_gc_report_response(&many, GcReportView::Summary).len() < 1_500);
    assert_eq!(render_gc_report_response(&many, GcReportView::Full), many);
    assert_eq!(
        render_gc_report_response(&report, GcReportView::Full),
        report
    );
    let machine: serde_json::Value =
        serde_json::from_str(&render_gc_report_response(&report, GcReportView::Json)).unwrap();
    assert_eq!(machine["report_text"], summary);
    assert_eq!(machine["full_report"], report);
    assert_eq!(
        machine["machine_status"]["TARGET_CACHE_STATUS_JSON"],
        status
    );
    assert_eq!(
        machine["machine_status"]["TARGET_CACHE_STATUS_JSON"]["caches"]
            .as_array()
            .unwrap()
            .len(),
        1_000
    );
    for (flags, valid) in [
        (serde_json::json!({"json": true, "full": true}), true),
        (serde_json::json!({"json": true, "offset": 0}), false),
        (serde_json::json!({"full": true, "limit": 1}), false),
        (serde_json::json!({"limit": 0}), false),
    ] {
        let mut request = flags;
        request["action"] = serde_json::json!("gc_report");
        let request = serde_json::from_value(request).unwrap();
        assert_eq!(GcReportView::from_request(&request).is_ok(), valid);
    }
}
