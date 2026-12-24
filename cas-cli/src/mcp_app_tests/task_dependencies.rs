//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/dependencies.rs` that need the `cas` application.

use cas_types::{Dependency, DependencyType, Task, TaskStatus, TaskType};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::ErrorCode;

use crate::mcp::CasCore;
use crate::mcp::tools::types::DependencyRequest;

#[tokio::test]
async fn parent_link_persists_live_epic_target_without_overwriting_explicit_lane_cas_edba() {
    use cas_types::WorkTarget;
    use tempfile::TempDir;

    let root = TempDir::new().unwrap();
    let core = CasCore::with_daemon(root.path().to_path_buf(), None, None);
    let store = core.open_task_store().unwrap();
    store.init().unwrap();

    let mut epic = Task::new("cas-edba-epic".into(), "target epic".into());
    epic.task_type = TaskType::Epic;
    epic.branch = Some("epic/live-target".into());
    epic.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:cas-edba".into(),
        target_branch: "main".into(),
    });
    store.add(&epic).unwrap();

    let mut inherited = Task::new("cas-edba-inherit".into(), "trunk child".into());
    inherited.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:cas-edba".into(),
        target_branch: "main".into(),
    });
    store.add(&inherited).unwrap();

    core.cas_task_dep_add(Parameters(DependencyRequest {
        from_id: inherited.id.clone(),
        to_id: epic.id.clone(),
        dep_type: "parent".into(),
    }))
    .await
    .expect("link trunk child to epic");
    assert_eq!(
        store
            .get(&inherited.id)
            .unwrap()
            .deliverables
            .work_target
            .unwrap()
            .target_branch,
        "epic/live-target",
        "the persisted close target must equal the branch merge selected"
    );

    let mut explicit = Task::new("cas-edba-explicit".into(), "release child".into());
    explicit.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:cas-edba".into(),
        target_branch: "release/operator-selected".into(),
    });
    store.add(&explicit).unwrap();
    core.cas_task_dep_add(Parameters(DependencyRequest {
        from_id: explicit.id.clone(),
        to_id: epic.id,
        dep_type: "parent".into(),
    }))
    .await
    .expect("link explicit child to epic");
    assert_eq!(
        store
            .get(&explicit.id)
            .unwrap()
            .deliverables
            .work_target
            .unwrap()
            .target_branch,
        "release/operator-selected",
        "an explicit non-default target remains task authority"
    );
}

/// cas-96ab: `dep_add` and `dep_remove` read `dep_type` the same way.
/// `dep_add` used to coerce `extracted` (and the hyphenated spellings
/// `dep_remove` accepts) to Blocks, so the edge it wrote was not the one
/// a matching `dep_remove` looked for.
#[tokio::test]
async fn dep_add_and_dep_remove_accept_the_same_dep_type_spellings_cas_96ab() {
    use tempfile::TempDir;

    let root = TempDir::new().unwrap();
    let core = CasCore::with_daemon(root.path().to_path_buf(), None, None);
    let store = core.open_task_store().unwrap();
    store.init().unwrap();
    for (spelling, expected) in [
        ("extracted", DependencyType::ExtractedFrom),
        ("extractedfrom", DependencyType::ExtractedFrom),
        ("extracted-from", DependencyType::ExtractedFrom),
        ("extracted_from", DependencyType::ExtractedFrom),
        ("parent-child", DependencyType::ParentChild),
        ("discovered-from", DependencyType::DiscoveredFrom),
        ("requires_start", DependencyType::RequiresStart),
        ("related", DependencyType::Related),
        ("blocks", DependencyType::Blocks),
    ] {
        let from = format!("cas-96ab-from-{spelling}");
        let to = format!("cas-96ab-to-{spelling}");
        store.add(&Task::new(from.clone(), "from".into())).unwrap();
        store.add(&Task::new(to.clone(), "to".into())).unwrap();
        core.cas_task_dep_add(Parameters(DependencyRequest {
            from_id: from.clone(),
            to_id: to.clone(),
            dep_type: spelling.into(),
        }))
        .await
        .unwrap_or_else(|error| panic!("dep_add {spelling}: {error:?}"));
        let stored: Vec<DependencyType> = store
            .get_dependencies(&from)
            .unwrap()
            .into_iter()
            .map(|dep| dep.dep_type)
            .collect();
        assert_eq!(stored, vec![expected], "dep_add dep_type={spelling}");
        let removed = core.cas_task_dep_remove(Parameters(DependencyRequest {
            from_id: from.clone(),
            to_id: to.clone(),
            dep_type: spelling.into(),
        }))
        .await
        .unwrap_or_else(|error| panic!("dep_remove {spelling}: {error:?}"));
        assert_eq!(
            removed.structured_content,
            Some(serde_json::json!({
                "removed_dependency": { "from_id": from, "to_id": to, "dep_type": expected }
            })),
            "the removal receipt identifies the removed edge and type"
        );
        assert!(
            store.get_dependencies(&from).unwrap().is_empty(),
            "dep_remove dep_type={spelling} removes the edge dep_add wrote"
        );
    }
    for (index, invalid) in ["duplicate", "not-a-dependency", ""].into_iter().enumerate() {
        let from = format!("cas-e659-from-{index}");
        let to = format!("cas-e659-to-{index}");
        store.add(&Task::new(from.clone(), "from".into())).unwrap();
        store.add(&Task::new(to.clone(), "to".into())).unwrap();
        let request = || Parameters(DependencyRequest {
            from_id: from.clone(), to_id: to.clone(), dep_type: invalid.into(),
        });
        let error = core.cas_task_dep_add(request()).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
        assert_eq!(error.data.as_ref().unwrap()["valid_values"], serde_json::json!([
            "blocks", "requires_start", "related", "parent", "discovered", "extracted"
        ]));
        assert!(store.get_dependencies(&from).unwrap().is_empty());
        assert_eq!(store.get(&from).unwrap().status, TaskStatus::Open);

        store.add_dependency(&Dependency::new(from.clone(), to.clone(), DependencyType::Blocks)).unwrap();
        let error = core.cas_task_dep_remove(request()).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
        let remaining = store.get_dependencies(&from).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].dep_type, DependencyType::Blocks);
    }
}

