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
    std::fs::write(cas.join("config.toml"), "[project]\ncanonical_id = \"ready-fixture\"\n[factory]\nmax_workers = 1\nepic_base_branch = \"staging\"\n").unwrap();
    let stores = DirectorStores::open(&cas).unwrap();
    let mut ready = Task::new("cas-unlanded".into(), "Unlanded".into());
    let mut delivered = Task::new("cas-landed".into(), "Already delivered".into());
    delivered.priority = cas_types::Priority(0);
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

    let mut pinned = Task::new("cas-pinned".into(), "Missing target".into());
    pinned.priority = cas_types::Priority(0);
    pinned.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:ready-fixture".into(), target_branch: "epic/missing".into(),
    });
    pinned.deliverables.factory_branch_anchor = ready.deliverables.factory_branch_anchor.clone();
    stores.task_store.add(&pinned).unwrap();
    let plan = cas_workflow::start_advice::staffing_plan(&cas, &[delivered.id, pinned.id, ready.id, outside_focus.id]).unwrap();
    assert_eq!(plan.start.len(), 1, "{plan:?}");
    assert_eq!(plan.start[0].0, "cas-unlanded");
    assert!(plan.waits.iter().any(|(id, _, why)| id == "cas-landed" && why.contains("merged")));
    assert!(plan.waits.iter().any(|(id, _, why)| id == "cas-pinned" && why.contains("epic/missing")));
    assert!(plan.waits.iter().any(|(id, on, _)| id == "cas-backlog" && on == "capacity"));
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
    let plan = cas_workflow::start_advice::staffing_plan(&cas, &["cas-delivered".into()]).unwrap();
    assert!(plan.start.is_empty());
    assert!(plan.waits[0].2.contains("factory/delivered"), "{plan:?}");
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

    let mut supervisor = Agent::new_with_role(
        "fixture-supervisor".into(), "fixture-supervisor".into(), AgentRole::Supervisor,
    );
    supervisor.factory_session = Some("fixture-session".into());
    agents.register(&supervisor).unwrap();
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

    use crate::ui::factory::app::render_and_ops::epic_workers::{
        CrashCleanup, WorkerRetirement, assign_task_to_new_worker, crash_cleanup_io,
        settle_retired_worker_bindings_reporting,
    };
    use crate::worktree::{WorktreeConfig, WorktreeManager};
    use cas_types::{AgentStatus, FactoryBranchStart, WorkTarget};

    let mut supervisor_agent = agents.get("fixture-supervisor").unwrap();
    supervisor_agent.factory_session = Some("fixture-session".into());
    agents.register(&supervisor_agent).unwrap();

    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git")
            .current_dir(project.path())
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let anchor = delivery.deliverables.factory_branch_anchor.clone().unwrap();
    let base = git(&["rev-parse", "origin/main"]);
    let bare = project.path().join("origin.git");
    let repair_branch = "factory/proud-hound-30-cas-repair";
    let blocked_branch = "factory/proud-hound-30-cas-blocked";
    let start_blocked_branch = "factory/crashed-hound-cas-start-blocked";
    git(&[
        "push",
        bare.to_str().unwrap(),
        &format!("{anchor}:refs/heads/{repair_branch}"),
        &format!("{anchor}:refs/heads/{blocked_branch}"),
    ]);
    let target = WorkTarget {
        repo_selector: "project:pending-fixture".into(),
        target_branch: "main".into(),
    };

    // Negative control: a park at its own start base holds no pending delivery.
    let reused = tasks.get("cas-reused").unwrap();
    assert!(
        crate::pending_delivery::pending_delivery(&cas, tasks.as_ref(), &reused).is_none(),
        "start base must never count as a pending delivery"
    );

    // Prepare a Blocked start-only open-PR sibling for unexpected worker death
    // + merge/reconciliation coverage, and reuse existing `cas-start-queued`
    // for graceful shutdown + request_changes -> reassignment.
    git(&["switch", "-c", "tmp/cas-start-blocked", &base]);
    git(&["commit", "--allow-empty", "-m", "cas-start-blocked"]);
    let start_blocked_tip = git(&["rev-parse", "HEAD"]);
    git(&["switch", "main"]);
    git(&[
        "push",
        bare.to_str().unwrap(),
        &format!("{start_blocked_tip}:refs/heads/{start_blocked_branch}"),
    ]);
    git(&[
        "update-ref",
        &format!("refs/remotes/origin/{start_blocked_branch}"),
        &start_blocked_tip,
    ]);
    let mut open_prs = crate::cloud::peers_detail::local_open_prs(&cas);
    let queued_tip = open_prs
        .iter()
        .find(|pr| pr.branch == "factory/worker-cas-start-queued")
        .expect("fixture open PR for cas-start-queued")
        .head_sha
        .clone();
    open_prs.push(crate::cloud::peers_detail::PeerPr {
        url: None,
        head_sha: start_blocked_tip.clone(),
        branch: start_blocked_branch.into(),
        number: 12,
        state: "OPEN".into(),
        in_merge_queue: false,
    });
    crate::cloud::peers_detail::save_pr_snapshot(&cas, open_prs, Utc::now());

    // Push cas-start-queued's branch to bare origin so remote ref & parked merge
    // resolution match a real pushed start-only PR branch.
    git(&[
        "push",
        bare.to_str().unwrap(),
        &format!("{queued_tip}:refs/heads/factory/worker-cas-start-queued"),
    ]);

    let mut repair = Task::new("cas-repair".into(), "Mid-repair parked delivery".into());
    repair.status = TaskStatus::InProgress;
    repair.assignee = Some("proud-hound-30".into());
    repair.deliverables.work_target = Some(target.clone());
    repair.deliverables.merge_conflicted = true;
    repair.deliverables.factory_branch_start = Some(FactoryBranchStart {
        work_target: target.clone(),
        assignee: "proud-hound-30".into(),
        branch: repair_branch.into(),
        base_sha: base.clone(),
    });
    repair.deliverables.record_park(Some(repair_branch), Some(&anchor), Some("proud-hound-30"));
    tasks.add(&repair).unwrap();
    tasks
        .add_dependency(&Dependency::new(
            repair.id.clone(),
            "cas-active".into(),
            DependencyType::ParentChild,
        ))
        .unwrap();

    let mut blocked_repair = Task::new("cas-blocked-repair".into(), "Blocked mid-repair delivery".into());
    blocked_repair.status = TaskStatus::Blocked;
    blocked_repair.assignee = Some("proud-hound-30".into());
    blocked_repair.deliverables.work_target = Some(target.clone());
    blocked_repair.deliverables.factory_branch_start = Some(FactoryBranchStart {
        work_target: target.clone(),
        assignee: "proud-hound-30".into(),
        branch: blocked_branch.into(),
        base_sha: base.clone(),
    });
    blocked_repair
        .deliverables
        .record_park(Some(blocked_branch), Some(&anchor), Some("proud-hound-30"));
    tasks.add(&blocked_repair).unwrap();
    tasks
        .add_dependency(&Dependency::new(
            blocked_repair.id.clone(),
            "cas-active".into(),
            DependencyType::ParentChild,
        ))
        .unwrap();
    tasks
        .patch_execution_state(
            &blocked_repair.id,
            &json!({"blocked_hold": {"reason": "repair paused", "who": "proud-hound-30-session", "when": "2026-12-23T00:00:00Z"}}),
        )
        .unwrap();

    let mut ordinary = Task::new("cas-ordinary".into(), "Ordinary in-progress task".into());
    ordinary.status = TaskStatus::InProgress;
    ordinary.assignee = Some("proud-hound-30".into());
    tasks.add(&ordinary).unwrap();
    tasks
        .add_dependency(&Dependency::new(
            ordinary.id.clone(),
            "cas-active".into(),
            DependencyType::ParentChild,
        ))
        .unwrap();

    let mut manager = WorktreeManager::new(
        project.path(),
        WorktreeConfig {
            enabled: true,
            base_path: cas.join("worktrees").to_string_lossy().into_owned(),
            branch_prefix: "factory/".into(),
            auto_merge: false,
            cleanup_on_close: false,
            promote_entries_on_merge: false,
        },
    )
    .unwrap();
    let worker_wt = manager.create_for_worker("proud-hound-30").unwrap();
    let mut worker = Agent::new_with_role(
        "proud-hound-30-session".into(),
        "proud-hound-30".into(),
        AgentRole::Worker,
    );
    worker.factory_session = Some("fixture-session".into());
    worker.pid = Some(u32::MAX - 1);
    cas_runtime::process_liveness::stamp_pid_fingerprint(&mut worker, u32::MAX - 1);
    worker
        .metadata
        .insert("clone_path".into(), worker_wt.path.display().to_string());
    agents.register(&worker).unwrap();
    for id in [&repair.id, &ordinary.id] {
        assert!(agents.try_claim(id, &worker.id, 600, Some("work")).unwrap().is_success());
    }

    let held = agents.graceful_shutdown(&worker.id).unwrap();
    assert_eq!(agents.get(&worker.id).unwrap().status, AgentStatus::Shutdown);
    assert!(agents.get_lease(&repair.id).unwrap().is_none());
    assert!(agents.get_lease(&ordinary.id).unwrap().is_none());
    let retired = agents.get(&worker.id).unwrap();
    let settlement = settle_retired_worker_bindings_reporting(
        &cas,
        agents.as_ref(),
        &retired,
        &held,
        WorkerRetirement::Shutdown,
    );
    assert_eq!(settlement.released_task_ids, vec![ordinary.id.clone()]);
    assert_eq!(
        settlement.preserved_delivery_task_ids,
        vec!["cas-blocked-repair".to_string(), "cas-repair".to_string()]
    );

    let after_repair = tasks.get(&repair.id).unwrap();
    assert_eq!(after_repair.status, TaskStatus::AwaitingMerge);
    assert_eq!(after_repair.assignee.as_deref(), Some("proud-hound-30"));
    assert_eq!(after_repair.deliverables.parked_branch.as_deref(), Some(repair_branch));
    assert_eq!(after_repair.deliverables.factory_branch_anchor.as_deref(), Some(anchor.as_str()));
    let remote_tip = git(&["ls-remote", "--heads", "origin", &format!("refs/heads/{repair_branch}")]);
    assert_eq!(remote_tip.split_whitespace().next(), Some(anchor.as_str()));

    let cleanup = crash_cleanup_io(&CrashCleanup {
        cas_dir: cas.clone(),
        factory_session: None,
        worker: "proud-hound-30".into(),
        worktree: manager.worker_removal_plan("proud-hound-30"),
    });
    assert!(cleanup.worktree.is_none());
    assert!(worker_wt.path.is_dir());

    let after_blocked = tasks.get(&blocked_repair.id).unwrap();
    assert_eq!(after_blocked.status, TaskStatus::AwaitingMerge);
    assert_eq!(after_blocked.assignee.as_deref(), Some("proud-hound-30"));
    assert_eq!(after_blocked.deliverables.parked_branch.as_deref(), Some(blocked_branch));
    assert_eq!(after_blocked.deliverables.factory_branch_anchor.as_deref(), Some(anchor.as_str()));
    let blocked_state = tasks.get_execution_state(&blocked_repair.id).unwrap().unwrap_or_default();
    assert!(blocked_state.get("blocked_hold").is_none());

    // Reuse the existing start-only open-PR fixture (`cas-start-queued`) under
    // its owning worker `worker`: graceful shutdown parks it to AwaitingMerge
    // with the exact verified branch+tip via record_park (no anchor replacement,
    // no start base, no verification bypass), keeps parked_delivery_for_worker
    // working, and lets request_changes -> spawn_workers reassign cleanly.
    let mut start_queued = tasks.get("cas-start-queued").unwrap();
    start_queued.status = TaskStatus::InProgress;
    start_queued.assignee = Some("worker".into());
    tasks.update(&start_queued).unwrap();
    let mut start_worker = Agent::new_with_role(
        "worker-session".into(),
        "worker".into(),
        AgentRole::Worker,
    );
    start_worker.factory_session = Some("fixture-session".into());
    start_worker.pid = Some(u32::MAX - 3);
    cas_runtime::process_liveness::stamp_pid_fingerprint(&mut start_worker, u32::MAX - 3);
    agents.register(&start_worker).unwrap();
    assert!(agents.try_claim("cas-start-queued", &start_worker.id, 600, Some("work")).unwrap().is_success());
    let start_held = agents.graceful_shutdown(&start_worker.id).unwrap();
    let retired_start_worker = agents.get(&start_worker.id).unwrap();
    let start_settlement = settle_retired_worker_bindings_reporting(
        &cas,
        agents.as_ref(),
        &retired_start_worker,
        &start_held,
        WorkerRetirement::Shutdown,
    );
    assert!(start_settlement.released_task_ids.is_empty(), "{start_settlement:?}");
    assert_eq!(start_settlement.preserved_delivery_task_ids, vec!["cas-start-queued".to_string()]);

    let parked_start = tasks.get("cas-start-queued").unwrap();
    assert_eq!(parked_start.status, TaskStatus::AwaitingMerge);
    assert_eq!(parked_start.assignee.as_deref(), Some("worker"));
    assert_eq!(parked_start.deliverables.factory_branch_anchor.as_deref(), Some(queued_tip.as_str()));
    assert_ne!(parked_start.deliverables.factory_branch_anchor.as_deref(), Some(base.as_str()));
    assert_eq!(
        parked_start.deliverables.parked_branch.as_deref(),
        Some("factory/worker-cas-start-queued")
    );
    assert!(parked_start.deliverables.green_merge_commit.is_none());
    let (resolved_parked, resolved_worker) =
        CasCore::with_daemon(cas.clone(), None, None).parked_delivery_for_worker("worker").unwrap();
    assert_eq!(resolved_parked.id, "cas-start-queued");
    assert_eq!(resolved_worker, "worker");

    // Spawn protection stays intact until the supervisor declines each delivery.
    for (id, branch) in [
        (repair.id.as_str(), repair_branch),
        ("cas-start-queued", "factory/worker-cas-start-queued"),
    ] {
        let blocked_spawn = serde_json::from_value(json!({
            "action": "spawn_workers", "task_id": id,
            "cli": "grok", "isolate": true, "worker_names": "repair-replacement"
        }))
        .unwrap();
        let error = service.factory_spawn_workers_in(&context, blocked_spawn).await.unwrap_err();
        assert_eq!(error.code, rmcp::model::ErrorCode::INVALID_REQUEST);
        assert_eq!(
            error.data,
            Some(json!({"code": "delivery_awaiting_merge", "task_id": id, "branch": branch}))
        );
    }

    // Ready queue excludes preserved deliveries and includes the ordinary task.
    let ready_res = service
        .task(Parameters(serde_json::from_value(json!({
            "action": "ready", "epic": "cas-active"
        })).unwrap()))
        .await
        .unwrap();
    let ready_text: String = ready_res
        .content
        .iter()
        .filter_map(|item| item.as_text().map(|t| t.text.as_str()))
        .collect::<Vec<_>>()
        .join("\n");
    for id in [repair.id.as_str(), blocked_repair.id.as_str(), "cas-start-queued"] {
        assert!(!ready_text.contains(id), "{id} must stay out of ready queue: {ready_text}");
    }
    assert!(ready_text.contains(ordinary.id.as_str()));

    // Negative control: ordinary task with no parked delivery returned to Open + unassigned.
    let after_ordinary = tasks.get(&ordinary.id).unwrap();
    assert_eq!(after_ordinary.status, TaskStatus::Open);
    assert!(after_ordinary.assignee.is_none());

    // Store-level request_changes succeeds directly on the formerly-blocked anchored delivery.
    cas_store::request_changes_for_parked_delivery(
        &cas,
        &blocked_repair.id,
        "fixture-supervisor",
        "Resume blocked repair after worker shutdown",
    )
    .unwrap();
    assert_eq!(tasks.get(&blocked_repair.id).unwrap().status, TaskStatus::Open);

    // Start-only open-PR delivery (`cas-start-queued`) declines via request_changes
    // without deadlocking: tip moves to historical/declined anchors, pending_branch
    // clears, remote branch/tip survive, and replacement spawn + reassignment succeed.
    let decline_start = Parameters(serde_json::from_value(json!({
        "action": "request_changes", "id": "cas-start-queued",
        "reason": "Decline start-only open PR after shutdown and resume on replacement."
    })).unwrap());
    let response = service.task(decline_start).await.unwrap();
    assert_ne!(response.is_error, Some(true), "{response:?}");
    let declined_start = tasks.get("cas-start-queued").unwrap();
    assert_eq!(declined_start.status, TaskStatus::Open);
    assert!(declined_start.deliverables.factory_branch_anchor.is_none());
    assert!(declined_start.deliverables.parked_branch.is_none());
    assert!(declined_start.deliverables.historical_factory_branch_anchors.contains(&queued_tip));
    assert!(declined_start.deliverables.declined_factory_anchors().iter().any(|h| h == &queued_tip));
    assert!(crate::pending_delivery::pending_branch(&cas, tasks.as_ref(), &declined_start).is_none());
    let remote_start = git(&["ls-remote", "--heads", "origin", "refs/heads/factory/worker-cas-start-queued"]);
    assert_eq!(remote_start.split_whitespace().next(), Some(queued_tip.as_str()));
    let spawn_start = serde_json::from_value(json!({
        "action": "spawn_workers", "task_id": "cas-start-queued",
        "cli": "grok", "isolate": true, "worker_names": "rep-start-queued"
    }))
    .unwrap();
    assert_ne!(service.factory_spawn_workers_in(&context, spawn_start).await.unwrap().is_error, Some(true));
    assert!(assign_task_to_new_worker(&cas, "cas-start-queued", "rep-start-queued"));
    assert_eq!(tasks.get("cas-start-queued").unwrap().assignee.as_deref(), Some("rep-start-queued"));

    // Supervisor can decline and resume anchored repair without deadlocking, preserving the original branch/tip.
    let decline_repair = Parameters(serde_json::from_value(json!({
        "action": "request_changes", "id": repair.id,
        "reason": "Resume repair on a replacement worker while preserving prior commits."
    })).unwrap());
    let response = service.task(decline_repair).await.unwrap();
    assert_ne!(response.is_error, Some(true), "{response:?}");
    let declined_repair = tasks.get(&repair.id).unwrap();
    assert_eq!(declined_repair.status, TaskStatus::Open);
    assert!(declined_repair.deliverables.factory_branch_anchor.is_none());
    assert!(declined_repair.deliverables.parked_branch.is_none());
    assert!(declined_repair.deliverables.historical_factory_branch_anchors.contains(&anchor));
    let remote_tip_after = git(&["ls-remote", "--heads", "origin", &format!("refs/heads/{repair_branch}")]);
    assert_eq!(remote_tip_after.split_whitespace().next(), Some(anchor.as_str()));

    let resume_spawn = serde_json::from_value(json!({
        "action": "spawn_workers", "task_id": repair.id,
        "cli": "grok", "isolate": true, "worker_names": "repair-replacement"
    }))
    .unwrap();
    let response = service.factory_spawn_workers_in(&context, resume_spawn).await.unwrap();
    assert_ne!(response.is_error, Some(true), "{response:?}");
    let queued = queue.peek(10).unwrap();
    assert!(queued.iter().any(|item| item.task_id.as_deref() == Some(repair.id.as_str())));
    assert!(assign_task_to_new_worker(&cas, &repair.id, "repair-replacement"));
    let reassigned = tasks.get(&repair.id).unwrap();
    assert_eq!(reassigned.assignee.as_deref(), Some("repair-replacement"));
    assert_eq!(reassigned.status, TaskStatus::Open);
    assert!(reassigned.deliverables.historical_factory_branch_anchors.contains(&anchor));

    // Unexpected worker death (`recover_worker_vanished`) covering a Blocked
    // start-only open-PR task AND an ordinary Blocked task without a delivery:
    // - Blocked start-only open-PR moves to AwaitingMerge via record_park with
    //   blocked_hold cleared, listed in preserved_delivery_task_ids (NOT
    //   recovered_task_ids), and the <worker-died> relay reports request_changes.
    // - Ordinary Blocked stays Blocked untouched.
    // - Once the PR merges into main, reconcile_contained recognizes it as
    //   contained on main and preserves ordinary verification gates (does not
    //   silently close unverified).
    let mut start_blocked = Task::new("cas-start-blocked".into(), "Blocked start-only open PR".into());
    start_blocked.status = TaskStatus::Blocked;
    start_blocked.assignee = Some("crashed-hound".into());
    start_blocked.deliverables.work_target = Some(target.clone());
    start_blocked.deliverables.factory_branch_start = Some(FactoryBranchStart {
        work_target: target.clone(),
        assignee: "crashed-hound".into(),
        branch: start_blocked_branch.into(),
        base_sha: base.clone(),
    });
    tasks.add(&start_blocked).unwrap();
    tasks
        .add_dependency(&Dependency::new(
            start_blocked.id.clone(),
            "cas-active".into(),
            DependencyType::ParentChild,
        ))
        .unwrap();
    tasks
        .patch_execution_state(
            &start_blocked.id,
            &json!({"blocked_hold": {"reason": "blocked mid-repair", "who": "crashed-hound-session", "when": "2026-12-23T00:00:00Z"}}),
        )
        .unwrap();

    let mut plain_blocked = Task::new("cas-plain-blocked".into(), "Ordinary blocked task".into());
    plain_blocked.status = TaskStatus::Blocked;
    plain_blocked.assignee = Some("crashed-hound".into());
    tasks.add(&plain_blocked).unwrap();

    let mut crashed = Agent::new_with_role(
        "crashed-hound-session".into(),
        "crashed-hound".into(),
        AgentRole::Worker,
    );
    crashed.factory_session = Some("fixture-session".into());
    crashed.pid = Some(u32::MAX - 2);
    cas_runtime::process_liveness::stamp_pid_fingerprint(&mut crashed, u32::MAX - 2);
    agents.register(&crashed).unwrap();

    let crash_summary = crate::mcp::tools::service::orphan_recovery::recover_worker_vanished(
        &cas,
        agents.as_ref(),
        &crashed,
        &[start_blocked.id.clone(), plain_blocked.id.clone()],
        "unexpected PTY exit",
    );
    assert!(crash_summary.recovered_task_ids.is_empty(), "{crash_summary:?}");
    assert_eq!(crash_summary.preserved_delivery_task_ids, vec![start_blocked.id.clone()]);
    let crashed_after = tasks.get(&start_blocked.id).unwrap();
    assert_eq!(crashed_after.status, TaskStatus::AwaitingMerge);
    assert_eq!(
        crashed_after.deliverables.factory_branch_anchor.as_deref(),
        Some(start_blocked_tip.as_str())
    );
    assert_eq!(
        crashed_after.deliverables.parked_branch.as_deref(),
        Some(start_blocked_branch)
    );
    let crashed_state = tasks.get_execution_state(&start_blocked.id).unwrap().unwrap_or_default();
    assert!(crashed_state.get("blocked_hold").is_none());
    assert_eq!(tasks.get(&plain_blocked.id).unwrap().status, TaskStatus::Blocked);

    let prompts = crate::store::open_prompt_queue_store(&cas).unwrap().peek_all(50).unwrap();
    let died_prompt = prompts
        .iter()
        .find(|row| row.prompt.contains("crashed-hound"))
        .expect("worker_died prompt enqueued");
    let envelope = crate::prompt_revalidation::parse_worker_died_envelope(&died_prompt.prompt)
        .expect("worker_died envelope parses");
    assert!(envelope.recovered_tasks.is_empty(), "{}", died_prompt.prompt);
    assert_eq!(envelope.preserved_delivery_tasks, vec![start_blocked.id.clone()]);
    assert!(!died_prompt.prompt.contains("Re-assign them or respawn a worker"), "{}", died_prompt.prompt);
    assert!(died_prompt.prompt.contains("task action=request_changes"), "{}", died_prompt.prompt);

    // Merge / reconciliation path on the crashed start-only open-PR delivery:
    // after its tip lands on main, ready_delivery_contained detects containment
    // and reconcile_contained runs through ordinary verification gates rather
    // than skipping an anchorless row or silently closing unverified.
    git(&["update-ref", "refs/heads/main", &start_blocked_tip]);
    git(&["update-ref", "refs/remotes/origin/main", &start_blocked_tip]);
    assert!(
        crate::factory_delivery_wake::ready_delivery_contained(&cas, tasks.as_ref(), &crashed_after),
        "merged start-only AwaitingMerge delivery must be recognized as contained on main"
    );
    crate::factory_delivery_wake::reconcile_contained(&cas, "fixture-session").await.unwrap();
    let reconciled = tasks.get(&start_blocked.id).unwrap();
    assert_eq!(
        reconciled.status,
        TaskStatus::AwaitingMerge,
        "reconcile_contained must preserve ordinary verification gates (no unverified auto-close)"
    );
    assert_eq!(
        reconciled.deliverables.factory_branch_anchor.as_deref(),
        Some(start_blocked_tip.as_str())
    );
    assert_eq!(
        reconciled.deliverables.parked_branch.as_deref(),
        Some(start_blocked_branch)
    );
    let post_reconcile_dispatch =
        cas_store::get_latest_verification_dispatch(&cas, &start_blocked.id).unwrap();
    let post_reconcile_notice = crate::store::open_prompt_queue_store(&cas)
        .unwrap()
        .peek_all(50)
        .unwrap()
        .into_iter()
        .any(|row| {
            row.prompt.contains(&start_blocked.id)
                && (row.prompt.contains("Cassy's close is held")
                    || row.source.contains("post_merge_close_recovery"))
        });
    assert!(
        post_reconcile_dispatch.is_some() || post_reconcile_notice,
        "reconcile_contained must actively drive ordinary verification/close gates for the parked start-only delivery"
    );
}
