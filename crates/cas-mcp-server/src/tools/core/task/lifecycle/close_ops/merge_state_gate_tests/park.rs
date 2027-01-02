use super::*;

/// cas-44e93: a per-task factory branch pushed once (`pushed`), with a
/// local-only child commit (`local`) checked out — the cas-e460 shape.
pub struct UnpushedAnchorFixture {
    pub _env: TestEnvGuard,
    pub dir: TempDir,
    _bare: TempDir,
    pub store: std::sync::Arc<dyn cas_store::TaskStore>,
    pub service: crate::CasService,
    pub task_id: String,
    pub branch: String,
    pub pushed: String,
    pub local: String,
}

pub fn unpushed_anchor_fixture(status: TaskStatus, recorded_anchor: AnchorChoice) -> UnpushedAnchorFixture {
    use cas_types::{Agent, AgentRole, WorkTarget};

    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "worker");
    let dir = init_factory_repo("anchor-worker");
    let p = dir.path();
    let bare = tempfile::tempdir().unwrap();
    git(bare.path(), &["init", "-q", "--bare"]);
    git(p, &["remote", "add", "origin", bare.path().to_str().unwrap()]);
    git(p, &["push", "-q", "origin", "main"]);
    let task_id = "cas-anchor".to_string();
    let branch = format!("factory/anchor-worker-{task_id}");
    git(p, &["checkout", "-q", "-b", &branch]);
    std::fs::write(p.join("delivery.rs"), "// cas-anchor delivery\n").unwrap();
    git(p, &["add", "delivery.rs"]);
    git(p, &["commit", "-q", "-m", "fix(cas-anchor): delivery"]);
    git(p, &["push", "-q", "origin", &branch]);
    let pushed = rev_parse_local(p, &branch);
    std::fs::write(p.join("delivery.rs"), "// cas-anchor delivery, local follow-up\n").unwrap();
    git(p, &["commit", "-q", "-am", "fix(cas-anchor): local follow-up"]);
    let local = rev_parse_local(p, &branch);
    let root = p.join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("config.toml"),
        "[project]\ncanonical_id = \"cas-anchor-fixture\"\n[verification]\nenabled = false\n",
    )
    .unwrap();
    env.set("CAS_ROOT", &root);
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    let core = CasCore::with_daemon(root, None, None);
    let store = core.open_task_store().unwrap();
    store.init().unwrap();
    let agents = core.open_agent_store().unwrap();
    agents.init().unwrap();
    agents
        .register(&Agent::new_with_role(
            "anchor-worker-id".into(),
            "anchor-worker".into(),
            AgentRole::Worker,
        ))
        .unwrap();
    core.set_agent_id_for_testing("anchor-worker-id".into());
    let mut task = Task::new(task_id.clone(), "Anchor delivery".into());
    task.status = status;
    task.task_type = TaskType::Bug;
    task.assignee = Some("anchor-worker".into());
    task.risk = vec![TaskRisk::None];
    task.deliverables.factory_branch_anchor = Some(match recorded_anchor {
        AnchorChoice::Pushed => pushed.clone(),
        AnchorChoice::Local => local.clone(),
    });
    task.deliverables.parked_branch = Some(branch.clone());
    task.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:cas-anchor-fixture".into(),
        target_branch: "main".into(),
    });
    store.add(&task).unwrap();
    UnpushedAnchorFixture {
        _env: env,
        dir,
        _bare: bare,
        store,
        service: crate::CasService::new(core, #[cfg(feature = "mcp-proxy")] None),
        task_id,
        branch,
        pushed,
        local,
    }
}

#[derive(Clone, Copy)]
pub enum AnchorChoice {
    Pushed,
    Local,
}

