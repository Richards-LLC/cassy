//! MCP tests from `crates/cas-mcp-server/src/tools/service/factory_ops/spawn_lifecycle_tests/cases.rs` that need the `cas` application.

use crate::mcp::CasCore;
use crate::mcp::fleet::FleetContext;
use crate::mcp::tools::service::factory_ops::ui_hooks::Application;
use crate::mcp::tools::service::{CasService, FactoryRequest};

#[tokio::test]
async fn isolated_spawn_retries_generated_branch_collisions_before_binding_cas_b088() {
    use cas_store::SpawnQueueStore;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_BUILD_GUARD", "off");
    let project = tempfile::tempdir().unwrap();
    let repo = project.path();
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git").args(args).current_dir(repo).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    };
    git(&["init", "-b", "main"]);
    git(&["config", "user.name", "Fixture"]);
    git(&["config", "user.email", "fixture@example.test"]);
    std::fs::write(repo.join("base"), "fixture").unwrap();
    git(&["add", "base"]);
    git(&["commit", "-m", "fixture"]);
    let local = "quick-otter-12";
    let remote = "jolly-panda-42";
    let fresh = "brave-owl-88";
    git(&["branch", &format!("factory/{local}")]);
    git(&["update-ref", &format!("refs/remotes/origin/factory/{remote}"), "HEAD"]);
    let root = crate::store::init_cas_dir(repo).unwrap();
    let tasks = crate::store::open_task_store(&root).unwrap();
    let mut epic = cas_types::Task::new("cas-spawn-epic".into(), "Spawn collision fixture".into());
    epic.task_type = cas_types::TaskType::Epic;
    tasks.add(&epic).unwrap();
    let core = CasCore::with_daemon(root.clone(), None, None);
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let request = |name: Option<&str>| serde_json::from_value::<FactoryRequest>(serde_json::json!({
        "action":"spawn_workers","count":1,"cli":"grok","isolate":true,"worker_names":name
    })).unwrap();
    let ctx = FleetContext::operator("collision-fixture");
    // cas-dc08 (N1): generated names also skip any that would share a
    // custom-named worker's namespace (registered `swift`, origin
    // `factory/brave-hawk`) or own another's branch
    // (`factory/calm-lark-3-hotfix`); a branch of the same name's own
    // known task does not block it.
    crate::store::open_agent_store(&root).unwrap().register(&cas_types::Agent::new_with_role(
        "swift-id".into(), "swift".into(), cas_types::AgentRole::Worker)).unwrap();
    git(&["update-ref", "refs/remotes/origin/factory/brave-hawk", "HEAD"]);
    git(&["update-ref", "refs/remotes/origin/factory/calm-lark-3-hotfix", "HEAD"]);
    git(&["update-ref", &format!("refs/remotes/origin/factory/{fresh}-cas-spawn-epic"), "HEAD"]);
    let mut candidates = [local, remote, "brave-hawk-5", "swift-falcon-7", "calm-lark-3", fresh].into_iter();
    service.factory_spawn_workers_in_with_name_source(&ctx, request(None), None,
        &mut || candidates.next().expect("bounded fixture candidates").to_owned()).await.expect("spawn is admitted");
    let queue = crate::store::open_spawn_queue_store(&root).unwrap();
    let queued = queue.peek(10).unwrap();
    let selected = &queued[0].worker_names[0];
    let worktree = root.join("worktrees").join(selected);
    std::fs::create_dir_all(worktree.parent().unwrap()).unwrap();
    crate::worktree::GitOperations::new(repo.to_path_buf()).create_worktree(
        &worktree, &format!("factory/{selected}"), Some("main"))
        .expect("the queued generated identity must provision on a fresh branch");
    assert_eq!(selected, fresh);
    let explicit = service.factory_spawn_workers_in_with_name_source(&ctx, request(Some(local)), None,
        &mut || panic!("an explicit name must not be regenerated")).await.expect_err("explicit collisions refuse before enqueue");
    assert!(explicit.message.contains(&format!("factory/{local}")), "{explicit}");
    let overlap = service.factory_spawn_workers_in_with_name_source(&ctx, request(Some("swift-hawk-3")), None,
        &mut || panic!("an explicit name must not be regenerated")).await.expect_err("explicit overlaps refuse before enqueue");
    assert!(overlap.message.contains("WORKER_NAME_OVERLAPS"), "{overlap}");
    assert_eq!(queue.peek(10).unwrap().len(), 1, "explicit refusal creates no second queue row");
}

