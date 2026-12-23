//! From `cas-cli/tests/factory_app/pending_delivery.rs`; these tests need the installed program.

use cas_store::TaskStore;
use cas_types::{Dependency, DependencyType, Task, TaskStatus, TaskType};
use chrono::Utc;
use crate::ui::factory::director::DirectorStores;
use serde_json::json;

pub fn active_ready_epic(stores: &DirectorStores, task_id: &str) {
    let mut epic = Task::new("cas-active".into(), "Active work".into());
    epic.task_type = TaskType::Epic;
    epic.status = TaskStatus::InProgress;
    stores.task_store.add(&epic).unwrap();
    stores.task_store.add_dependency(&Dependency::new(
        task_id.into(), epic.id, DependencyType::ParentChild,
    )).unwrap();
}


#[cfg(unix)]
pub fn pending_delivery_fixture(env: &mut crate::test_env_guard::TestEnvGuard) -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt;

    let project = tempfile::tempdir().unwrap();
    let repo = project.path();
    let bare = repo.join("origin.git");
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git").current_dir(repo).args(args).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "--bare", "origin.git"]);
    git(&["init", "-b", "main"]);
    git(&["config", "user.name", "Fixture"]);
    git(&["config", "user.email", "fixture@example.invalid"]);
    let slug = format!("fixture/delivery-{}", repo.file_name().unwrap().to_str().unwrap());
    let url = format!("https://github.com/{slug}");
    git(&["config", &format!("url.{}.insteadOf", bare.display()), &url]);
    git(&["remote", "add", "origin", &url]);
    git(&["commit", "--allow-empty", "-m", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    git(&["push", "origin", "main"]);
    git(&["switch", "-c", "factory/local-only"]);
    git(&["commit", "--allow-empty", "-m", "delivery"]);
    let anchor = git(&["rev-parse", "HEAD"]);
    git(&["push", bare.to_str().unwrap(), "HEAD:refs/heads/factory/delivered", "HEAD:refs/heads/factory/reused"]);
    git(&["update-ref", "refs/remotes/origin/factory/local-only", &anchor]);

    let cas = crate::store::init_cas_dir(repo).unwrap();
    std::fs::write(cas.join("config.toml"), "[project]\ncanonical_id = \"pending-fixture\"\n").unwrap();
    let store = crate::store::open_task_store(&cas).unwrap();
    store.init().unwrap();
    let stores = DirectorStores::open(&cas).unwrap();
    for (id, branch, tip) in [
        ("cas-delivered", "factory/delivered", &anchor),
        ("cas-open-pr", "factory/open-pr", &anchor),
        ("cas-queued-pr", "factory/queued-pr", &anchor),
        ("cas-local-only", "factory/local-only", &anchor),
        ("cas-reused", "factory/reused", &base),
    ] {
        let mut task = Task::new(id.into(), id.into());
        task.deliverables.record_park(Some(branch), Some(tip), None);
        if id == "cas-reused" {
            // A reused lane parked at its own start base holds no delivery.
            task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
                work_target: cas_types::WorkTarget { repo_selector: "project:fixture".into(), target_branch: "main".into() },
                assignee: "worker".into(), branch: branch.into(), base_sha: base.clone(),
            });
        }
        store.add(&task).unwrap();
        if id == "cas-delivered" {
            active_ready_epic(&stores, id);
        } else {
            store.add_dependency(&Dependency::new(id.into(), "cas-active".into(), DependencyType::ParentChild)).unwrap();
        }
    }

    // Rows that recorded only their start. A tip is submitted once an open PR
    // carries it or main contains it; a pushed branch alone is resumable work.
    let selector = "project:pending-fixture".to_string();
    let tip = |name: &str| {
        git(&["switch", "-c", &format!("tmp/{name}"), &base]);
        git(&["commit", "--allow-empty", "-m", name]);
        git(&["rev-parse", "HEAD"])
    };
    let mut queued_tip = String::new();
    for id in ["cas-start-queued", "cas-start-merged", "cas-start-unsubmitted"] {
        let branch = format!("factory/worker-{id}");
        let sha = tip(id);
        git(&["update-ref", &format!("refs/remotes/origin/{branch}"), &sha]);
        match id {
            "cas-start-queued" => queued_tip = sha,
            "cas-start-merged" => { git(&["update-ref", "refs/heads/main", &sha]); }
            _ => {}
        }
        let target = cas_types::WorkTarget { repo_selector: selector.clone(), target_branch: "main".into() };
        let mut task = Task::new(id.into(), id.into());
        task.deliverables.work_target = Some(target.clone());
        task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: target, assignee: "worker".into(), branch, base_sha: base.clone(),
        });
        store.add(&task).unwrap();
        store.add_dependency(&Dependency::new(id.into(), "cas-active".into(), DependencyType::ParentChild)).unwrap();
    }
    crate::cloud::peers_detail::save_pr_snapshot(&cas, vec![crate::cloud::peers_detail::PeerPr {
        url: None, head_sha: queued_tip, branch: "factory/worker-cas-start-queued".into(),
        number: 3, state: "OPEN".into(), in_merge_queue: true,
    }], Utc::now());

    let pulls: Vec<_> = [(1, "factory/open-pr", false), (2, "factory/queued-pr", true)]
        .into_iter().map(|(number, branch, queued)| json!({
            "number": number, "headRefName": branch, "headRefOid": anchor,
            "isInMergeQueue": queued, "updatedAt": "2026-01-01T00:00:00Z",
        })).collect();
    let response = json!({"data": {"repository": {"pullRequests": {"nodes": pulls}}}});
    let gh = repo.join("gh-fixture");
    std::fs::write(&gh, format!("#!/bin/sh\ncase \"$1 $2\" in\n'repo view') printf '%s\\n' '{{\"nameWithOwner\":\"{slug}\"}}';;\n'api graphql') printf '%s\\n' '{response}';;\n*) exit 1;;\nesac\n")).unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    env.set(crate::github_issue_attach::GH_BIN_ENV, gh);
    project
}