pub async fn close_text(fixture: &UnpushedAnchorFixture) -> (Option<bool>, String) {
    let response = fixture
        .service
        .task(Parameters(
            serde_json::from_value(serde_json::json!({
                "action": "close",
                "id": fixture.task_id,
                "reason": "ready for review",
            }))
            .unwrap(),
        ))
        .await
        .unwrap();
    let text = response
        .content
        .iter()
        .filter_map(|content| match content {
            rmcp::model::ContentBlock::Text(text) => Some(text.text.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    (response.is_error, text)
}






#[tokio::test]
async fn cas_44e93_close_refuses_local_only_tip_naming_pushed_tip() {
    let fixture = unpushed_anchor_fixture(TaskStatus::InProgress, AnchorChoice::Pushed);
    assert!(!git_commit_is_ancestor(
        fixture.dir.path(),
        &fixture.local,
        &format!("origin/{}", fixture.branch)
    ));
    let (is_error, text) = close_text(&fixture).await;
    assert_eq!(is_error, Some(true), "{text}");
    assert!(text.contains(&fixture.pushed), "refusal must name the pushed tip: {text}");
    let stored = fixture.store.get(&fixture.task_id).unwrap();
    assert_ne!(stored.status, TaskStatus::AwaitingMerge, "{text}");
    assert_ne!(
        stored.deliverables.factory_branch_anchor.as_deref(),
        Some(fixture.local.as_str()),
        "a commit origin does not have must never become the delivery anchor"
    );
}

#[tokio::test]
async fn cas_176e_close_refuses_never_pushed_branch_naming_push() {
    let fixture = unpushed_anchor_fixture(TaskStatus::InProgress, AnchorChoice::Pushed);
    let p = fixture.dir.path();
    git(p, &["push", "-q", "origin", "--delete", &fixture.branch]);
    git(p, &["update-ref", "-d", &format!("refs/remotes/origin/{}", fixture.branch)]);
    let (is_error, text) = close_text(&fixture).await;
    assert_eq!(is_error, Some(true), "{text}");
    assert!(text.contains(&format!("push -u origin {}", fixture.branch)), "{text}");
    let stored = fixture.store.get(&fixture.task_id).unwrap();
    assert_ne!(stored.status, TaskStatus::AwaitingMerge, "{text}");
}

#[tokio::test]
async fn ordinary_reopen_keeps_unreviewed_merge_request_actionable_cas_1cc7() {
    use crate::prompt_revalidation::{
        MergeRequestDecision, MergeRequestDelivery, MergeRequestEnvelope,
        merge_request_delivery_decision,
    };
    use cas_store::TaskStore;
    use cas_types::{Agent, AgentRole};

    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    let dir = TempDir::new().unwrap();
    let core = CasCore::with_daemon(dir.path().to_path_buf(), None, None);
    let store = core.open_task_store().unwrap();
    store.init().unwrap();
    let agents = core.open_agent_store().unwrap();
    agents.init().unwrap();
    agents
        .register(&Agent::new_with_role(
            "reopen-supervisor".into(),
            "supervisor".into(),
            AgentRole::Supervisor,
        ))
        .unwrap();
    core.set_agent_id_for_testing("reopen-supervisor".into());
    let mut task = Task::new("cas-unreviewed".into(), "Premature close recovery".into());
    task.status = TaskStatus::Closed;
    task.assignee = Some("worker".into());
    let tip = "4".repeat(40);
    task.deliverables.factory_branch_anchor = Some(tip.clone());
    task.deliverables.historical_factory_branch_anchors = vec!["2".repeat(40)];
    store.add(&task).unwrap();
    core.cas_task_reopen(Parameters(TaskReopenRequest {
        id: task.id.clone(),
        reason: Some("This unmerged tip has never been reviewed".into()),
    }))
    .await
    .unwrap();
    let reopened = store.get(&task.id).unwrap();
    let envelope = MergeRequestEnvelope {
        task_id: task.id,
        branch_tip: tip,
        target_branch: "epic/new-target".into(),
        target_branch_tip: "b".repeat(40),
        anchor_tip: None,
        commits_not_on_target_base: 8,
        pr_number: None,
        source_freshness_unavailable: None,
    };
    assert_eq!(
        merge_request_delivery_decision(
            Some(&reopened),
            &envelope,
            &MergeRequestDecision::Pending {
                target_tip: envelope.target_branch_tip.clone()
            }
        ),
        MergeRequestDelivery::Deliver
    );
    // A later actual review rejection of that same recovered tip must
    // now suppress it, and the disposition must survive the store roundtrip.
    let mut reviewed = reopened.clone();
    reviewed.status = TaskStatus::AwaitingMerge;
    reviewed.deliverables.factory_branch_anchor = Some(envelope.branch_tip.clone());
    store.update(&reviewed).unwrap();
    cas_store::request_changes_for_parked_delivery(
        dir.path(),
        &reviewed.id,
        "reopen-supervisor",
        "Reviewed delivery needs corrective work",
    )
    .unwrap();
    let reviewed = store.get(&reviewed.id).unwrap();
    assert_eq!(
        merge_request_delivery_decision(
            Some(&reviewed),
            &envelope,
            &MergeRequestDecision::Unverifiable
        ),
        MergeRequestDelivery::SuppressRequestChanges {
            status: TaskStatus::Open
        }
    );
    let mut declined = envelope;
    declined.branch_tip = "2".repeat(40);
    assert_eq!(
        merge_request_delivery_decision(
            Some(&reopened),
            &declined,
            &MergeRequestDecision::Unverifiable
        ),
        MergeRequestDelivery::SuppressRequestChanges {
            status: TaskStatus::Open
        }
    );
}

#[test]
fn remote_only_target_needs_known_integration_cas_1cc7() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let bare = tempfile::tempdir().unwrap();
    git(bare.path(), &["init", "-q", "--bare"]);
    git(
        p,
        &["remote", "add", "origin", bare.path().to_str().unwrap()],
    );
    git(p, &["push", "-q", "origin", "main:epic/remote-only"]);
    std::fs::write(p.join("delivery.rs"), "// cas-test1\n").unwrap();
    git(p, &["add", "delivery.rs"]);
    git(p, &["commit", "-q", "-m", "fix(cas-test1): delivery"]);
    let task = worker_task("worker");
    let request = base_req(&task.id);
    assert!(matches!(
        run_factory_branch_merge_gate(&task, &request, "epic/remote-only", p),
        MergeStateGateOutcome::Reject(_)
    ));
    git(p, &["push", "-q", "origin", "HEAD:epic/remote-only"]);
    assert!(matches!(
        run_factory_branch_merge_gate(&task, &request, "epic/remote-only", p),
        MergeStateGateOutcome::Proceed
    ));
    assert!(matches!(
        run_factory_branch_merge_gate(&task, &request, "epic/missing-target", p),
        MergeStateGateOutcome::Unresolved(_)
    ));
}

#[test]
fn recorded_boundary_outlives_a_fast_forward_cas_a618() {
    let dir = init_factory_repo("worker");
    let repo = dir.path();
    let mut task = worker_task("worker");
    commit_local(repo, "delivery.rs", "worker change");
    git(repo, &["checkout", "-q", "main"]);
    let before = commit_local(repo, "incoming.rs", "target change");
    git(repo, &["checkout", "-q", "factory/worker"]);
    git(repo, &["merge", "-q", "-m", "sync main", "main"]);
    let tip = rev_parse_local(repo, "HEAD");
    let record = |task: &mut Task, before: Option<&str>| record_delivery_boundary(
        repo, task, "main", &rev_parse_local(repo, "main"), before, &tip,
    );
    record(&mut task, None).unwrap();
    let parked = task.deliverables.clone();
    assert_eq!(parked.files_changed, ["delivery.rs"]);

    git(repo, &["checkout", "-q", "main"]);
    git(repo, &["merge", "-q", "--ff-only", "factory/worker"]);
    git(repo, &["reflog", "expire", "--expire=all", "--all"]);
    record(&mut task, None).unwrap();
    assert_eq!(task.deliverables, parked);

    task.deliverables.delivery_boundary = None;
    assert!(record(&mut task, None).unwrap_err().contains("could not measure"));
    record(&mut task, Some(&before)).unwrap();
    assert_eq!(task.deliverables, parked);
}

/// The serving 3.56 shape used this legacy counter as merge evidence.
/// A missing local epic is Unknown, never an integrated delivery.
#[test]
#[should_panic(expected = "legacy missing-ref count allowed an unmerged delivery")]
fn cas_4d67_old_merge_count_shape_failure_control() {
    let dir = init_factory_repo("worker");
    let repo = dir.path();
    let bare = tempfile::tempdir().unwrap();
    git(bare.path(), &["init", "-q", "--bare"]);
    git(repo, &["remote", "add", "origin", bare.path().to_str().unwrap()]);
    git(repo, &["push", "-q", "origin", "main:epic/remote-only"]);
    std::fs::write(repo.join("delivery.rs"), "pub fn delivery() {}\n").unwrap();
    git(repo, &["add", "delivery.rs"]);
    git(repo, &["commit", "-q", "-m", "fix(cas-test1): delivery"]);
    assert!(matches!(known_unmerged_factory_commits(repo, "factory/worker", "origin/epic/remote-only"),
        KnownUnmergedCount::KnownPositive(1)));
    let legacy_count = count_unmerged_factory_commits(repo, "factory/worker", "epic/remote-only");
    assert!(legacy_count > 0, "legacy missing-ref count allowed an unmerged delivery");
}

pub fn close_relay_fixture_cas_3a82(
    root: &std::path::Path,
) -> (CasCore, cas_store::SqliteTaskStore, cas_store::SqliteSupervisorQueueStore, Task) {
    use cas_store::{AgentStore, PromptQueueStore, SupervisorQueueStore, TaskStore};
    use cas_types::{Agent, AgentRole};

    let agents = cas_store::SqliteAgentStore::open(root).unwrap();
    agents.init().unwrap();
    for (id, name, role) in [
        ("relay-supervisor-id", "relay-supervisor", AgentRole::Supervisor),
        ("relay-worker-id", "relay-worker", AgentRole::Worker),
    ] {
        let mut agent = Agent::new_with_role(id.into(), name.into(), role);
        agent.factory_session = Some("relay-fixture-session".into());
        agents.register(&agent).unwrap();
    }
    let queue = cas_store::SqliteSupervisorQueueStore::open(root).unwrap();
    queue.init().unwrap();
    cas_store::SqlitePromptQueueStore::open(root).unwrap().init().unwrap();
    let tasks = cas_store::SqliteTaskStore::open(root).unwrap();
    tasks.init().unwrap();
    let mut task = Task::new("cas-3a82-fixture".into(), "Single park relay".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some("relay-worker".into());
    tasks.add(&task).unwrap();
    let core = CasCore::with_daemon(root.to_path_buf(), None, None);
    core.set_agent_id_for_testing("relay-worker-id".into());
    (core, tasks, queue, task)
}

#[test]
fn park_note_refresh_preserves_concurrent_task_corrections_cas_62e0f() {
    use cas_store::{SupervisorQueueStore, TaskStore};

    let _env = TestEnvGuard::temp_home();
    let dir = TempDir::new().unwrap();
    let (core, tasks, queue, mut original) = close_relay_fixture_cas_3a82(dir.path());
    original.notes = "Original timeline".into();
    let edits: [(&str, fn(&mut Task)); 6] = [
        ("status", |task| task.status = TaskStatus::Open),
        ("assignee", |task| task.assignee = Some("replacement-worker".into())),
        ("proof scope", |task| task.proof_targets = vec!["new proof target".into()]),
        ("acceptance", |task| task.acceptance_criteria = "Corrected acceptance".into()),
        ("delivery", |task| task.deliverables.factory_branch_anchor = Some("replacement-tip".into())),
        ("timeline rewrite", |task| task.notes = "Original timeline corrected".into()),
    ];
    for (field, edit) in edits {
        // Without a baseline, naming the current row replaces all of it.
        original.baseline = Default::default();
        tasks.update_if_current(&original, &tasks.get(&original.id).unwrap()).unwrap();
        let snapshot = tasks.get(&original.id).unwrap();
        let mut corrected = snapshot.clone();
        corrected.notes.push_str("\n\nConcurrent audit");
        edit(&mut corrected);
        tasks.update(&corrected).unwrap();
        let corrected = tasks.get(&original.id).unwrap();

        let refused = core.park_task_awaiting_merge(
            &tasks, &snapshot, &snapshot, &snapshot, "MERGE REQUIRED", "stale close",
            Some("delivery-tip".into()), false, Some("factory/relay-worker-cas-3a82".into()),
            Some("PASS delivery-tip: stale close"), ParkSource::Delivery,
        ).expect_err(field);
        assert!(refused.to_string().contains("task changed"), "{field}: {refused}");
        assert_eq!(serde_json::to_value(tasks.get(&original.id).unwrap()).unwrap(),
            serde_json::to_value(corrected).unwrap(), "park overwrote {field}");
        assert!(queue.peek("relay-supervisor-id", 10).unwrap().is_empty(),
            "refused {field} correction must not relay a park");
    }
}

#[tokio::test]
async fn ct2_p1_real_close_refusal_has_no_lifecycle_relay() {
    use cas_store::{PromptQueueStore, SupervisorQueueStore, TaskStore};

    let _env = TestEnvGuard::temp_home();
    let dir = TempDir::new().unwrap();
    let (core, tasks, queue, task) = close_relay_fixture_cas_3a82(dir.path());
    let mut request = base_req(&task.id);
    request.supervisor_override = Some(true);
    request.reason = Some("worker cannot grant its own override".into());
    let response = core.cas_task_close(Parameters(request)).await.unwrap();
    assert_eq!(response.is_error, Some(true));
    assert!(response.content.iter().any(|content| match content {
        rmcp::model::ContentBlock::Text(text) => text.text.contains("supervisor"),
        _ => false,
    }), "the worker must receive the actual refusal: {response:?}");
    assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::InProgress);
    assert!(queue.peek("relay-supervisor-id", 10).unwrap().is_empty());
    assert!(cas_store::SqlitePromptQueueStore::open(dir.path()).unwrap().peek_all(10).unwrap().is_empty());
}

#[tokio::test]
async fn close_ops_post_release_pending_refuses_epic() {
    use cas_store::TaskStore;
    let _env = TestEnvGuard::temp_home();
    let dir = TempDir::new().unwrap();
    let cas = dir.path().join(".cas");
    std::fs::create_dir_all(&cas).unwrap();
    let (core, tasks, _, mut epic) = close_relay_fixture_cas_3a82(&cas);
    epic.task_type = TaskType::Epic;
    tasks.update(&epic).unwrap();
    std::fs::write(cas.join("config.toml"), "[qa.post_release]\ncommand = './check'\n").unwrap();
    let result = core.cas_task_close(Parameters(base_req(&epic.id))).await.unwrap();
    assert_eq!(result.is_error,Some(true));
    assert!(result.content.iter().any(|c| matches!(c,rmcp::model::ContentBlock::Text(t) if t.text.contains("POST-RELEASE CHECK pending"))),"{result:?}");
    assert_eq!(tasks.get(&epic.id).unwrap().status,TaskStatus::InProgress);
}