/// Communication contract v2, P3.7 (cas-ee68): a spawn brief is stored on
/// the pre-assigned task before the worker is queued, and the receipt
/// says so. A brief without a task is refused, since nothing would carry
/// it to the worker before task start.
#[tokio::test]
async fn ct2_p3_spawn_brief_is_stored_on_the_preassigned_task() {
    use cas_types::Task;
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().expect("temp project");
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();
    let focus = "visible chunks first";
    std::fs::write(cas_root.join("config.toml"), format!("[factory]\nfocus_mode='{focus}'\n")).unwrap();
    std::fs::create_dir_all(temp.path().join("docs/qa")).unwrap();
    std::fs::write(temp.path().join("docs/qa/journeys.yaml"),
        "main_journeys: [save]\njourneys:\n- id: save\n  status: active\n").unwrap();
    let core = CasCore::with_daemon(cas_root.clone(), None, None);
    let task_store = core.open_task_store().expect("open task store");
    task_store.init().expect("init task store");
    task_store
        .add(&Task::new("cas-brief1".to_string(), "Fix the sweep".to_string()))
        .expect("add task");
    let mut theoretical = task_store.get("cas-brief1").unwrap();
    theoretical.labels = vec!["from-finding".into(), "reach:theoretical".into(), "severity:broken".into()];
    task_store.update(&theoretical).unwrap();
    let mut main = Task::new("cas-visible".into(), "Save fails for everyone".into());
    main.notes = "Repro: Save fails for the person using the main journey".into();
    main.labels = vec!["reach:main".into(), "severity:broken".into(), "journey:save".into(), "runtime-repro".into()];
    task_store.add(&main).unwrap();
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);

    let orphan: FactoryRequest = serde_json::from_value(serde_json::json!({
        "action": "spawn_workers",
        "count": 1,
        "cli": "claude",
        "spawn_brief": "Rebase onto the epic first."
    }))
    .expect("valid request");
    let refused = service
        .factory_spawn_workers(orphan)
        .await
        .expect_err("a brief needs a task to ride on");

    let request: FactoryRequest = serde_json::from_value(serde_json::json!({
        "action": "spawn_workers",
        "count": 1,
        "cli": "claude",
        "task_id": "cas-brief1",
        "spawn_brief": "Rebase onto the epic first; tests are part of the task."
    }))
    .expect("valid spawn request");
    let response = service
        .factory_spawn_workers(request)
        .await
        .expect("queue worker spawn");
    let text = response
        .content
        .into_iter()
        .filter_map(|content| match content {
            rmcp::model::ContentBlock::Text(text) => Some(text.text),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("Supervisor brief: stored on cas-brief1"), "{text}");
    assert!(text.contains(&main.id), "{text}");
    let prompt = Application::worker_spawn_prompt(
        &cas_root, "worker-1", "cas-brief1", "Fix the sweep", cas_mux::SupervisorCli::Claude, None,
    );
    assert!(prompt.contains(focus), "{prompt}");
    let notes = task_store.get("cas-brief1").expect("task").notes;
    assert!(
        notes.contains("📌 SPAWN BRIEF Rebase onto the epic first; tests are part of the task."),
        "{notes}"
    );

    // cas-5bf1: a compliant brief carries no testing-policy warning; one that
    // asks for message-text assertions and a test per item warns with the
    // rules' codes and is still delivered.
    assert!(crate::gates::codes_in(&text).iter().all(|code| !matches!(*code, "N-106" | "N-107")), "{text}");
    task_store
        .add(&Task::new("cas-brief2".to_string(), "Fix the other sweep".to_string()))
        .expect("add second task");
    let asking: FactoryRequest = serde_json::from_value(serde_json::json!({
        "action": "spawn_workers",
        "count": 1,
        "cli": "claude",
        "task_id": "cas-brief2",
        "spawn_brief": "Add a failing-first test per item and assert the PENDING message names the workflow."
    }))
    .expect("valid spawn request");
    let warned = service.factory_spawn_workers(asking).await.expect("a warning never refuses");
    let warned = warned
        .content
        .into_iter()
        .filter_map(|content| match content {
            rmcp::model::ContentBlock::Text(text) => Some(text.text),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let codes = crate::gates::codes_in(&warned);
    assert!(codes.contains(&"N-106") && codes.contains(&"N-107"), "{warned}");
    assert!(task_store.get("cas-brief2").expect("task").notes.contains("SPAWN BRIEF"), "the brief is still delivered");
    // The same detector serves request_changes reasons and acceptance criteria.
    for (text, expected) in [
        ("Assert the error message text says the branch is stale.", vec!["N-106"]),
        ("One test each for the three findings.", vec!["N-107"]),
        ("The PENDING message must name the workflow.", vec!["N-106"]),
        ("Add one test per item without changing production code.", vec!["N-107"]),
        ("Assert the error message contains the workflow name, not just its code.", vec!["N-106"]),
        ("Don't add a test per item.", vec![]),
        ("Extend one existing test; assert behaviour, ids or codes; no message/text assertions; failing-first.", vec![]),
    ] {
        assert_eq!(crate::task_assignment::test_policy_warnings(text), expected, "{text}");
    }
}

/// cas-fc54: staffing production work the worker guards refuse warns on spawn, create,
/// assignment and transfer, and is never refused. Ordinary work and prohibitions stay quiet.
#[tokio::test]
async fn staffing_privileged_production_work_warns_the_supervisor() {
    use cas_types::{Agent, AgentRole, Task};
    use rmcp::handler::server::wrapper::Parameters;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_SESSION_ID", "privileged-staffing");
    env.set("CAS_AGENT_ROLE", "supervisor");
    let temp = tempfile::tempdir().expect("temp project");
    let cas_root = crate::store::init_cas_dir(temp.path()).unwrap();
    let core = CasCore::with_daemon(cas_root.clone(), None, None);
    let task_store = core.open_task_store().expect("open task store");
    task_store.init().expect("init task store");
    let agents = crate::store::open_agent_store(&cas_root).unwrap();
    let register = |id: &str, name: &str, role: AgentRole| {
        let mut agent = Agent::new(id.into(), name.into());
        agent.role = role;
        agents.register(&agent).unwrap();
    };
    register("privileged-staffing", "calm-owl-1", AgentRole::Supervisor);
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let warns = |response: rmcp::model::CallToolResult| {
        assert_ne!(response.is_error, Some(true), "a warning never refuses: {response:?}");
        let text = response.content.into_iter().filter_map(|content| match content {
            rmcp::model::ContentBlock::Text(text) => Some(text.text),
            _ => None,
        }).collect::<Vec<_>>().join("\n");
        crate::gates::codes_in(&text).contains(&"N-118")
    };

    let incident = "Production rollout: Vercel promotion and Neon primary migration";
    let ordinary = "Add a migration for the local store and fix vercel.json parsing";
    for (index, (title, brief, expected)) in [
        (incident, "Start with the notes.", true),
        ("Finish the rollout", "Run `vercel env pull` first.", true),
        ("Finish the rollout", "Apply the pending migrations to the production database.", true),
        ("Finish the rollout", "Call mcp__vercel__deploy when green.", true),
        (ordinary, "Test it on your own Neon copy.", false),
        (ordinary, "No Vercel promotion, production migration or credentials.", false),
    ].into_iter().enumerate() {
        let id = format!("cas-priv{index}");
        task_store.add(&Task::new(id.clone(), title.into())).unwrap();
        let request = serde_json::from_value(serde_json::json!({
            "action": "spawn_workers", "count": 1, "cli": "claude", "task_id": id, "spawn_brief": brief,
        })).unwrap();
        assert_eq!(warns(service.factory_spawn_workers(request).await.unwrap()), expected, "{title}: {brief}");
    }

    // A worker owns one task, so every step staffs a fresh one.
    for (row, title, expected) in [("quiet", incident, true), ("swift", ordinary, false)] {
        let [created, assigned, moved] = ["wren", "hawk", "otter"].map(|name| format!("{row}-{name}-12"));
        for worker in [&created, &assigned, &moved] {
            register(worker, worker, AgentRole::Worker);
        }
        let id = format!("cas-assign-{row}");
        task_store.add(&Task::new(id.clone(), title.into())).unwrap();
        for request in [
            serde_json::json!({"action": "create", "title": title, "risk": "none", "confirm_warning": true, "assignee": created}),
            serde_json::json!({"action": "update", "id": id, "assignee": assigned}),
            serde_json::json!({"action": "transfer", "id": id, "to_agent": moved, "supervisor_override": true, "reason": "fixture"}),
        ] {
            let response = service.task(Parameters(serde_json::from_value(request.clone()).unwrap())).await.unwrap();
            assert_eq!(warns(response), expected, "{request}");
        }
    }
    let own = service.task(Parameters(serde_json::from_value(serde_json::json!({
        "action": "create", "title": incident, "risk": "none", "confirm_warning": true, "assignee": "calm-owl-1",
    })).unwrap())).await.unwrap();
    assert!(!warns(own), "a supervisor may own privileged work");
}

/// GH #257: spawning is another planning write moment. Its ordinary queue
/// receipt must carry a matching project memory, not require a separate
/// pull/search after the worker request was already made.
#[tokio::test]
async fn spawn_response_surfaces_related_recall_for_active_epic_cas_0efb() {
    use cas_types::{Entry, Task, TaskType};
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_SESSION_ID", "spawn-recall");

    let temp = tempfile::tempdir().expect("temp project");
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    let task_store = core.open_task_store().expect("open task store");
    task_store.init().expect("init task store");

    let mut epic = Task::new(
        "cas-spawn-recall".to_string(),
        "Deploy timeline work".to_string(),
    );
    epic.task_type = TaskType::Epic;
    epic.description = "Coordinate the timeline deployment milestone.".to_string();
    task_store.add(&epic).expect("add epic");
    core.open_search_index()
        .expect("open search index")
        .index_task(&epic)
        .expect("index epic");

    let mut memory = Entry::new(
        "m-spawn-recall".to_string(),
        "Timeline deployment already has a verified rollout plan.".to_string(),
    );
    memory.title = Some("Reuse timeline rollout plan".to_string());
    core.open_store()
        .expect("open memory store")
        .add(&memory)
        .expect("add memory");
    core.open_search_index()
        .expect("open search index")
        .index_entry(&memory)
        .expect("index memory");

    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let request: FactoryRequest = serde_json::from_value(serde_json::json!({
        "action": "spawn_workers",
        "count": 1,
        "cli": "claude"
    }))
    .expect("valid spawn request");

    let response = service
        .factory_spawn_workers(request)
        .await
        .expect("queue worker spawn");
    let text = response
        .content
        .into_iter()
        .filter_map(|content| match content {
            rmcp::model::ContentBlock::Text(text) => Some(text.text),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");

    let repeated = service.factory_spawn_workers(serde_json::from_value(serde_json::json!({
        "action": "spawn_workers", "count": 1, "cli": "claude"
    })).unwrap()).await.expect("repeat spawn");
    let repeated = repeated.content.into_iter().filter_map(|content| match content {
        rmcp::model::ContentBlock::Text(text) => Some(text.text), _ => None,
    }).collect::<Vec<_>>().join("\n");
    assert!(!repeated.contains("m-spawn-recall"), "repeated spawn memory: {repeated}");
    assert!(text.contains("Related prior context:"), "{text}");
    assert!(text.contains("m-spawn-recall"), "{text}");
    assert!(text.contains("Reuse timeline rollout plan"), "{text}");
    assert!(text.contains("NON-ISOLATED SHARED-CHECKOUT RISK"), "{text}");
    assert!(text.contains("foreign factory branch"), "{text}");
    assert!(text.contains("graft"), "{text}");
    assert!(text.contains("SKILL.md"), "{text}");
    assert!(text.contains("Prefer isolate=true"), "{text}");
}