#[test]
fn task_ready_omits_contained_delivery_cas_cc6b() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let project = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git").current_dir(project.path()).args(args).output().unwrap();
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-b", "main"]);
    git(&["config", "user.name", "Fixture"]);
    git(&["config", "user.email", "fixture@example.test"]);
    git(&["commit", "--allow-empty", "-m", "Base"]);
    git(&["branch", "epic/retired"]);
    git(&["switch", "-c", "staging"]);
    git(&["commit", "--allow-empty", "-m", "Squash merged delivery"]);
    let merged = git(&["rev-parse", "HEAD"]);
    git(&["switch", "-c", "factory/unlanded", "main"]);
    git(&["commit", "--allow-empty", "-m", "Unlanded delivery"]);
    let unlanded = git(&["rev-parse", "HEAD"]);

    let cas = crate::store::init_cas_dir(project.path()).unwrap();
    std::fs::write(cas.join("config.toml"), "[project]\ncanonical_id = \"ready-fixture\"\n[factory]\nepic_base_branch = \"staging\"\n").unwrap();
    let stores = DirectorStores::open(&cas).unwrap();
    let mut ready = Task::new("cas-unlanded".into(), "Unlanded".into());
    let mut delivered = Task::new("cas-landed".into(), "Already delivered".into());
    delivered.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:ready-fixture".into(), target_branch: "epic/retired".into(),
    });
    delivered.deliverables.delivery_pr_merge_commit = Some(merged);
    ready.deliverables.factory_branch_anchor = Some(unlanded);
    let outside_focus = Task::new("cas-backlog".into(), "Outside the staffing scope".into());
    // Parked at its own start base: that commit is on trunk, but no work landed.
    let mut empty_park = Task::new("cas-empty-park".into(), "Parked without commits".into());
    let base = git(&["rev-parse", "main"]);
    empty_park.deliverables.factory_branch_anchor = Some(base.clone());
    empty_park.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target: cas_types::WorkTarget { repo_selector: "project:ready-fixture".into(), target_branch: "staging".into() },
        assignee: "worker".into(), branch: "factory/empty".into(), base_sha: base,
    });
    for task in [&ready, &delivered, &outside_focus, &empty_park] {
        stores.task_store.add(task).unwrap();
    }
    active_ready_epic(&stores, &ready.id);
    stores.task_store.add_dependency(&Dependency::new(delivered.id.clone(), "cas-active".into(), DependencyType::ParentChild)).unwrap();

    let core = crate::mcp::CasCore::with_daemon(cas.clone(), None, None);
    let result = tokio::runtime::Runtime::new().unwrap().block_on(core.cas_task_ready(
        rmcp::handler::server::wrapper::Parameters(serde_json::from_value(json!({ "limit": 100 })).unwrap()),
    )).unwrap();
    let text = &result.content[0].as_text().unwrap().text;
    let listed = [&ready, &delivered, &outside_focus, &empty_park].into_iter().filter(|task| text.contains(task.id.as_str())).count();
    assert!(!text.contains(delivered.id.as_str()));
    assert_eq!(listed, 3);
}