/// cas-0d51: linking an in-progress branched task under an epic preserves and
/// reports its landing target (without silently retargeting to the epic branch),
/// explicit retargeting still works while parked deliveries remain guarded by
/// G-151, and `tracking-only` epics stay branchless with children landing on main.
#[tokio::test]
async fn in_flight_dep_add_preserves_target_explicit_retarget_and_tracking_epic_cas_0d51() {
    use cas_store::{AgentStore, TaskStore};
    use cas_types::{Agent, AgentRole, FactoryBranchStart, WorkTarget};
    use tempfile::TempDir;

    use crate::mcp::CasService;
    use crate::mcp::tools::core::task::repo_context::effective_task_work_target;
    use crate::mcp::tools::core::workflow::worktree_ops::merge_target::resolve_system_b_merge_target;
    use crate::ui::factory::app::render_and_ops::epic_workers::{
        SpawnBaseSource, resolve_spawn_base, task_epic_base,
    };

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    for key in ["CAS_FACTORY_MODE", "CAS_FACTORY_SESSION", "CAS_ROOT", "CAS_CLONE_PATH"] {
        env.remove(key);
    }
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_PUSH_EPIC_BRANCH", "0");

    let temp = TempDir::new().unwrap();
    let repo = temp.path();
    let git = |args: &[&str]| {
        let out = crate::bounded_process::Command::new("git")
            .current_dir(repo)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(repo.join(".gitignore"), ".cas/\n").unwrap();
    git(&["add", ".gitignore"]);
    git(&["commit", "-q", "-m", "seed"]);
    let base_sha = git(&["rev-parse", "HEAD"]);
    git(&["branch", "epic/new-lane-cas-0d51-epic"]);
    git(&["branch", "factory/worker-inflight"]);
    git(&["branch", "factory/worker-retarget"]);

    let root = repo.join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("config.toml"),
        "[project]\ncanonical_id = \"cas-0d51-fixture\"\n[factory]\nepic_base_branch = \"main\"\n",
    )
    .unwrap();
    env.set("CAS_ROOT", &root);
    crate::store::known_repos::ensure_host_schema().unwrap();

    let core = CasCore::with_daemon(root.clone(), None, None);
    let store = core.open_task_store().unwrap();
    store.init().unwrap();
    let agents = core.open_agent_store().unwrap();
    agents.init().unwrap();
    let sup = Agent::new_with_role("sup-0d51".into(), "supervisor".into(), AgentRole::Supervisor);
    let worker = Agent::new_with_role("worker-0d51".into(), "worker".into(), AgentRole::Worker);
    let worker2 = Agent::new_with_role("worker2-0d51".into(), "worker2".into(), AgentRole::Worker);
    agents.register(&sup).unwrap();
    agents.register(&worker).unwrap();
    agents.register(&worker2).unwrap();
    core.set_agent_id_for_testing(sup.id.clone());
    let service = CasService::new(core, None);

    let target = |branch: &str| WorkTarget {
        repo_selector: "project:cas-0d51-fixture".into(),
        target_branch: branch.into(),
    };
    let text_of = |result: &rmcp::model::CallToolResult| -> String {
        result
            .content
            .iter()
            .filter_map(|block| block.as_text())
            .map(|text| text.text.as_str())
            .collect::<String>()
    };

    // Lane-bearing epic whose branch differs from main.
    let mut lane_epic = Task::new("cas-0d51-epic".into(), "Lane epic".into());
    lane_epic.task_type = TaskType::Epic;
    lane_epic.branch = Some("epic/new-lane-cas-0d51-epic".into());
    lane_epic.deliverables.work_target = Some(target("main"));
    store.add(&lane_epic).unwrap();

    // 1. In-progress branched child: dep_add parent preserves and reports main.
    let mut inflight = Task::new("cas-0d51-inflight".into(), "In-flight child".into());
    inflight.status = TaskStatus::InProgress;
    inflight.assignee = Some("worker".into());
    inflight.deliverables.work_target = Some(target("main"));
    inflight.deliverables.factory_branch_start = Some(FactoryBranchStart {
        work_target: target("main"),
        assignee: "worker".into(),
        branch: "factory/worker-inflight".into(),
        base_sha: base_sha.clone(),
    });
    store.add(&inflight).unwrap();

    let linked = service
        .task(Parameters(
            serde_json::from_value(serde_json::json!({
                "action": "dep_add",
                "id": inflight.id,
                "to_id": lane_epic.id,
                "dep_type": "parent",
            }))
            .unwrap(),
        ))
        .await
        .expect("dep_add parent on in-flight task succeeds");
    let linked_text = text_of(&linked);
    assert!(
        linked_text.contains("Target preserved: project:cas-0d51-fixture @ main")
            && linked_text.contains("factory/worker-inflight")
            && linked_text.contains("target_branch=epic/new-lane-cas-0d51-epic"),
        "reply must report preserved target and explicit retarget guidance: {linked_text}"
    );
    let stored = store.get(&inflight.id).unwrap();
    assert_eq!(stored.deliverables.work_target, Some(target("main")));
    assert!(stored.deliverables.work_target_pinned);
    assert_eq!(
        effective_task_work_target(&stored, Some(&lane_epic)),
        Some(target("main"))
    );
    let shown = text_of(
        &service
            .task(Parameters(
                serde_json::from_value(serde_json::json!({
                    "action": "show", "id": inflight.id, "brief": true
                }))
                .unwrap(),
            ))
            .await
            .unwrap(),
    );
    assert!(shown.contains("Target: project:cas-0d51-fixture @ main"), "{shown}");
    let merge_target = resolve_system_b_merge_target(
        store.as_ref() as &dyn TaskStore,
        agents.as_ref() as &dyn AgentStore,
        Some(&inflight.id),
        "worker",
        None,
        false,
        || "main".into(),
    )
    .expect("preserved pinned main target must pass merge target resolution without allow_trunk");
    assert_eq!(merge_target.branch, "main");
    let spawn_base = resolve_spawn_base(
        &task_epic_base(&root, repo, &inflight.id),
        Some("epic/new-lane-cas-0d51-epic"),
        "main",
    );
    assert_eq!(spawn_base.0, "main");
    assert!(
        matches!(spawn_base.1, SpawnBaseSource::WorkTarget { .. }),
        "preserved pinned target must resolve as task WorkTarget, got {:?}",
        spawn_base.1
    );

    // 2. Explicit retarget works via follow-up update AND directly via dep_add target_branch.
    let updated = service
        .task(Parameters(
            serde_json::from_value(serde_json::json!({
                "action": "update",
                "id": inflight.id,
                "target_branch": "epic/new-lane-cas-0d51-epic",
            }))
            .unwrap(),
        ))
        .await
        .expect("explicit follow-up retarget to epic lane succeeds");
    assert_ne!(updated.is_error, Some(true), "{updated:?}");
    let retargeted = store.get(&inflight.id).unwrap();
    assert_eq!(
        retargeted.deliverables.work_target,
        Some(target("epic/new-lane-cas-0d51-epic"))
    );
    assert!(
        !retargeted.deliverables.work_target_pinned,
        "targeting the epic's live lane must unpin so future lane renames propagate"
    );

    let mut direct_retarget = Task::new("cas-0d51-direct".into(), "Direct retarget child".into());
    direct_retarget.status = TaskStatus::InProgress;
    direct_retarget.assignee = Some("worker".into());
    direct_retarget.deliverables.work_target = Some(target("main"));
    direct_retarget.deliverables.factory_branch_start = Some(FactoryBranchStart {
        work_target: target("main"),
        assignee: "worker".into(),
        branch: "factory/worker-retarget".into(),
        base_sha: base_sha.clone(),
    });
    store.add(&direct_retarget).unwrap();
    let direct_reply = text_of(
        &service
            .task(Parameters(
                serde_json::from_value(serde_json::json!({
                    "action": "dep_add",
                    "id": direct_retarget.id,
                    "to_id": lane_epic.id,
                    "dep_type": "parent",
                    "target_branch": "epic/new-lane-cas-0d51-epic",
                }))
                .unwrap(),
            ))
            .await
            .expect("explicit dep_add retarget succeeds"),
    );
    assert!(
        direct_reply.contains("Target set: project:cas-0d51-fixture @ epic/new-lane-cas-0d51-epic"),
        "{direct_reply}"
    );
    let direct_stored = store.get(&direct_retarget.id).unwrap();
    assert_eq!(
        direct_stored.deliverables.work_target,
        Some(target("epic/new-lane-cas-0d51-epic"))
    );
    assert!(!direct_stored.deliverables.work_target_pinned);

    // Parked delivery (AwaitingMerge) must still refuse dep_add even with explicit target_branch.
    let mut parked = Task::new("cas-0d51-parked".into(), "Parked delivery".into());
    parked.status = TaskStatus::AwaitingMerge;
    parked.deliverables.work_target = Some(target("main"));
    store.add(&parked).unwrap();
    let refused = service
        .task(Parameters(
            serde_json::from_value(serde_json::json!({
                "action": "dep_add",
                "id": parked.id,
                "to_id": lane_epic.id,
                "dep_type": "parent",
                "target_branch": "epic/new-lane-cas-0d51-epic",
            }))
            .unwrap(),
        ))
        .await
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::INVALID_PARAMS);
    assert!(refused.message.contains("[G-151]"), "{refused:?}");
    assert_eq!(store.get(&parked.id).unwrap().deliverables.work_target, Some(target("main")));
    assert!(store.get_dependencies(&parked.id).unwrap().is_empty());

    // 3. Tracking-only epic: no branch created, contradictory epic/ target rejected, children land on main.
    let bad_tracking = service
        .task(Parameters(
            serde_json::from_value(serde_json::json!({
                "action": "create",
                "title": "Bad tracking epic",
                "task_type": "epic",
                "labels": "tracking-only",
                "target_branch": "epic/should-fail",
                "confirm_warning": true,
            }))
            .unwrap(),
        ))
        .await
        .unwrap_err();
    assert_eq!(bad_tracking.code, ErrorCode::INVALID_PARAMS);
    assert!(
        store
            .list(None)
            .unwrap()
            .into_iter()
            .all(|task| task.title != "Bad tracking epic"),
        "rejected tracking-only epic must not be persisted"
    );

    let created_tracking = text_of(
        &service
            .task(Parameters(
                serde_json::from_value(serde_json::json!({
                    "action": "create",
                    "title": "Notices tracking container",
                    "task_type": "epic",
                    "labels": "tracking-only",
                    "confirm_warning": true,
                }))
                .unwrap(),
            ))
            .await
            .expect("tracking-only epic creation succeeds"),
    );
    assert!(created_tracking.contains("main"), "{created_tracking}");
    let tracking_epic = store
        .list(None)
        .unwrap()
        .into_iter()
        .find(|task| task.title == "Notices tracking container")
        .expect("tracking epic stored");
    assert!(tracking_epic.is_tracking_only_epic());
    assert_eq!(tracking_epic.branch, None);
    assert_eq!(tracking_epic.deliverables.work_target, Some(target("main")));
    assert!(
        git(&["branch", "--list", "epic/*notices*"]).is_empty(),
        "tracking-only epic must not cut a git branch"
    );
    assert_eq!(
        crate::ops::fleet::epic_branch_readiness(&root, &tracking_epic),
        None,
        "tracking-only epic must emit no branch-readiness warning on assign/spawn"
    );

    // Starting a tracking-only epic stays branchless (no epic branch or worktree created).
    service
        .task(Parameters(
            serde_json::from_value(serde_json::json!({
                "action": "start",
                "id": tracking_epic.id,
            }))
            .unwrap(),
        ))
        .await
        .expect("starting a tracking-only epic succeeds");
    let started_tracking_epic = store.get(&tracking_epic.id).unwrap();
    assert_eq!(started_tracking_epic.branch, None);
    assert!(
        git(&["branch", "--list", "epic/*notices*"]).is_empty(),
        "starting a tracking-only epic must not create an epic branch"
    );

    // proof_scope_fix cannot set an epic/ target on a tracking-only epic, and
    // adding tracking-only onto a branchless epic with an existing epic/ target
    // is rejected as well.
    let bad_scope_fix = service
        .task(Parameters(
            serde_json::from_value(serde_json::json!({
                "action": "update",
                "id": tracking_epic.id,
                "proof_scope_fix": true,
                "target_branch": "epic/new-lane-cas-0d51-epic",
                "reason": "attempt invalid epic lane on tracking-only epic",
            }))
            .unwrap(),
        ))
        .await
        .unwrap_err();
    assert_eq!(bad_scope_fix.code, ErrorCode::INVALID_PARAMS);
    let after_bad_scope_fix = store.get(&tracking_epic.id).unwrap();
    assert_eq!(after_bad_scope_fix.deliverables.work_target, Some(target("main")));
    assert_eq!(after_bad_scope_fix.effective_epic_branch(), None);

    let mut branchless_epic_with_lane_target = Task::new(
        "cas-0d51-lane-target-only".into(),
        "Branchless epic with epic target".into(),
    );
    branchless_epic_with_lane_target.task_type = TaskType::Epic;
    branchless_epic_with_lane_target.branch = None;
    branchless_epic_with_lane_target.deliverables.work_target =
        Some(target("epic/new-lane-cas-0d51-epic"));
    store.add(&branchless_epic_with_lane_target).unwrap();
    let bad_label_add = service
        .task(Parameters(
            serde_json::from_value(serde_json::json!({
                "action": "update",
                "id": branchless_epic_with_lane_target.id,
                "labels": "tracking-only",
            }))
            .unwrap(),
        ))
        .await
        .unwrap_err();
    assert_eq!(bad_label_add.code, ErrorCode::INVALID_PARAMS);
    assert!(!store.get(&branchless_epic_with_lane_target.id).unwrap().is_tracking_only_epic());

    // Child created under tracking-only epic lands on main across show/spawn/merge.
    service
        .task(Parameters(
            serde_json::from_value(serde_json::json!({
                "action": "create",
                "title": "Tracking child",
                "task_type": "task",
                "epic": tracking_epic.id,
                "assignee": "worker2",
                "risk": "none",
                "confirm_warning": true,
            }))
            .unwrap(),
        ))
        .await
        .expect("child under tracking-only epic created");
    let tracking_child = store
        .list(None)
        .unwrap()
        .into_iter()
        .find(|task| task.title == "Tracking child")
        .expect("tracking child stored");
    assert_eq!(
        effective_task_work_target(&tracking_child, Some(&tracking_epic)),
        Some(target("main"))
    );
    let tracking_merge = resolve_system_b_merge_target(
        store.as_ref() as &dyn TaskStore,
        agents.as_ref() as &dyn AgentStore,
        Some(&tracking_child.id),
        "worker2",
        None,
        false,
        || "main".into(),
    )
    .expect("tracking-only epic child must resolve to main without allow_trunk");
    assert_eq!(tracking_merge.branch, "main");
    let tracking_spawn = resolve_spawn_base(
        &task_epic_base(&root, repo, &tracking_child.id),
        Some("epic/new-lane-cas-0d51-epic"),
        "main",
    );
    assert_eq!(tracking_spawn.0, "main");
    assert!(
        matches!(tracking_spawn.1, SpawnBaseSource::WorkTarget { .. }),
        "tracking-only epic child must resolve via epic WorkTarget, got {:?}",
        tracking_spawn.1
    );
}