#[cfg(unix)]
#[tokio::test]
async fn pending_delivery_is_listed_for_merge_not_staffing() {
    use rmcp::handler::server::wrapper::Parameters;
    use crate::mcp::CasCore;
    use crate::mcp::tools::{TaskAvailableRequest, TaskListRequest, TaskReadyBlockedRequest};

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let project = pending_delivery_fixture(&mut env);
    let cas = project.path().join(".cas");
    let core = CasCore::with_daemon(cas.clone(), None, None);
    let ready: TaskReadyBlockedRequest = serde_json::from_value(json!({"epic": "cas-active"})).unwrap();
    let available: TaskAvailableRequest = serde_json::from_value(json!({})).unwrap();
    let pending: TaskListRequest = serde_json::from_value(json!({"status": "awaiting_merge"})).unwrap();
    let text = |result: rmcp::model::CallToolResult| {
        result.content.iter().filter_map(|item| item.as_text().map(|item| item.text.as_str())).collect::<Vec<_>>().join("\n")
    };
    let ready = text(core.cas_task_ready(Parameters(ready)).await.unwrap());
    let available = text(core.cas_tasks_available(Parameters(available)).await.unwrap());
    let pending = text(core.cas_task_list(Parameters(pending)).await.unwrap());
    let store = crate::store::open_task_store(&cas).unwrap();
    for id in ["cas-delivered", "cas-open-pr", "cas-queued-pr", "cas-start-queued"] {
        assert!(
            !ready.contains(id) && !available.contains(id) && pending.contains(id),
            "{id}: ready={} available={} pending={}", ready.contains(id), available.contains(id), pending.contains(id),
        );
        assert_eq!(store.get(id).unwrap().status, TaskStatus::Open);
    }
    assert!(!ready.contains("cas-start-merged") && !available.contains("cas-start-merged"));
    for id in ["cas-local-only", "cas-reused", "cas-start-unsubmitted"] {
        assert!(
            ready.contains(id) && available.contains(id) && !pending.contains(id),
            "{id}: ready={} available={} pending={}", ready.contains(id), available.contains(id), pending.contains(id),
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn pending_delivery_blocks_spawn_until_supervisor_declines_cas_b5b7() {
    use crate::mcp::{CasCore, CasService};
    use cas_types::{Agent, AgentRole};
    use rmcp::handler::server::wrapper::Parameters;

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_BUILD_GUARD", "off");
    let project = pending_delivery_fixture(&mut env);
    let cas = project.path().join(".cas");
    let tasks = crate::store::open_task_store(&cas).unwrap();
    let mut epic = tasks.get("cas-active").unwrap();
    epic.branch = Some("main".into());
    tasks.update(&epic).unwrap();
    let delivery = tasks.get("cas-delivered").unwrap();
    assert_eq!(delivery.status, TaskStatus::Open);
    assert!(delivery.assignee.is_none());
    let core = CasCore::with_daemon(cas.clone(), None, None);
    core.set_agent_id_for_testing("fixture-supervisor".into());
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let context = crate::ops::fleet::FleetContext::operator("fixture");
    for (id, branch) in [
        ("cas-delivered", "factory/delivered"),
        ("cas-queued-pr", "factory/queued-pr"),
        ("cas-start-queued", "factory/worker-cas-start-queued"),
    ] {
        let req = serde_json::from_value(json!({"action": "spawn_workers", "task_id": id})).unwrap();
        let error = service.factory_spawn_workers_in(&context, req).await.unwrap_err();
        assert_eq!(error.code, rmcp::model::ErrorCode::INVALID_REQUEST);
        assert_eq!(error.data, Some(json!({"code": "delivery_awaiting_merge", "task_id": id, "branch": branch})));
    }
    let req = serde_json::from_value(json!({"action": "spawn_workers", "task_id": "cas-start-merged"})).unwrap();
    let error = service.factory_spawn_workers_in(&context, req).await.unwrap_err();
    assert_eq!(error.data, Some(json!({"code": "delivery_already_merged", "task_id": "cas-start-merged"})));
    let queue = crate::store::open_spawn_queue_store(&cas).unwrap();
    let agents = crate::store::open_agent_store(&cas).unwrap();
    assert!(queue.peek(10).unwrap().is_empty());
    assert!(agents.list(None).unwrap().is_empty());

    agents.register(&Agent::new_with_role(
        "fixture-supervisor".into(), "fixture-supervisor".into(), AgentRole::Supervisor,
    )).unwrap();
    let decline = || Parameters(serde_json::from_value(json!({
        "action": "request_changes", "id": delivery.id,
        "reason": "Revise the delivery and preserve the prior commits."
    })).unwrap());
    env.set("CAS_AGENT_ROLE", "worker");
    let error = service.task(decline()).await.unwrap_err();
    assert_eq!(error.code, rmcp::model::ErrorCode::INVALID_PARAMS);
    assert_eq!(tasks.get(&delivery.id).unwrap().deliverables, delivery.deliverables);

    env.set("CAS_AGENT_ROLE", "supervisor");
    let response = service.task(decline()).await.unwrap();
    assert_ne!(response.is_error, Some(true), "{response:?}");
    let declined = tasks.get(&delivery.id).unwrap();
    assert_eq!(declined.status, TaskStatus::Open);
    assert!(declined.deliverables.factory_branch_anchor.is_none());
    assert!(declined.deliverables.parked_branch.is_none());

    let spawn = serde_json::from_value(json!({
        "action": "spawn_workers", "task_id": delivery.id,
        "cli": "grok", "isolate": true, "worker_names": "replacement"
    })).unwrap();
    let response = service.factory_spawn_workers_in(&context, spawn).await.unwrap();
    assert_ne!(response.is_error, Some(true), "{response:?}");
    let queued = queue.peek(10).unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].task_id.as_deref(), Some(delivery.id.as_str()));
}
