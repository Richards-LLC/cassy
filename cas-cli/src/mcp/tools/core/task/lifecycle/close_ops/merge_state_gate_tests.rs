//! Unit tests for the cas-95ce factory-branch merge-state close
//! gate ([`run_factory_branch_merge_gate`]). The gate sits at
//! `cas_task_close` line ~183, immediately after the existing
//! [`check_unmerged_epic_branches`] guard for epic-type tasks, and
//! BEFORE the close review policy / `supervisor_override` plumbing.
//!
//! Most tests isolate the merge-state helper. The missing-lane scope
//! repair regression also exercises the real update and close handlers.
//! Why the other tests use helpers:
//!
//! - The integration call site is mechanical (one
//!   `pattern-match { Proceed => {} | Reject(msg) => return tool_error(msg) }`
//!   block, mirroring the cas-code-review gate at line ~815).
//! - Bypass-immunity is enforced **structurally**: the gate
//!   function does not consume the bypass flag, and it runs at
//!   the merge-state insertion (currently `cas_task_close`
//!   ~line 184) — strictly upstream of the supervisor override
//!   evaluation. The test sets `req.supervisor_override = Some(true)` and confirms the gate
//!   still rejects, demonstrating bypass cannot reach this layer.
//!
//! Test layout mirrors the merge-state gate tests above.
use super::*;
use crate::test_env_guard::TestEnvGuard;
use crate::bounded_process::Command;
use tempfile::TempDir;

// A newly created epic exists only on origin; the worker's old parent
// and its prior review cycle must not supply integration evidence.
#[tokio::test]
async fn retargeted_remote_only_epic_parks_unmerged_delivery_cas_1cc7() {
    use crate::mcp::CasService;
    use cas_store::TaskStore;
    use cas_types::{Agent, AgentRole, WorkTarget};

    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    let dir = init_factory_repo("retarget-worker");
    let p = dir.path();
    let bare = tempfile::tempdir().unwrap();
    git(bare.path(), &["init", "-q", "--bare"]);
    git(
        p,
        &["remote", "add", "origin", bare.path().to_str().unwrap()],
    );
    git(p, &["branch", "epic/previous-cas-new-parent", "main"]);
    git(
        p,
        &["push", "-q", "origin", "main:epic/current-cas-new-parent"],
    );
    let branch = "factory/retarget-worker-cas-retarget";
    git(p, &["checkout", "-q", "-b", branch]);
    std::fs::write(p.join("delivery.rs"), "// cas-retarget delivery\n").unwrap();
    git(p, &["add", "delivery.rs"]);
    git(p, &["commit", "-q", "-m", "fix(cas-retarget): delivery"]);
    git(p, &["push", "-q", "origin", branch]);
    let tip = rev_parse_local(p, branch);
    let root = p.join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("config.toml"),
        "[project]\ncanonical_id = \"cas-retarget-fixture\"\n[verification]\nenabled = false\n",
    )
    .unwrap();
    env.set("CAS_ROOT", &root);
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    let core = CasCore::with_daemon(root.clone(), None, None);
    let store = core.open_task_store().unwrap();
    store.init().unwrap();
    let agents = core.open_agent_store().unwrap();
    agents.init().unwrap();
    agents
        .register(&Agent::new_with_role(
            "retarget-supervisor".into(),
            "supervisor".into(),
            AgentRole::Supervisor,
        ))
        .unwrap();
    core.set_agent_id_for_testing("retarget-supervisor".into());
    let mut task = Task::new("cas-retarget".into(), "Retargeted delivery".into());
    task.status = TaskStatus::InProgress;
    task.task_type = TaskType::Bug;
    task.assignee = Some("retarget-worker".into());
    task.risk = vec![TaskRisk::None];
    task.deliverables.factory_branch_anchor = Some(tip.clone());
    task.deliverables.parked_branch = Some(branch.into());
    task.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:cas-retarget-fixture".into(),
        target_branch: "main".into(),
    });
    store.add(&task).unwrap();
    for (id, target) in [
        ("cas-old-parent", "main"),
        ("cas-new-parent", "epic/current-cas-new-parent"),
    ] {
        let mut epic = Task::new(id.into(), "Parent epic".into());
        epic.task_type = TaskType::Epic;
        if id == "cas-new-parent" {
            epic.branch = Some("epic/previous-cas-new-parent".into());
        }
        epic.deliverables.work_target = Some(WorkTarget {
            repo_selector: "project:cas-retarget-fixture".into(),
            target_branch: target.into(),
        });
        store.add(&epic).unwrap();
    }
    let supervisor_service = CasService::new(core, None);
    for request in [
        serde_json::json!({"action":"dep_add", "id":task.id, "to_id":"cas-old-parent", "dep_type":"parent"}),
        serde_json::json!({"action":"dep_remove", "id":task.id, "to_id":"cas-old-parent", "dep_type":"parent"}),
        serde_json::json!({"action":"dep_add", "id":task.id, "to_id":"cas-new-parent", "dep_type":"parent"}),
        serde_json::json!({"action":"update", "id":task.id, "target_branch":"epic/current-cas-new-parent"}),
    ] {
        let response = supervisor_service
            .task(Parameters(serde_json::from_value(request).unwrap()))
            .await
            .unwrap();
        assert_ne!(response.is_error, Some(true), "{response:?}");
    }
    assert!(!git_ref_exists(p, "epic/current-cas-new-parent"));
    assert!(!git_commit_is_ancestor(
        p,
        &tip,
        "origin/epic/current-cas-new-parent"
    ));
    agents
        .register(&Agent::new_with_role(
            "retarget-worker-id".into(),
            "retarget-worker".into(),
            AgentRole::Worker,
        ))
        .unwrap();
    env.set("CAS_AGENT_ROLE", "worker");
    let worker = CasCore::with_daemon(root.clone(), None, None);
    worker.set_agent_id_for_testing("retarget-worker-id".into());
    let service = CasService::new(worker, None);
    let response = service
        .task(Parameters(
            serde_json::from_value(
                serde_json::json!({"action":"close", "id":task.id, "reason":"ready for review"}),
            )
            .unwrap(),
        ))
        .await
        .unwrap();
    assert_eq!(
        store.get(&task.id).unwrap().status,
        TaskStatus::AwaitingMerge,
        "{response:?}"
    );
    assert_eq!(response.is_error, Some(true));
    assert!(response.content.iter().any(|content| matches!(content, rmcp::model::ContentBlock::Text(text) if text.text.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff))));
    let message = format!("{response:?}");
    assert!(
        message.contains("epic/current-cas-new-parent")
            && !message.contains("epic/previous-cas-new-parent"),
        "close must name the same effective target as show: {message}"
    );

    // A previously inherited child target also follows the renamed lane.
    let mut parked = store.get(&task.id).unwrap();
    parked
        .deliverables
        .work_target
        .as_mut()
        .unwrap()
        .target_branch = "epic/previous-cas-new-parent".into();
    store.update(&parked).unwrap();
    let shown = service
        .task(Parameters(
            serde_json::from_value(
                serde_json::json!({"action":"show", "id":task.id, "brief":true}),
            )
            .unwrap(),
        ))
        .await
        .unwrap();
    let shown = format!("{shown:?}");
    assert!(
        shown.contains("Target: project:cas-retarget-fixture @ epic/current-cas-new-parent"),
        "{shown}"
    );
    let epic = store.get("cas-new-parent").unwrap();
    let target = effective_close_work_target(&parked, Some(&epic)).unwrap();
    assert_eq!(target.target_branch, "epic/current-cas-new-parent");
    git(
        p,
        &[
            "push",
            "-q",
            "origin",
            &format!("{tip}:refs/heads/epic/current-cas-new-parent"),
        ],
    );
    let outcome =
        run_factory_branch_merge_gate(&parked, &base_req(&task.id), &target.target_branch, p);
    assert!(
        matches!(
            outcome,
            MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_)
        ),
        "merged delivery must pass the renamed target's ancestry gate: {outcome:?}"
    );

    // A frozen delivery target is repaired explicitly by its supervisor.
    let update = serde_json::json!({"action":"update", "id":task.id, "target_branch":"epic/current-cas-new-parent"});
    let refused = service
        .task(Parameters(serde_json::from_value(update.clone()).unwrap()))
        .await
        .unwrap_err();
    assert!(refused.message.contains("proof_scope_fix"), "{refused:?}");
    let mut repair = update;
    repair["proof_scope_fix"] = serde_json::json!(true);
    repair["reason"] = serde_json::json!("repair inherited target after epic rename");
    let refused = service
        .task(Parameters(serde_json::from_value(repair.clone()).unwrap()))
        .await
        .unwrap_err();

    assert_eq!(
        store.get(&task.id).unwrap().deliverables.work_target,
        parked.deliverables.work_target
    );
    env.set("CAS_AGENT_ROLE", "supervisor");
    let repaired = supervisor_service
        .task(Parameters(serde_json::from_value(repair).unwrap()))
        .await
        .unwrap();
    assert_ne!(repaired.is_error, Some(true), "{repaired:?}");
    let repaired = store.get(&task.id).unwrap();
    assert_eq!(repaired.status, TaskStatus::AwaitingMerge);
    assert!(repaired.same_parked_source(&parked));
    assert_eq!(
        repaired.deliverables.work_target.unwrap().target_branch,
        "epic/current-cas-new-parent"
    );
    let updated = supervisor_service.task(Parameters(serde_json::from_value(serde_json::json!({"action":"update", "id":"cas-new-parent", "target_branch":"epic/current-cas-new-parent"})).unwrap())).await.unwrap();
    assert_ne!(updated.is_error, Some(true), "{updated:?}");
    assert_eq!(
        store.get("cas-new-parent").unwrap().branch.as_deref(),
        Some("epic/current-cas-new-parent")
    );
}

/// cas-44e93: a per-task factory branch pushed once (`pushed`), with a
/// local-only child commit (`local`) checked out — the cas-e460 shape.
struct UnpushedAnchorFixture {
    _env: TestEnvGuard,
    dir: TempDir,
    _bare: TempDir,
    store: std::sync::Arc<dyn cas_store::TaskStore>,
    service: crate::mcp::CasService,
    task_id: String,
    branch: String,
    pushed: String,
    local: String,
}

fn unpushed_anchor_fixture(status: TaskStatus, recorded_anchor: AnchorChoice) -> UnpushedAnchorFixture {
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
        service: crate::mcp::CasService::new(core, None),
        task_id,
        branch,
        pushed,
        local,
    }
}

#[derive(Clone, Copy)]
enum AnchorChoice {
    Pushed,
    Local,
}

async fn close_text(fixture: &UnpushedAnchorFixture) -> (Option<bool>, String) {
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
async fn close_parks_rule_198_sites_without_source_markers_cas_ec75() {
    let fixture = unpushed_anchor_fixture(TaskStatus::InProgress, AnchorChoice::Pushed);
    let root = fixture.dir.path();
    let rules = crate::store::open_rule_store(&root.join(".cas")).unwrap();
    rules.init().unwrap();
    let scope = "Do not add comments in source or tests";
    let mut rule = Rule::new("rule-198".into(), scope.into());
    rule.stakeholder = Some(cas_types::StakeholderAttribution {
        approval: None,
        name: "Operator".into(),
        quote: scope.into(),
        scope: scope.into(),
    });
    rules.add(&rule).unwrap();
    std::fs::write(root.join("delivery.rs"), "fn send() {}\n").unwrap();
    std::fs::write(root.join("delivery_test.rs"), "fn test_send() {}\n").unwrap();
    git(root, &["add", "delivery.rs", "delivery_test.rs"]);
    git(root, &["commit", "-q", "-m", "fix(cas-anchor): rule-driven sites"]);
    git(root, &["push", "-q", "origin", &fixture.branch]);
    let test_site = serde_json::json!({
        "rule_id": rule.id, "path": "delivery_test.rs", "anchor": "fn test_send() {}",
    });
    let brief_sites = serde_json::json!([{
        "rule_id": rule.id, "path": "delivery.rs", "anchor": "fn send() {}", "scope": scope,
    }, test_site]);
    let mut task = fixture.store.get(&fixture.task_id).unwrap();
    task.description = "Apply rule-198 to the send path and its test.".into();
    task.notes = format!("[2026-11-30 12:00] 📌 SPAWN BRIEF Apply rule-198.\nRule-driven sites: {brief_sites}");
    fixture.store.update(&task).unwrap();

    for (recorded_scope, accepted) in [(None, false), (Some("All code and documentation"), false), (Some(scope), true)] {
        let reason = recorded_scope.map_or_else(|| "ready".into(), |recorded_scope| {
            let mut site = test_site.clone();
            site["scope"] = recorded_scope.into();
            format!("ready\nRule-driven sites: [{}]", site)
        });
        let response = fixture.service.task(Parameters(serde_json::from_value(serde_json::json!({
            "action":"close", "id":fixture.task_id, "reason":reason,
        })).unwrap())).await.unwrap();
        let text = response.content.iter().filter_map(|item| match item {
            rmcp::model::ContentBlock::Text(text) => Some(text.text.as_str()), _ => None,
        }).collect::<Vec<_>>().join("\n");
        let stored = fixture.store.get(&fixture.task_id).unwrap();
        assert_eq!(!crate::gates::codes_in(&text).contains(&"G-48"), accepted, "{text}");
        if accepted {
            assert_eq!(stored.status, TaskStatus::AwaitingMerge, "{text}");
            assert_eq!(stored.deliverables.parked_close_reason.as_deref(), Some(reason.as_str()));
        } else {
            assert_eq!(stored.status, TaskStatus::InProgress, "{text}");
        }
    }
}

/// cas-d8295: only stakeholder rules make a citation rule-driven, and a
/// bulleted declaration is enforced rather than skipped.
#[tokio::test]
async fn rule_gate_ignores_process_rules_and_enforces_bulleted_sites_cas_d8295() {
    let fixture = unpushed_anchor_fixture(TaskStatus::InProgress, AnchorChoice::Pushed);
    let root = fixture.dir.path();
    let rules = crate::store::open_rule_store(&root.join(".cas")).unwrap();
    rules.init().unwrap();
    rules.add(&Rule::new("rule-176".into(), "Release flow: one cycle".into())).unwrap();
    for (id, scope, paths) in [
        ("rule-177", "Only the SMS send path", ""),
        ("rule-178", "Open the PR to develop", ""),
        ("rule-179", "Only the SMS send path", "**/*.rs"),
    ] {
        let mut rule = Rule::new(id.into(), scope.into());
        rule.paths = paths.into();
        rule.stakeholder = Some(cas_types::StakeholderAttribution {
            approval: None,
            name: "Ben".into(), quote: scope.into(), scope: scope.into(),
        });
        rules.add(&rule).unwrap();
    }
    std::fs::write(root.join("delivery_test.rs"), "fn test_send() {}\n").unwrap();
    git(root, &["add", "delivery_test.rs"]);
    git(root, &["commit", "-q", "-m", "fix(cas-anchor): rule-driven sites"]);
    git(root, &["push", "-q", "origin", &fixture.branch]);
    let bulleted = concat!(
        "Apply rule-177.\n- Rule-driven sites: [",
        "{\"rule_id\":\"rule-177\",\"path\":\"delivery_test.rs\",\"anchor\":\"fn stale_test() {}\",\"scope\":\"Only the SMS send path\"}]"
    );
    // A refused close stays open, so the parking process-rule case runs last.
    for (description, brief, refused) in [
        ("Apply rule-177.", bulleted, true),
        ("Repair the queue.", "Apply rule-179 to the SMS send path.", true),
        ("Repair the queue (one cycle, rule-176).", "Open the PR to develop (rule-178).", false),
    ] {
        let mut task = fixture.store.get(&fixture.task_id).unwrap();
        task.description = description.into();
        task.notes = format!("[2026-11-03 12:00] 📌 SPAWN BRIEF {brief}");
        fixture.store.update(&task).unwrap();
        let (_, text) = close_text(&fixture).await;
        assert_eq!(crate::gates::codes_in(&text).contains(&"G-48"), refused, "{text}");
        let expected = if refused { TaskStatus::InProgress } else { TaskStatus::AwaitingMerge };
        assert_eq!(fixture.store.get(&fixture.task_id).unwrap().status, expected, "{text}");
    }
}

// cas-44e93 AC1: cas-e460 closed with a local-only child of its pushed
// tip checked out and parked that commit, which origin never had.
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

// cas-176e (GH #2136): a branch origin never had parks nothing, and the
// refusal names the push that creates it.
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

// cas-44e93 AC2: once an unpushed anchor was recorded, re-closing from
// the pushed tip moves the anchor there; no request_changes needed.
#[tokio::test]
async fn cas_44e93_reclose_from_pushed_tip_reanchors_unpushed_anchor() {
    let fixture = unpushed_anchor_fixture(TaskStatus::AwaitingMerge, AnchorChoice::Local);
    git(fixture.dir.path(), &["reset", "-q", "--hard", &fixture.pushed]);
    let (is_error, text) = close_text(&fixture).await;
    assert_eq!(is_error, Some(true), "{text}");
    assert!(text.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{text}");
    let stored = fixture.store.get(&fixture.task_id).unwrap();
    assert_eq!(stored.status, TaskStatus::AwaitingMerge, "{text}");
    assert_eq!(
        stored.deliverables.factory_branch_anchor.as_deref(),
        Some(fixture.pushed.as_str()),
        "{}",
        stored.notes
    );
}

// cas-44e93 AC3: a pushed descendant of a pushed anchor still advances.
#[tokio::test]
async fn cas_44e93_pushed_descendant_still_advances_parked_anchor() {
    let fixture = unpushed_anchor_fixture(TaskStatus::AwaitingMerge, AnchorChoice::Pushed);
    git(fixture.dir.path(), &["push", "-q", "origin", &fixture.branch]);
    let (is_error, text) = close_text(&fixture).await;
    assert_eq!(is_error, Some(true), "{text}");
    assert!(text.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{text}");
    let stored = fixture.store.get(&fixture.task_id).unwrap();
    assert_eq!(
        stored.deliverables.factory_branch_anchor.as_deref(),
        Some(fixture.local.as_str()),
        "{}",
        stored.notes
    );
}

/// GH #2097: checked evidence-only retries at the same durable tip must
/// report COMMITTED while their remaining close work is still held.
#[tokio::test]
async fn same_tip_repark_wait_answers_committed_cas_b780() {
    let fixture = unpushed_anchor_fixture(TaskStatus::AwaitingMerge, AnchorChoice::Pushed);
    git(fixture.dir.path(), &["reset", "-q", "--hard", &fixture.pushed]);
    let mut task = fixture.store.get(&fixture.task_id).unwrap();
    task.notes = "Additional review evidence at the unchanged delivery tip".into();
    fixture.store.update(&task).unwrap();
    let cycle = task.deliverables.delivery_cycle;
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (resume_tx, resume_rx) = std::sync::mpsc::channel();
    lifecycle_race_hook::before_queue_handoff(&task.id, move || {
        let _ = entered_tx.send(());
        let _ = resume_rx.recv();
    });
    let service = fixture.service.clone();
    let sender = service.clone();
    let arguments = serde_json::json!({"action":"close", "id":task.id, "reason":"Review evidence updated"});
    let request = serde_json::from_value(arguments.clone()).unwrap();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    let mut dispatch = tokio::spawn(async move {
        service.call_with_deadline("task", arguments.as_object(),
            std::time::Duration::from_secs(55), async move {
                let result = sender.task(Parameters(request)).await;
                let _ = done_tx.send(());
                result
            }).await
    });
    tokio::select! {
        reached = tokio::time::timeout(std::time::Duration::from_secs(120), entered_rx) => {
            reached.expect("checked re-park must reach the follow-up barrier").unwrap();
        }
        result = &mut dispatch => panic!("close returned before its follow-up barrier: {result:?}"),
    }
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(56)).await;
    let answer = dispatch.await.unwrap().unwrap();
    tokio::time::resume();
    let _ = resume_tx.send(());
    done_rx.await.unwrap();
    fixture.service.tool_work.wait_idle().await;

    assert_eq!(answer.is_error, Some(false));
    let data = answer.structured_content.unwrap();
    assert_eq!(data["mutation_outcome"], "COMMITTED");
    assert_eq!(data["task_id"], task.id);
    let continuation = data["continuation_id"].as_str().unwrap();
    let parked = fixture.store.get(&task.id).unwrap();
    assert_eq!(parked.status, TaskStatus::AwaitingMerge);
    assert_eq!(parked.deliverables.factory_branch_anchor.as_deref(), Some(fixture.pushed.as_str()));
    assert_eq!(parked.deliverables.delivery_cycle, cycle);
    let marker = format!("CLOSE_OUTCOME: continuation={continuation}");
    assert_eq!(parked.notes.matches(&marker).count(), 1);
    assert!(!parked.notes.contains("code=continuation_lost"));
}

/// cas-e571 (the cas-0fc56 incident): a build routed here from another
/// machine parks, and that machine's pre-merge review finds its whole
/// evidence tree (the ledger, nested qa/ captures and empty files)
/// byte-identical where its verifier reads. Before the bytes can be
/// fetched, the review refuses loudly, naming both evidence directories.
#[tokio::test(flavor = "multi_thread")]
async fn routed_park_evidence_reaches_the_peer_reviewer_cas_e571() {
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let server = MockServer::start().await;
    let mut fixture = unpushed_anchor_fixture(TaskStatus::InProgress, AnchorChoice::Pushed);
    git(fixture.dir.path(), &["push", "-q", "origin", &fixture.branch]);
    let root = fixture.dir.path().join(".cas");
    std::fs::write(root.join("cloud.json"),
        serde_json::json!({"endpoint": server.uri(), "token": "test-token"}).to_string()).unwrap();
    let mut task = fixture.store.get(&fixture.task_id).unwrap();
    task.notes = format!(
        "BUILD_ROUTE: {}",
        serde_json::json!({"key": "build-route:p:cas-anchor", "source_machine_id": "routing-peer",
            "sender_agent_id": "s", "recipient_agent_id": "r", "recipient": "w@here",
            "free_slots": 1, "load_per_cpu": null}),
    );
    fixture.store.update(&task).unwrap();
    let worker_evidence =
        crate::mcp::tools::core::task::lifecycle::qa_evidence_gate::task_evidence_dir(&root, &task).unwrap();
    let ledger = crate::qa_ledger::scaffold(&task, &[], &fixture.local).into_bytes();
    let evidence: [(&str, Vec<u8>); 4] = [
        ("LEDGER.md", ledger),
        ("qa/bundle.json", br#"{"captures":["shot.png"]}"#.to_vec()),
        ("qa/captures/shot.png", b"\x89PNG capture".to_vec()),
        ("qa/captures/empty.log", Vec::new()),
    ];
    for (index, (name, bytes)) in evidence.iter().enumerate() {
        let file = worker_evidence.join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, bytes).unwrap();
        if bytes.is_empty() {
            continue;
        }
        let leaf = std::path::Path::new(name).file_name().unwrap().to_str().unwrap();
        let blob = format!("{}/blob/{index}", server.uri());
        Mock::given(method("POST")).and(path("/api/artifacts/begin"))
            .and(body_partial_json(serde_json::json!({"name": leaf})))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "artifact_id": format!("cloud-{index}"), "upload_url": blob, "required_headers": {}})))
            .expect(1).mount(&server).await;
        Mock::given(method("PUT")).and(path(format!("/blob/{index}")))
            .respond_with(ResponseTemplate::new(200)).expect(1).mount(&server).await;
        Mock::given(method("POST")).and(path(format!("/api/artifacts/cloud-{index}/complete")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"url": null})))
            .expect(1).mount(&server).await;
    }

    let (is_error, text) = close_text(&fixture).await;
    assert_eq!(is_error, Some(true), "{text}");
    assert!(text.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{text}");
    let mut parked = fixture.store.get(&fixture.task_id).unwrap();
    assert_eq!(parked.status, TaskStatus::AwaitingMerge, "{}", parked.notes);

    // The routing machine holds only the synced task row, targeting its
    // own fixture checkout.
    parked.deliverables.work_target = None;
    let reviewer = crate::artifacts::proof::PeerReviewer::new(&server.uri(), parked);
    let reviewer_evidence = reviewer.evidence_dir();
    fixture._env.set("CAS_ROOT", &reviewer.root);
    fixture._env.set("CAS_AGENT_ROLE", "supervisor");
    let reviewer = std::sync::Arc::new(reviewer);
    let attempt = |reviewer: std::sync::Arc<crate::artifacts::proof::PeerReviewer>| {
        tokio::task::spawn_blocking(move || reviewer.attempt())
    };
    let refusal = attempt(reviewer.clone()).await.unwrap().unwrap_err();
    assert!(refusal.contains(&worker_evidence.display().to_string())
        && refusal.contains(&reviewer_evidence.display().to_string()), "{refusal}");

    for (index, (_, bytes)) in evidence.iter().enumerate().filter(|(_, (_, bytes))| !bytes.is_empty()) {
        let blob = format!("{}/blob/{index}", server.uri());
        Mock::given(method("GET")).and(path(format!("/api/artifacts/cloud-{index}/url")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "artifact_id": format!("cloud-{index}"), "url": blob, "size_bytes": bytes.len()})))
            .mount(&server).await;
        Mock::given(method("GET")).and(path(format!("/blob/{index}")))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes.clone()))
            .mount(&server).await;
    }
    attempt(reviewer.clone()).await.unwrap().expect("review dispatches once the bytes arrive");
    for (name, bytes) in &evidence {
        assert_eq!(&std::fs::read(reviewer_evidence.join(name)).unwrap(), bytes, "{name}");
    }
}

/// cas-b0a5: an amended commit hook anchor is now unreachable, while the
/// replacement task tip is pushed. Both a first park and a re-close must
/// bind to that pushed tip instead of preserving the orphaned SHA.
#[tokio::test]
async fn cas_b0a5_park_replaces_orphaned_anchor_with_pushed_amended_tip() {
    for status in [TaskStatus::InProgress, TaskStatus::AwaitingMerge] {
        let fixture = unpushed_anchor_fixture(status, AnchorChoice::Local);
        let repo = fixture.dir.path();
        let orphaned_anchor = fixture.local.clone();
        git(
            repo,
            &["commit", "--amend", "-q", "-m", "fix: amended after commit hook"],
        );
        let pushed_tip = rev_parse_local(repo, &fixture.branch);
        assert_ne!(
            pushed_tip, orphaned_anchor,
            "amend must rewrite the recorded commit"
        );
        git(repo, &["push", "-q", "--force", "origin", &fixture.branch]);
        git(repo, &["fetch", "-q", "origin"]);
        let remote = format!("origin/{}", fixture.branch);
        assert_eq!(rev_parse_local(repo, &remote), pushed_tip);
        assert!(!git_commit_is_ancestor(repo, &orphaned_anchor, &remote));
        let refs = git_command(
            repo,
            &[
                "for-each-ref",
                "--format=%(refname)",
                "--contains",
                &orphaned_anchor,
            ],
        )
        .output()
        .unwrap();
        assert!(refs.status.success());
        assert!(
            String::from_utf8_lossy(&refs.stdout).trim().is_empty(),
            "the pre-amend anchor must not be reachable from any ref"
        );

        let (is_error, text) = close_text(&fixture).await;
        assert_eq!(is_error, Some(true), "{text}");
        assert!(text.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{text}");
        let stored = fixture.store.get(&fixture.task_id).unwrap();
        assert_eq!(stored.status, TaskStatus::AwaitingMerge, "{text}");
        assert_eq!(
            stored.deliverables.factory_branch_anchor.as_deref(),
            Some(pushed_tip.as_str()),
            "status {status:?}: {}",
            stored.notes
        );
    }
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

fn close_relay_fixture_cas_3a82(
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
fn parked_anchor_advance_replaces_completion_wakes_cas_f16b() {
    use cas_store::{PromptQueueStore, ReminderStatus, ReminderTriggerType, TaskStore};
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "relay-fixture-session");
    let dir = TempDir::new().unwrap();
    let repo = dir.path();
    std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
    std::fs::write(repo.join(".github/workflows/ci.yml"), "name: CI\non: push\n").unwrap();
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["commit", "--allow-empty", "-qm", "base"]);
    let root = repo.join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    let (core, tasks, _, mut task) = close_relay_fixture_cas_3a82(&root);
    let branch = crate::factory_isolation::worker_task_branch("relay-worker", &task.id);
    git(repo, &["checkout", "-qb", &branch]);
    let first = commit_local(repo, "delivery.rs", "first delivery");
    let origin = dir.path().join("origin.git");
    git(repo, &["init", "--bare", "-q", origin.to_str().unwrap()]);
    git(repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(repo, &["push", "-q", "origin", "main", &branch]);
    task.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:fixture".into(), target_branch: "main".into(),
    });
    tasks.update(&task).unwrap();
    task = tasks.get(&task.id).unwrap();
    core.park_task_awaiting_merge(&tasks, &task, &task, &task, "MERGE REQUIRED", "delivery ready",
        Some(first.clone()), false, Some(branch.clone()), None, ParkSource::Delivery).unwrap();
    let parked = tasks.get(&task.id).unwrap();
    let reminders = crate::store::open_reminder_store(&root).unwrap();
    assert_eq!(reminders.list_all_pending().unwrap().len(), 2);
    let manual = reminders.create_with_scope("relay-supervisor-id", None, "manual old-SHA watch",
        ReminderTriggerType::Event, None, Some("ci_completed"),
        Some(&serde_json::json!({"sha": first, "workflow":"Release"})), 0,
        Some("relay-fixture-session"), None, true, Some(&task.id)).unwrap();
    let next = commit_local(repo, "correction.rs", &format!("fix({}): review correction", task.id));
    core.advance_awaiting_merge_anchor(&tasks, &parked, repo, "main", Some(&next)).unwrap();
    assert_eq!(tasks.get(&task.id).unwrap().deliverables.factory_branch_anchor.as_deref(), Some(first.as_str()));
    git(repo, &["push", "-q", "origin", &branch]);
    core.advance_awaiting_merge_anchor(&tasks, &parked, repo, "main", Some(&next)).unwrap();
    let advanced = tasks.get(&task.id).unwrap();
    assert_eq!(advanced.deliverables.factory_branch_anchor.as_deref(), Some(next.as_str()));
    let history = reminders.list_for_task(&task.id).unwrap();
    let automatic: Vec<_> = history.iter().filter(|row| row.trigger_filter.as_ref()
        .is_some_and(|filter| filter["delivery_wake"] == true)).collect();
    assert_eq!(automatic.iter().filter(|row| row.status == ReminderStatus::Pending
        && row.trigger_filter.as_ref().and_then(|filter| filter.get("sha").or_else(|| filter.get("commit")))
            == Some(&serde_json::Value::String(next.clone()))).count(), 2);
    assert_eq!(automatic.iter().filter(|row| row.status == ReminderStatus::Cancelled).count(), 2);
    assert_eq!(history.iter().find(|row| row.id == manual).unwrap().status, ReminderStatus::Pending);
    core.advance_awaiting_merge_anchor(&tasks, &advanced, repo, "main", Some(&next)).unwrap();
    assert_eq!(reminders.list_for_task(&task.id).unwrap().len(), history.len());
    crate::ui::factory::daemon::runtime::progress_watchdog::sweep(&root, "relay-fixture-session", chrono::Utc::now());
    let prompts = cas_store::SqlitePromptQueueStore::open(&root).unwrap().peek_all(20).unwrap();
    assert!(prompts.iter().all(|row| !row.source.starts_with(&format!("lifecycle-wake:{}:", crate::factory_delivery_wake::MISSING_WAKE))));
}

/// GH #2332: cas-179d, moved with `transfer adopt_branch`, was answered
/// with DELIVERY_WAKE_MISSING on its first park. Its wakes were armed,
/// 0.6 s after the park committed; a watchdog sweep in that window saw an
/// awaiting-merge delivery with no wake yet. A park is observable only
/// once its own arming has had time to finish.
#[test]
fn adopted_park_arms_its_wakes_and_no_sweep_calls_them_missing_gh2332() {
    use cas_store::{AgentStore, PromptQueueStore, ReminderStatus, TaskStore};
    use cas_types::{Agent, AgentRole};
    const SESSION: &str = "relay-fixture-session";
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", SESSION);
    let dir = TempDir::new().unwrap();
    let repo = dir.path();
    std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
    std::fs::write(repo.join(".github/workflows/ci.yml"), "name: CI\non: push\n").unwrap();
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["commit", "--allow-empty", "-qm", "base"]);
    let root = repo.join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    let (core, tasks, _, mut task) = close_relay_fixture_cas_3a82(&root);
    let branch = crate::factory_isolation::worker_task_branch("relay-worker", &task.id);
    git(repo, &["checkout", "-qb", &branch]);
    let first = commit_local(repo, "delivery.rs", "first delivery");
    let origin = dir.path().join("origin.git");
    git(repo, &["init", "--bare", "-q", origin.to_str().unwrap()]);
    git(repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(repo, &["push", "-q", "origin", "main", &branch]);
    task.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:fixture".into(), target_branch: "main".into(),
    });
    tasks.update(&task).unwrap();
    task = tasks.get(&task.id).unwrap();
    core.park_task_awaiting_merge(&tasks, &task, &task, &task, "MERGE REQUIRED", "delivery ready",
        Some(first.clone()), false, Some(branch.clone()), None, ParkSource::Delivery).unwrap();
    // `transfer adopt_branch` hands the parked lane to another worker.
    let mut adopter = Agent::new_with_role("adopter-id".into(), "adopter".into(), AgentRole::Worker);
    adopter.factory_session = Some(SESSION.into());
    crate::store::open_agent_store(&root).unwrap().register(&adopter).unwrap();
    let mut task = tasks.get(&task.id).unwrap();
    task.status = TaskStatus::InProgress;
    task.assignee = Some("adopter".into());
    task.deliverables.record_handoff_branch("factory/relay-worker");
    task.deliverables.parked_branch = Some(branch.clone());
    task.deliverables.mint_or_append(&first);
    tasks.update(&task).unwrap();
    let task = tasks.get(&task.id).unwrap();
    let second = commit_local(repo, "adopted.rs", "adopted correction");
    git(repo, &["push", "-q", "origin", &branch]);
    core.set_agent_id_for_testing("adopter-id".into());
    // The watchdog samples between the park's commit and its arming.
    let hook_root = root.clone();
    crate::mcp::tools::core::task::lifecycle::close_ops::lifecycle_race_hook::after_park(&task.id, move || {
        crate::ui::factory::daemon::runtime::progress_watchdog::sweep(&hook_root, SESSION, chrono::Utc::now());
    });
    core.park_task_awaiting_merge(&tasks, &task, &task, &task, "MERGE REQUIRED", "delivery ready",
        Some(second.clone()), false, Some(branch.clone()), None, ParkSource::Delivery).unwrap();
    let reminders = crate::store::open_reminder_store(&root).unwrap();
    let armed = reminders.list_for_task(&task.id).unwrap().into_iter().filter(|row| row.status == ReminderStatus::Pending
        && row.trigger_filter.as_ref().and_then(|filter| filter.get("sha").or_else(|| filter.get("commit")))
            == Some(&serde_json::Value::String(second.clone()))).count();
    assert_eq!(armed, 2, "the adopted park arms both wakes for its own SHA");
    let prompts = cas_store::SqlitePromptQueueStore::open(&root).unwrap().peek_all(20).unwrap();
    assert!(prompts.iter().all(|row| !row.source.starts_with(&format!("lifecycle-wake:{}:", crate::factory_delivery_wake::MISSING_WAKE))),
        "a sweep inside the arming window reported a wake that was about to exist: {prompts:?}");
}

#[test]
fn park_with_epic_inherited_target_arms_completion_wakes_cas_f16b() {
    use cas_store::TaskStore;
    let _env = TestEnvGuard::temp_home();
    for (branch, binding, expected) in [
        (Some("epic/inherited"), Some("main"), "epic/inherited"),
        (None, Some("staging"), "staging"),
        (Some("epic/legacy"), None, "epic/legacy"),
    ] {
        let dir = TempDir::new().unwrap();
        let repo = dir.path();
        std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
        std::fs::write(repo.join(".github/workflows/ci.yml"), "name: CI\non: push\n").unwrap();
        git(repo, &["init", "-q", "-b", "main"]);
        git(repo, &["commit", "--allow-empty", "-qm", "delivery"]);
        let tip = rev_parse_local(repo, "HEAD");
        let root = repo.join(".cas");
        std::fs::create_dir_all(&root).unwrap();
        let (core, tasks, _, task) = close_relay_fixture_cas_3a82(&root);
        let mut epic = Task::new("cas-f16b-parent".into(), "Inherited delivery target".into());
        epic.task_type = TaskType::Epic;
        epic.branch = branch.map(str::to_string);
        epic.deliverables.work_target = binding.map(|target| cas_types::WorkTarget {
            repo_selector: "project:fixture".into(), target_branch: target.into(),
        });
        tasks.add(&epic).unwrap();
        tasks.add_dependency(&cas_types::Dependency::new(task.id.clone(), epic.id,
            cas_types::DependencyType::ParentChild)).unwrap();
        assert!(task.deliverables.work_target.is_none() && task.branch.is_none());
        core.park_task_awaiting_merge(&tasks, &task, &task, &task, "MERGE REQUIRED", "delivery ready",
            Some(tip.clone()), false, Some("factory/relay-worker".into()), None, ParkSource::Delivery).unwrap();
        let watches = crate::store::open_reminder_store(&root).unwrap().list_all_pending().unwrap();
        assert_eq!(watches.len(), 2, "{expected}");
        assert!(watches.iter().all(|row| row.owner_id == "relay-supervisor-id" && row.target_id == "relay-supervisor-id"));
        assert!(watches.iter().any(|row| row.trigger_event.as_deref() == Some("branch_contained_in")
            && row.trigger_filter.as_ref().unwrap()["target_branch"] == expected
            && row.trigger_filter.as_ref().unwrap()["commit"] == tip));
    }
}

#[tokio::test(flavor = "current_thread")]
async fn ct2_p1_park_sends_one_relay_after_upkeep_notes() {
    use cas_store::{PromptQueueStore, SupervisorQueueStore, TaskStore};

    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "relay-fixture-session");
    for final_append in [false, true] {
        let dir = TempDir::new().unwrap();
        let repo = dir.path().join("project");
        std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
        std::fs::write(repo.join(".github/workflows/ci.yml"), "name: CI\non: push\n").unwrap();
        let root = repo.join(".cas");
        std::fs::create_dir_all(&root).unwrap();
        let (core, tasks, queue, mut task) = close_relay_fixture_cas_3a82(&root);
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "--allow-empty", "-qm", "base"]);
        let origin = dir.path().join("origin.git");
        git(dir.path(), &["init", "--bare", "-q", origin.to_str().unwrap()]);
        git(&repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["checkout", "-qb", "factory/relay-worker-cas-3a82"]);
        git(&repo, &["commit", "--allow-empty", "-qm", "delivery"]);
        git(&repo, &["push", "-q", "origin", "factory/relay-worker-cas-3a82"]);
        let tip = String::from_utf8(git_command(&repo, &["rev-parse", "HEAD"]).output().unwrap().stdout).unwrap().trim().to_string();
        env.set_current_dir(&repo);
        task.deliverables.work_target = Some(cas_types::WorkTarget {
            repo_selector: "project:fixture".into(), target_branch: "main".into(),
        });
        tasks.update(&task).unwrap();
        task = tasks.get(&task.id).unwrap();
        // Deterministically interleave the writes a long close can encounter:
        // its upkeep audits, a receipt imported by another store connection,
        // and another append after the last upkeep audit but before parking.
        let receipts = cas_store::SqliteTaskStore::open(&root).unwrap();
        let mut upkeep = CloseNoteTracker::new(&tasks, &task);
        upkeep.record(&mut task, "UPKEEP: registry checked");
        receipts.append_trusted_note(&task.id, "Receipt imported during close").unwrap();
        upkeep.record(&mut task, "UPKEEP: documentation checked");
        assert!(tasks.get(&task.id).unwrap().notes.contains("UPKEEP: documentation checked"),
            "an intervening receipt note must not prevent close's own upkeep audit");
        if final_append {
            receipts.append_trusted_note(&task.id, "Final receipt imported before park").unwrap();
        } else {
            // A close-owned idempotent flag projection can move only the
            // store clock. The visible InProgress task remains unchanged.
            persist_close_flags(&tasks, &task, |current| current.pending_verification = false).unwrap();
            let expected = serde_json::to_value(&task).unwrap();
            let current = serde_json::to_value(tasks.get(&task.id).unwrap()).unwrap();
            let changed: Vec<_> = expected.as_object().unwrap().iter()
                .filter_map(|(field, value)| (current.get(field) != Some(value)).then_some(field.as_str()))
                .collect();
            assert_eq!(changed, vec!["updated_at"], "audit the actual snapshot difference");
        }
        // Anchor advancement is an unpersisted close-owned change. It must
        // be written against the original snapshot, not mistaken for a
        // conflicting change made by another actor.
        let mut parking = task.clone();
        parking.deliverables.factory_branch_anchor = Some(tip.clone());
        parking.notes.push_str("\n\nDelivery anchor advanced during close");
        core.park_task_awaiting_merge(
            &tasks, &parking, &task, &task, "MERGE REQUIRED", "delivery is ready for merge",
            Some(tip.clone()), false, Some("factory/relay-worker-cas-3a82".into()),
            Some("PASS delivery-tip: relay fixture"), ParkSource::Delivery,
        ).unwrap();
        let parked = tasks.get(&task.id).unwrap();
        let watches = crate::store::open_reminder_store(&root).unwrap().list_all_pending().unwrap();
        assert_eq!(watches.len(), 2);
        for watch in &watches {
            assert_eq!(watch.owner_id, "relay-supervisor-id");
            assert_eq!(watch.target_id, "relay-supervisor-id");
            assert_eq!(watch.task_id.as_deref(), Some(task.id.as_str()));
            assert!(watch.cross_session);
        }
        assert!(watches.iter().any(|watch| watch.trigger_event.as_deref() == Some("ci_completed")
            && watch.trigger_filter.as_ref().unwrap()["sha"] == tip
            && watch.trigger_filter.as_ref().unwrap()["workflow"] == "CI"));
        assert!(watches.iter().any(|watch| watch.trigger_event.as_deref() == Some("branch_contained_in")
            && watch.trigger_filter.as_ref().unwrap()["commit"] == tip
            && watch.trigger_filter.as_ref().unwrap()["target_branch"] == "main"));
        assert_eq!(parked.status, TaskStatus::AwaitingMerge);
        for note in ["UPKEEP: registry checked", "Receipt imported during close",
            "UPKEEP: documentation checked", "Final receipt imported before park",
            "Delivery anchor advanced during close"]
        {
            assert_eq!(parked.notes.matches(note).count(),
                usize::from(final_append || note != "Final receipt imported before park"),
                "park must retain each intervening audit exactly once: {note}");
        }
        assert_eq!(
            parked.deliverables.parked_close_reason.as_deref(),
            Some("PASS delivery-tip: relay fixture"),
            "cas-eda0: the park keeps the worker's close reason for Cassy's own close"
        );
        let relays = queue.peek("relay-supervisor-id", 10).unwrap();
        assert_eq!(relays.len(), 1, "one park must produce one supervisor relay: {relays:?}");
        let payload: serde_json::Value = serde_json::from_str(&relays[0].payload).unwrap();
        assert_eq!(payload["transition"], "task_awaiting_merge");
        assert_eq!(payload["task_id"], task.id);
        assert_eq!(payload["branch_tip"], tip);
        let prompts = cas_store::SqlitePromptQueueStore::open(&root).unwrap().peek_all(10).unwrap();
        assert_eq!(prompts.len(), 1);
        assert!(prompts[0].prompt.contains("task_awaiting_merge"));

        // A real peer request reuses the park's durable edges. The peer
        // merges in a separate clone and publishes to the shared origin.
        let agents = crate::store::open_agent_store(&root).unwrap();
        let mut peer = cas_types::Agent::new_with_role("peer-id".into(), "relay-peer".into(), cas_types::AgentRole::Supervisor);
        peer.factory_session = Some("peer-session".into());
        agents.register(&peer).unwrap();
        let sender = CasCore::with_daemon(root.clone(), None, None);
        sender.set_agent_id_for_testing("relay-supervisor-id".into());
        #[cfg(feature = "mcp-proxy")]
        let service = crate::mcp::tools::CasService::new(sender, None);
        #[cfg(not(feature = "mcp-proxy"))]
        let service = crate::mcp::tools::CasService::new(sender);
        let request = serde_json::from_value(serde_json::json!({
            "action":"message", "target":"relay-peer", "merge_request":true,
            "task_id":task.id, "summary":"delivery ready", "message":"Merge the recorded delivery.",
        })).unwrap();
        let sent = service.coordination(Parameters(request)).await.unwrap();
        assert_ne!(sent.is_error, Some(true));
        let reminders = crate::store::open_reminder_store(&root).unwrap();
        assert_eq!(reminders.list_for_task(&task.id).unwrap().len(), 2);
        let peer_repo = dir.path().join("peer");
        git(dir.path(), &["clone", "-q", "--branch", "main", origin.to_str().unwrap(), peer_repo.to_str().unwrap()]);
        git(&peer_repo, &["commit", "--allow-empty", "-qm", "main advanced before merge"]);
        git(&peer_repo, &["merge", "--no-ff", "-qm", "peer landing", "origin/factory/relay-worker-cas-3a82"]);
        git(&peer_repo, &["push", "-q", "origin", "main"]);
        let landed = String::from_utf8(git_command(&peer_repo, &["rev-parse", "HEAD"]).output().unwrap().stdout).unwrap().trim().to_string();
        git(&peer_repo, &["commit", "--allow-empty", "-qm", "later target activity"]);
        git(&peer_repo, &["push", "-q", "origin", "main"]);
        use crate::ui::factory::daemon::runtime::{ci_watch, external_wake, queue_and_events};
        let watch = reminders.list_for_task(&task.id).unwrap().into_iter()
            .find(|watch| watch.trigger_event.as_deref() == Some("branch_contained_in")).unwrap();
        let condition = ci_watch::parse_external_wake_condition("branch_contained_in", watch.trigger_filter.as_ref().unwrap()).unwrap();
        let mut probe = ci_watch::ExternalWakeProbe::new(|args: &[String]| ci_watch::run_external_git_command(&repo, args));
        let mut ready = external_wake::probe_external_wakes(&mut probe, vec![(watch.clone(), condition.clone())],
            &mut external_wake::ExternalWakeBackoff::default(), std::time::Instant::now());
        assert_eq!(ready.len(), 1);
        let observation = ready.remove(0).observation;
        assert_ne!(observation.compared_sha, landed);
        assert_eq!(observation.landed_sha.as_deref(), Some(landed.as_str()));
        let context = queue_and_events::ReminderTriggerContext::external(&condition, &observation);
        let prompts = crate::store::open_prompt_queue_store(&root).unwrap();
        let records = crate::store::open_supervisor_queue_store(&root).unwrap();
        let names = std::collections::HashMap::from([("relay-supervisor-id".into(), "relay-supervisor".into())]);
        for _ in 0..2 {
            queue_and_events::fire_reminder(&watch, &reminders, &Some(records.clone()), &Some(prompts.clone()),
                "relay-fixture-session", "relay-supervisor", &names, Some(&context), &root);
        }
        let fired = reminders.list_for_task(&task.id).unwrap().into_iter()
            .filter(|row| row.status == cas_store::ReminderStatus::Fired).collect::<Vec<_>>();
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].fired_event.as_ref().unwrap()["data"]["landed_sha"], landed);
        let wakes = prompts.peek_all(20).unwrap().into_iter().filter(|row|
            cas_store::parse_reminder_delivery_id(&row.prompt) == Some(watch.id)).collect::<Vec<_>>();
        assert_eq!(wakes.len(), 1);
        assert_eq!(wakes[0].target, "relay-supervisor");
        assert!(wakes[0].prompt.contains(&landed));

        cas_store::request_changes_for_parked_delivery(
            &root, &task.id, "relay-supervisor-id", "Correct the delivery before parking again",
        ).unwrap();
        let mut stale_close = task.clone();
        append_close_decision_note(&tasks, &mut stale_close, "stale pre-park audit");
        assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::Open);
        let refused = core.park_task_awaiting_merge(
            &tasks, &stale_close, &stale_close, &stale_close, "MERGE REQUIRED", "stale close still running",
            Some(tip.clone()), false, Some("factory/relay-worker-cas-3a82".into()),
            Some("PASS delivery-tip: stale close"), ParkSource::Delivery,
        ).expect_err("GH #1276: a stale close cannot erase the review rejection");
        assert!(refused.to_string().contains("task changed"));
        let reopened = tasks.get(&task.id).unwrap();
        assert_eq!(reopened.status, TaskStatus::Open);
        assert!(reopened.notes.contains("Correct the delivery"));
        assert!(reopened.deliverables.factory_branch_anchor.is_none());
        assert_eq!(queue.peek("relay-supervisor-id", 10).unwrap().len(), 1,
            "a refused park cannot enqueue another relay");
    }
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
        tasks.update(&original).unwrap();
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

/// cas-0ba7 (cas-f705, cas-7ba8): a park woke its merge owner at once, but
/// its row reached Cloud only on the daemon's next 60 s tick, so the owner's
/// merge was refused as "Cloud reports in_progress". The park itself must
/// publish its row, in-budget or late, before anyone is woken.
#[tokio::test]
async fn park_publishes_its_row_to_cloud_instead_of_waiting_for_the_tick_cas_0ba7() {
    use cas_store::TaskStore;
    use std::io::Read;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let _env = TestEnvGuard::temp_home();
    let (project, team) = ("park-publish-project", "park-publish-team");
    let push_path = format!("/api/teams/{team}/sync/push");
    let server = MockServer::start().await;
    Mock::given(method("POST")).and(path(push_path.clone()))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "synced": {"tasks": {"inserted": 0, "updated": 1, "skipped": 0}}
        })))
        .mount(&server).await;
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    std::fs::write(root.join("config.toml"), format!("[project]\ncanonical_id = \"{project}\"\n")).unwrap();
    crate::cloud::CloudConfig {
        endpoint: server.uri(), token: Some("test-token".into()),
        team_id: Some(team.into()), team_only: true, ..Default::default()
    }.save_to_cas_dir(root).unwrap();
    let (core, local, _, mut task) = close_relay_fixture_cas_3a82(root);
    task.origin_project = Some(project.into());
    local.update(&task).unwrap();
    let syncing = crate::store::open_task_store(root).unwrap();
    let task = syncing.get(&task.id).unwrap();
    let mut unrelated = Task::new("cas-0ba7-unrelated".into(), "Unrelated queued task".into());
    unrelated.origin_project = Some(project.into());
    syncing.add(&unrelated).unwrap();

    core.park_task_awaiting_merge(
        syncing.as_ref(), &task, &task, &task, "MERGE REQUIRED", "delivery ready",
        Some("delivery-tip".into()), false, Some("factory/relay-worker-cas-0ba7".into()),
        None, ParkSource::Delivery,
    ).unwrap();

    let pushes: Vec<_> = server.received_requests().await.unwrap().into_iter()
        .filter(|request| request.url.path() == push_path).collect();
    assert_eq!(pushes.len(), 1, "the park must publish its own row");
    let mut body = String::new();
    flate2::read::GzDecoder::new(pushes[0].body.as_slice()).read_to_string(&mut body).unwrap();
    let body: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["tasks"].as_array().unwrap().len(), 1, "an unrelated queued task rode along");
    assert_eq!(body["tasks"][0]["id"], task.id);
    assert_eq!(body["tasks"][0]["status"], "awaiting_merge");
    let still_queued: Vec<_> = crate::cloud::SyncQueue::open(root).unwrap()
        .pending_for_team(team, usize::MAX, i32::MAX).unwrap().into_iter()
        .filter(|item| item.entity_type == crate::cloud::EntityType::Task)
        .map(|item| item.entity_id).collect();
    assert_eq!(still_queued, [unrelated.id], "the published row leaves the queue; the other stays");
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

fn git_command(dir: &std::path::Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@test")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@test")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null");
    command
}

fn git(dir: &std::path::Path, args: &[&str]) {
    let status = git_command(dir, args).status().expect("git");
    assert!(status.success(), "git {args:?} failed");
}

/// Build a repo with `main` carrying one seed commit, branch off
/// into `factory/<worker>`, and return the tempdir on the worker
/// branch. Caller adds whatever commits it wants on top.
fn init_factory_repo(worker: &str) -> TempDir {
    init_factory_repo_with_parent(worker, "main")
}

/// Same as [`init_factory_repo`] but the initial (parent) branch is
/// named `parent_branch` instead of the hardcoded `main` — used by
/// cas-c631's regression coverage to simulate a local-only
/// `epic/<slug>` parent branch.
fn init_factory_repo_with_parent(worker: &str, parent_branch: &str) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", parent_branch]);
    std::fs::write(p.join("seed.txt"), "seed\n").unwrap();
    git(p, &["add", "seed.txt"]);
    git(p, &["commit", "-q", "-m", "seed"]);
    git(p, &["checkout", "-q", "-b", &format!("factory/{worker}")]);
    dir
}

fn worker_task(assignee: &str) -> Task {
    Task {
        id: "cas-test1".to_string(),
        title: "worker task".to_string(),
        status: TaskStatus::InProgress,
        assignee: Some(assignee.to_string()),
        ..Default::default()
    }
}

fn advance_recorded_epic(
    repo: &std::path::Path,
    id: &str,
    branch: &str,
    integration: &str,
) -> Option<String> {
    advance_clean_epic_after_child_integration(
        repo,
        id,
        branch,
        integration,
        Some(&cas_types::EpicBranchOrigin {
            branch: branch.into(),
            host: "fixture".into(),
            device_id: None,
        }),
    )
}

#[test]
fn child_integration_advances_clean_epic_locally_and_on_origin() {
    let bare = tempfile::tempdir().unwrap();
    git_command(bare.path(), &["init", "-q", "--bare"])
        .status()
        .expect("init bare");
    let dir = init_factory_repo("worker");
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    git(p, &["checkout", "-q", "-b", "epic/clean"]);
    let original_epic_tip = head_sha(p);
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &["remote", "add", "origin", bare.path().to_str().unwrap()],
    );
    git(p, &["push", "-q", "-u", "origin", "main"]);
    git(p, &["push", "-q", "-u", "origin", "epic/clean"]);
    commit_file_at(p, "landed.rs", "// landed\n", "2026-08-15T02:00:00Z");
    let integration_tip = head_sha(p);
    git(p, &["push", "-q", "origin", "main"]);

    let note = advance_recorded_epic(p, "cas-epic", "epic/clean", "main")
        .expect("a behind epic must produce an advancement audit note");
    assert!(note.contains("ADVANCED"), "{note}");
    assert_eq!(
        resolve_branch_sha(p, "epic/clean"),
        Some(integration_tip.clone())
    );
    assert_eq!(
        resolve_branch_sha(p, "origin/epic/clean"),
        Some(integration_tip),
        "the shared epic ref, not merely the local branch, must advance"
    );
    assert_ne!(
        original_epic_tip,
        resolve_branch_sha(p, "epic/clean").unwrap()
    );

    git(p, &["push", "-q", "origin", "--delete", "epic/clean"]);
    git(p, &["fetch", "-q", "--prune", "origin"]);
    let retained_tip = resolve_branch_sha(p, "epic/clean");
    commit_file_at(p, "later.rs", "// later\n", "2026-08-15T02:01:00Z");
    git(p, &["push", "-q", "origin", "main"]);
    let note = advance_recorded_epic(p, "cas-epic", "epic/clean", "main").unwrap();
    assert!(note.contains("REFUSED"), "{note}");
    assert_eq!(resolve_branch_sha(p, "epic/clean"), retained_tip);
    let observed = git_command(
        p,
        &["ls-remote", "--heads", "origin", "refs/heads/epic/clean"],
    )
    .output()
    .unwrap();
    assert!(observed.status.success());
    assert!(
        observed.stdout.is_empty(),
        "close must never resurrect a deleted lane"
    );
}

#[test]
fn child_integration_refuses_divergent_epic_without_overwrite() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    git(p, &["checkout", "-q", "-b", "epic/diverged"]);
    commit_file_at(
        p,
        "epic-only.rs",
        "// preserve this\n",
        "2026-08-15T02:00:00Z",
    );
    let epic_tip = head_sha(p);
    git(p, &["checkout", "-q", "main"]);
    commit_file_at(
        p,
        "main-only.rs",
        "// landed elsewhere\n",
        "2026-08-15T02:01:00Z",
    );

    let note =
        advance_recorded_epic(p, "cas-epic", "epic/diverged", "main")
            .expect("divergence must be reported rather than silently skipped");
    assert!(
        note.contains("REFUSED") && note.contains("not auto-merge"),
        "{note}"
    );
    assert_eq!(
        resolve_branch_sha(p, "epic/diverged"),
        Some(epic_tip),
        "the close-side maintenance path must never overwrite epic-only work"
    );
}

#[test]
fn remote_advance_failure_is_reported_without_turning_into_a_close_error() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    git(p, &["checkout", "-q", "-b", "epic/offline"]);
    let epic_tip = head_sha(p);
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &[
            "remote",
            "add",
            "origin",
            "/definitely/missing/cas-87e7-origin.git",
        ],
    );
    commit_file_at(p, "landed.rs", "// landed\n", "2026-08-15T02:00:00Z");

    let note =
        advance_recorded_epic(p, "cas-epic", "epic/offline", "main")
            .expect("remote failure must return an audit note, not an error");
    assert!(
        note.contains("FAILED_REMOTE") && note.contains("Child close remains valid"),
        "{note}"
    );
    assert_eq!(
        resolve_branch_sha(p, "epic/offline"),
        Some(epic_tip),
        "a failed remote push must not advance only the local ref and create split truth"
    );
}

#[test]
fn concurrent_child_advance_is_recognized_only_when_remote_contains_target() {
    let bare = tempfile::tempdir().unwrap();
    let bare_status = git_command(bare.path(), &["init", "-q", "--bare"])
        .status()
        .expect("init bare");
    assert!(bare_status.success());
    let dir = init_factory_repo("worker");
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    git(p, &["checkout", "-q", "-b", "epic/concurrent"]);
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &["remote", "add", "origin", bare.path().to_str().unwrap()],
    );
    git(p, &["push", "-q", "-u", "origin", "main"]);
    git(p, &["push", "-q", "-u", "origin", "epic/concurrent"]);
    commit_file_at(p, "first.rs", "// first child\n", "2026-08-15T02:00:00Z");
    let first_tip = head_sha(p);
    // Simulate another child winning the remote update between this
    // closer's initial read and its non-force push rejection.
    git(
        p,
        &["push", "-q", "origin", "main:refs/heads/epic/concurrent"],
    );
    git(p, &["fetch", "-q", "origin", "epic/concurrent"]);
    assert_eq!(
        remote_epic_contains_integration(p, "epic/concurrent", &first_tip),
        resolve_branch_sha(p, "origin/epic/concurrent"),
        "the losing closer may converge only when the remote contains its integration target"
    );
    commit_file_at(
        p,
        "second.rs",
        "// later integration\n",
        "2026-08-15T02:01:00Z",
    );
    let later_tip = head_sha(p);
    assert!(
        remote_epic_contains_integration(p, "epic/concurrent", &later_tip).is_none(),
        "a remote advance that does not contain this closer's target is not a successful race"
    );
}

fn epic_task(assignee: Option<&str>) -> Task {
    Task {
        id: "cas-epic".to_string(),
        title: "the epic".to_string(),
        status: TaskStatus::InProgress,
        task_type: TaskType::Epic,
        assignee: assignee.map(str::to_string),
        ..Default::default()
    }
}

fn base_req(id: &str) -> TaskCloseRequest {
    TaskCloseRequest {
        no_delivery: None,
        stranded_branch_override: None,
        id: id.to_string(),
        reason: None,
        supervisor_override: None,
        search_manifest: None,
        commit_receipt: None,
    }
}

/// GH #1022: a parked anchor that already landed must not clear the gate
/// for a close whose receipt names a newer, unmerged commit. The close is
/// told to reopen the cycle with request_changes; a receipt on the target
/// still proceeds.
#[test]
fn landed_anchor_does_not_clear_a_newer_unmerged_receipt_gh1022() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let sha = |rev: &str| {
        let out = crate::bounded_process::Command::new("git")
            .arg("-C")
            .arg(p)
            .args(["rev-parse", rev])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    std::fs::write(p.join("delivered.rs"), "// delivered\n").unwrap();
    git(p, &["add", "delivered.rs"]);
    git(p, &["commit", "-q", "-m", "feat(cas-test1): deliver"]);
    let anchor = sha("HEAD");
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "factory/worker",
            "-m",
            "merge lane",
        ],
    );
    git(p, &["checkout", "-q", "factory/worker"]);
    std::fs::write(p.join("follow_up.rs"), "// follow-up\n").unwrap();
    git(p, &["add", "follow_up.rs"]);
    git(
        p,
        &[
            "commit",
            "-q",
            "-m",
            "feat(cas-test1): follow-up after merge",
        ],
    );
    let newer = sha("HEAD");

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor.clone());
    let mut req = base_req(&task.id);
    req.commit_receipt = Some(newer.clone());
    match run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        p,
        TaskCommitAttribution {
            receipt: Some(&newer),
            window: None,
        },
    ) {
        MergeStateGateOutcome::Reject(message) => {
            assert!(message.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{message}");
            assert!(message.contains(&newer), "{message}");
        }
        other => panic!("expected MERGE REQUIRED for the unmerged receipt, got {other:?}"),
    }

    req.commit_receipt = Some(anchor.clone());
    assert!(
        !matches!(
            run_factory_branch_merge_gate_with_attribution(
                &task,
                &req,
                "main",
                p,
                TaskCommitAttribution {
                    receipt: Some(&anchor),
                    window: None,
                },
            ),
            MergeStateGateOutcome::Reject(ref message) if message.contains("request_changes id=cas-test1")
        ),
        "a receipt already on the target must not take the landed-anchor rejection"
    );
}

// --- The 6 named tests (per cas-95ce design / acceptance criteria) ----

#[test]
fn worker_task_close_rejects_when_factory_branch_unmerged() {
    // Worker committed two new files on factory/worker{a,b}!e that never
    // landed on main. The gate must reject with stranded count + remediation.
    let dir = init_factory_repo("worker{a,b}!e");
    std::fs::write(dir.path().join("a.rs"), "// a\n").unwrap();
    git(dir.path(), &["add", "a.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "feat: a"]);
    std::fs::write(dir.path().join("b.rs"), "// b\n").unwrap();
    git(dir.path(), &["add", "b.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "feat: b"]);
    let target_tip = rev_parse_local(dir.path(), "main");
    let unreachable_tip = rev_parse_local(dir.path(), "factory/worker{a,b}!e");

    let task = worker_task("worker{a,b}!e");
    let req = base_req(&task.id);
    let mut env =
        TestEnvGuard::with_optional_vars(&[("CAS_FACTORY_WORKER_CLI", Some("claude"))]);

    for (harness, coord) in [
        ("claude", "mcp__cas__coordination"),
        ("codex", "mcp__cs__coordination"),
        ("grok", "cas__coordination"),
        ("opencode", "cas_coordination"),
    ] {
        env.set("CAS_FACTORY_WORKER_CLI", harness);
        env.set("CAS_FACTORY_SUPERVISOR_CLI", "codex");
        let out = run_factory_branch_merge_gate(&task, &req, "main", dir.path());

        match out {
            MergeStateGateOutcome::Reject(msg) => {
                assert!(msg.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "missing header: {msg}");
                // pin: the live close gate quotes the worker delivery ref.
                assert!(msg.contains("git push origin 'factory/worker{a,b}!e'"), "{msg}");
                let prefix = coord.strip_suffix("coordination").unwrap();
                assert!(msg.contains(&format!("{prefix}task action=close")), "{msg}");
                assert!(
                    msg.contains("mcp__cs__task action=request_changes"),
                    "{msg}"
                );
                assert!(
                    msg.contains("factory/worker{a,b}!e"),
                    "missing factory branch name: {msg}"
                );
                assert!(msg.contains("main"), "missing parent branch name: {msg}");
                assert!(
                    msg.contains("2 commit"),
                    "expected stranded count of 2 in message (anchored to 'commit' \
                         to avoid weak digit-anywhere match): {msg}"
                );
                assert!(
                    msg.contains(&format!(
                        "Close-gate receipt: targets=main@{target_tip},origin/main@absent"
                    )) && msg.contains(&unreachable_tip)
                        && msg.contains("origin_fetch_attempted=true"),
                    "rejection must name the exact checked ref tips, an unreachable commit, \
                         and whether a fetch was attempted: {msg}"
                );
                assert!(
                    msg.contains("supervisor_override=true"),
                    "remediation must call out bypass-immunity: {msg}"
                );
                assert!(
                    msg.contains("Open a PR targeting main"),
                    "plain (non-epic) parent branch must keep the PR-based \
                         remediation unchanged: {msg}"
                );
                assert!(
                    msg.contains("task action=request_changes") && msg.contains("reason="),
                    "declined-review remediation must name the supervisor verdict path: {msg}"
                );
                assert!(
                    msg.contains("negative_result=true")
                        && msg.contains("negative_result_artifact_path")
                        && msg.contains("negative_result_reference"),
                    "remediation must name the measured-negative-result receipt path: {msg}"
                );
                assert!(
                    msg.contains(&format!("`{coord} action=inbox_poll`"))
                        && msg.contains("`No unread messages`")
                        && !msg.contains("at most 10 rows")
                        && !msg.contains("at-most-once"),
                    "{harness} remediation must use its harness-resolved inbox API and \
                         require drain-until-empty polling, without polling internals \
                         (cas-90e8): {msg}"
                );
                let poll = msg.find("action=inbox_poll").expect("poll step");
                let push = msg.find("Push factory/worker{a,b}!e").expect("push step");
                let pr = msg.find("Open a PR targeting main").expect("PR step");
                assert!(
                    poll < push && poll < pr,
                    "polling must precede push/escalation steps for {harness}: {msg}"
                );
            }
            other => panic!("expected Reject for stranded factory branch, got {other:?}"),
        }
    }
}

#[test]
fn plain_git_merge_on_origin_is_a_proof_correction_observation_cas_d1ee() {
    let dir = init_factory_repo("worker");
    let repo = dir.path();
    commit_file_at(
        repo,
        "delivered.rs",
        "// delivered\n",
        "2026-08-04T12:00:00Z",
    );
    let anchor = head_sha(repo);
    // Exactly the production topology: local main is stale, but the
    // remote-tracking target contains the plain supervisor merge.
    git(repo, &["update-ref", "refs/remotes/origin/main", &anchor]);
    assert!(!git_commit_is_ancestor(repo, &anchor, "main"));
    assert_eq!(
        observed_merged_delivery_tip(repo, &anchor, "main"),
        Some(anchor.clone())
    );
    assert_eq!(observed_merged_delivery_tip(repo, &anchor, "missing"), None);
    assert_eq!(observed_merged_delivery_tip(repo, "--help", "main"), None);

    let root = tempfile::tempdir().unwrap();
    let store = cas_store::SqliteTaskStore::open(root.path()).unwrap();
    cas_store::TaskStore::init(&store).unwrap();
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor.clone());
    task.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:fixture".into(),
        target_branch: "main".into(),
    });
    cas_store::TaskStore::add(&store, &task).unwrap();
    let expected = task.updated_at;
    task.proof_targets.push("delivery".into());
    task.status = TaskStatus::Open;
    task.updated_at = chrono::Utc::now();
    let error = cas_store::correct_parked_delivery_proof_targets(
        root.path(),
        &task,
        expected,
        "supervisor",
        "widen proof",
    )
    .unwrap_err()
    .to_string();

    let merged = observed_merged_delivery_tip(repo, &anchor, "main").unwrap();
    cas_store::record_observed_delivery_merge(
        root.path(),
        &task.id,
        "commit:old",
        "main",
        &"0".repeat(40),
        &merged,
        "supervisor",
    )
    .unwrap();
    assert!(
        cas_store::correct_parked_delivery_proof_targets(
            root.path(),
            &task,
            expected,
            "supervisor",
            "widen proof"
        )
        .is_err(),
        "an observation for another delivery cannot authorize this cycle"
    );
    cas_store::record_observed_delivery_merge(
        root.path(),
        &task.id,
        &format!("commit:{anchor}"),
        "main",
        &anchor,
        &merged,
        "supervisor",
    )
    .unwrap();
    cas_store::correct_parked_delivery_proof_targets(
        root.path(),
        &task,
        expected,
        "supervisor",
        "widen proof",
    )
    .unwrap();
    assert_eq!(
        cas_store::TaskStore::get(&store, &task.id).unwrap().status,
        TaskStatus::Open
    );
    // Reporting the blocker must leave the administrative recovery exit
    // usable, rather than creating another status-dependent dead end.
    let mut blocked = cas_store::TaskStore::get(&store, &task.id).unwrap();
    blocked.status = TaskStatus::Blocked;
    blocked.updated_at = chrono::Utc::now();
    // Ordinary updates own their timestamp; the caller's timestamp is
    // not the persisted optimistic-lock token used by proof correction.
    let expected = cas_store::TaskStore::update(&store, &blocked).unwrap();
    blocked.status = TaskStatus::Open;
    blocked.updated_at = chrono::Utc::now();
    blocked.proof_targets.push("wider coverage".into());
    let error = cas_store::correct_parked_delivery_proof_targets(
        root.path(),
        &blocked,
        expected - chrono::Duration::seconds(1),
        "supervisor",
        "repair after blocker report",
    )
    .unwrap_err()
    .to_string();

    assert_eq!(
        cas_store::TaskStore::get(&store, &task.id).unwrap().status,
        TaskStatus::Blocked
    );
    cas_store::correct_parked_delivery_proof_targets(
        root.path(),
        &blocked,
        expected,
        "supervisor",
        "repair after blocker report",
    )
    .unwrap();
    assert_eq!(
        cas_store::TaskStore::get(&store, &task.id).unwrap().status,
        TaskStatus::Open
    );
}

/// cas-fee3 / PR #1527: GitHub lands its own merge commit, never the
/// immutable synthetic commit the premerge verifier actually reviewed.
#[tokio::test]
async fn queue_landed_premerge_candidate_closes_cas_192b0() {
    use crate::store::{open_agent_store, open_rule_store, open_skill_store, open_store, open_task_store, open_worktree_store};
    use cas_types::{Agent, AgentRole, VerificationProofBoundary, WorkTarget, Worktree};
    for row in ["queue-landed", "methodology-cleared", "released-train", "queue-target-progress", "same-line-evolved", "batch-target-proof", "release-inventory-target", "source-absent", "partial-patch", "foreign-candidate", "corrected-after-park", "moved-base", "moved-base-partial", "stack-landed", "corrected-stack-landed", "corrected-stack-dropped"] {
        let mut env = TestEnvGuard::temp_home();
        let (dir, _bare) = handoff_repo();
        let p = dir.path();
        git(p, &["config", "user.name", "CAS fixture"]);
        git(p, &["config", "user.email", "cas@example.test"]);
        // cas-e06c: source and target independently edit nearby lines. The
        // reviewed merge lands intact, but reversing the source patch at
        // the merge-base fails because target changed its patch context.
        git(p, &["checkout", "-q", "main"]);
        std::fs::write(p.join("seed.txt"), "old\nmiddle\nbase\n").unwrap();
        git(p, &["commit", "-qam", "shared context before delivery"]);
        // cas-f822: generated output the delivery and the moved target both rewrite.
        let bundle = p.join("hub-web/dist/app.js");
        if row.starts_with("moved-base") {
            std::fs::create_dir_all(bundle.parent().unwrap()).unwrap();
            std::fs::write(&bundle, "a\nb\nc\nd\ne\nf\n").unwrap();
            git(p, &["add", "hub-web/dist/app.js"]);
            git(p, &["commit", "-qm", "build bundle"]);
        }
        if row == "release-inventory-target" {
            let skill = p.join("cas-cli/src/builtins/skills/codemap/SKILL.md");
            std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
            std::fs::write(skill, "fixture codemap instructions\n").unwrap();
            git(p, &["add", "."]); git(p, &["commit", "-qm", "skill revision"]);
        }
        if matches!(row, "released-train" | "partial-patch") {
            git(p, &["branch", "release-parent"]);
        }
        git(p, &["checkout", "-q", "factory/worker"]);
        git(p, &["merge", "-q", "main", "--no-edit"]);
        let release_start = head_sha(p);
        if row == "release-inventory-target" {
            std::fs::write(p.join("early.rs"), "early_delivery();\n").unwrap();
            git(p, &["add", "early.rs"]); git(p, &["commit", "-qm", "fix(cas-fee3): earlier task effect"]);
            std::fs::create_dir_all(p.join(".claude")).unwrap();
            std::fs::write(p.join(".claude/CODEMAP.md"), "delivered view\n").unwrap();
            std::fs::create_dir_all(p.join("changelog.d")).unwrap();
            std::fs::write(p.join("changelog.d/cas-fee3.md"), "### Fixed\n- proof entry\n").unwrap();
            git(p, &["add", ".claude/CODEMAP.md", "changelog.d/cas-fee3.md"]);
        }
        // cas-b811: the worker parked A, then pushed correction B onto
        // the lane; the candidate reviewed and the merge landed B.
        let parked = row.starts_with("corrected").then(|| {
            std::fs::write(p.join("first.rs"), "// first parked delivery\n").unwrap();
            git(p, &["add", "first.rs"]);
            git(p, &["commit", "-qm", "fix(cas-fee3): first parked delivery"]);
            head_sha(p)
        });
        std::fs::write(p.join("seed.txt"), "new\nmiddle\nbase\n").unwrap();
        git(p, &["add", "seed.txt"]);
        std::fs::write(p.join(".gitignore"), ".cas/\n").unwrap();
        std::fs::write(p.join("second.rs"), "// second half of reviewed patch\n").unwrap();
        if row.starts_with("moved-base") {
            std::fs::write(&bundle, "A\nb\nc\nd\ne\nf\n").unwrap();
            git(p, &["add", "hub-web/dist/app.js"]);
        }
        if matches!(row, "same-line-evolved" | "batch-target-proof" | "release-inventory-target") {
            let hook = p.join("cas-cli/src/hooks/probe.rs");
            std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
            std::fs::write(hook, "// reviewed enforcement change\n").unwrap();
            git(p, &["add", "cas-cli/src/hooks/probe.rs"]);
        }
        git(p, &["add", ".gitignore", "second.rs"]);
        git(p, &["commit", "-q", "-m", "fix(cas-fee3): delivery before queue landing"]);
        let source = head_sha(p);
        git(p, &["push", "-q", "origin", "factory/worker"]);
        git(p, &["checkout", "-q", "main"]);
        std::fs::write(p.join("seed.txt"), "old\nmiddle\ntarget\n").unwrap();
        git(p, &["commit", "-qam", "same-epic work beside the delivery"]);
        git(p, &["push", "-q", "origin", "main"]);
        let wt = tempfile::tempdir().unwrap();
        git(p, &["worktree", "add", "-q", wt.path().to_str().unwrap(), "factory/worker"]);
        let source = if row == "released-train" {
            // The incident's source already includes the reviewed target;
            // the synthetic candidate adds no file changes over the anchor.
            git(wt.path(), &["merge", "-q", "main", "--no-edit"]);
            git(wt.path(), &["push", "-q", "origin", "factory/worker"]);
            head_sha(wt.path())
        } else { source };
        let root = p.join(".cas");
        std::fs::create_dir_all(&root).unwrap();
        env.set("CAS_ROOT", &root);
        env.set("XDG_CONFIG_HOME", env.home().join(".config"));
        std::fs::write(root.join("config.toml"), "[project]\ncanonical_id = 'cas-192b0-fixture'\n[verification]\nenabled = true\n[code_review]\nowner = 'worker'\n").unwrap();
        open_store(&root).unwrap().init().unwrap();
        open_rule_store(&root).unwrap().init().unwrap();
        open_skill_store(&root).unwrap().init().unwrap();
        let tasks = open_task_store(&root).unwrap(); tasks.init().unwrap();
        let agents = open_agent_store(&root).unwrap(); agents.init().unwrap();
        agents.register(&Agent::new_with_role("supervisor-id".into(), "supervisor".into(), AgentRole::Supervisor)).unwrap();
        let worktrees = open_worktree_store(&root).unwrap(); worktrees.init().unwrap();
        let worktree = Worktree::new(Worktree::generate_id(), "factory/worker".into(), "main".into(), wt.path().to_path_buf());
        worktrees.add(&worktree).unwrap();
        let mut task = worker_task("worker");
        task.id = "cas-fee3".into(); task.status = TaskStatus::AwaitingMerge;
        task.risk = vec![TaskRisk::None]; task.worktree_id = Some(worktree.id.clone());
        task.deliverables.factory_branch_anchor = Some(parked.clone().unwrap_or_else(|| source.clone()));
        task.deliverables.parked_branch = Some("factory/worker".into());
        task.deliverables.work_target = Some(WorkTarget { repo_selector: "project:cas-192b0-fixture".into(), target_branch: "main".into() });
        if row == "methodology-cleared" { task.execution_note = Some("no-code".into()); }
        tasks.add(&task).unwrap();
        if matches!(row, "same-line-evolved" | "batch-target-proof" | "release-inventory-target") {
            task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
                work_target: task.deliverables.work_target.clone().unwrap(),
                assignee: "worker".into(), branch: "factory/worker".into(),
                base_sha: if row == "release-inventory-target" { release_start.clone() }
                    else { resolve_branch_sha(p, &format!("{source}^1")).unwrap() },
            });
            task.deliverables.parked_close_reason = Some("Reviewed delivery; scoped proof deferred to fixture assembly".into());
            tasks.update(&task).unwrap();
            assert_eq!(super::super::review_tier::tier_for_delivery(&task, p).unwrap().tier,
                super::super::review_tier::VerificationTier::Adversarial);
            std::fs::write(root.join("config.toml"), "[project]\ncanonical_id = 'cas-192b0-fixture'\n[verification]\nenabled = true\n[code_review]\nowner = 'worker'\n[qa]\nevidence_gate = false\n").unwrap();
        }
        let core = CasCore::with_daemon(root.clone(), None, None);
        core.set_agent_id_for_testing("supervisor-id".into());
        let mut reviewed_task = task.clone();
        if row == "foreign-candidate" {
            reviewed_task.id = "cas-other".into(); tasks.add(&reviewed_task).unwrap();
        }
        let candidate = core.build_completion_candidate(&reviewed_task, p, "factory/worker", "main").unwrap();
        if row == "released-train" {
            assert_eq!(resolve_branch_sha(p, &format!("{source}^{{tree}}")).unwrap(), candidate.tree);
        }
        let mut dispatch = cas_store::create_verification_dispatch_bound(&root, &task.id, "supervisor-id", "supervisor-id", &VerificationProofBoundary::task_at(candidate.proof.clone()), chrono::Utc::now() + chrono::Duration::minutes(10), false).unwrap();
        let recorded = core.cas_verification_add(Parameters(crate::mcp::tools::VerificationAddRequest {
            task_id: task.id.clone(), status: "approved".into(), summary: "Reviewed premerge candidate before queue publication".into(), confidence: Some(1.0),
            issues: None, files_reviewed: Some("delivery.rs,second.rs".into()), duration_ms: None, verification_type: None, verifier_capability: None, dispatch_id: Some(dispatch.id.clone()),
        })).await;
        if row == "foreign-candidate" {
            let error = recorded.expect_err("another task's candidate cannot mint this task's verdict");

            // Legacy record reports this metadata error after persistence;
            // close must still refuse the foreign candidate's approval.
        } else {
            recorded.unwrap();
        }
        if row == "queue-target-progress" {
            std::fs::write(p.join("target-progress.txt"), "independent target work after review\n").unwrap();
            git(p, &["add", "target-progress.txt"]);
            git(p, &["commit", "-qm", "advance target after candidate review"]);
        }
        if row.starts_with("moved-base") {
            // The target rebuilds the bundle near the delivered line after review: the
            // landing is merge(B2, S) and the generated patch no longer matches.
            std::fs::write(&bundle, "a\nb\nc\nD\ne\nf\n").unwrap();
            git(p, &["commit", "-qam", "rebuild bundle after candidate review"]);
        }
        if row == "source-absent" {
            // Identical patch content without the bound source identity is insufficient.
            std::fs::write(p.join("delivery.rs"), "// task delivery\n").unwrap();
            std::fs::write(p.join("second.rs"), "// second half of reviewed patch\n").unwrap();
            std::fs::write(p.join(".gitignore"), ".cas/\n").unwrap();
            std::fs::write(p.join("seed.txt"), "new\nmiddle\ntarget\n").unwrap();
            git(p, &["add", ".gitignore", "delivery.rs", "second.rs", "seed.txt"]);
        } else {
            if row.contains("stack") {
                // A stack PR lands the source through a nested merge, never as the landing's own second parent.
                git(p, &["checkout", "-q", "-b", "stack"]);
                git(p, &["merge", "-q", "--no-ff", "-m", "Merge commit into HEAD", "factory/worker"]);
                git(p, &["checkout", "-q", "main"]);
                git(p, &["merge", "-q", "--no-ff", "--no-commit", "stack"]);
            } else {
                git(p, &["merge", "-q", "--no-ff", "--no-commit", "factory/worker"]);
            }
            // The stacked landing keeps the parked anchor but drops the reviewed correction.
            if matches!(row, "partial-patch" | "moved-base-partial" | "corrected-stack-dropped") { git(p, &["rm", "-q", "-f", "second.rs"]); }
        }
        git(p, &["commit", "-q", "-m", "Merge pull request #1527: queue owns this commit"]);
        let landed = head_sha(p);
        if matches!(row, "released-train" | "partial-patch") {
            task.deliverables.green_merge_commit = Some(landed.clone());
            tasks.update(&task).unwrap();
        }
        assert_ne!(landed, candidate.proof.head_commit);
        if row == "corrected-after-park" {
            let parents = |sha: &str| (1..=2).map(|n| resolve_branch_sha(p, &format!("{sha}^{n}"))).collect::<Vec<_>>();
            assert_eq!(parents(&landed), parents(&candidate.proof.head_commit));
        }
        if matches!(row, "queue-landed" | "methodology-cleared" | "same-line-evolved" | "batch-target-proof" | "release-inventory-target" | "corrected-after-park") {
            assert_eq!(resolve_branch_sha(p, &format!("{landed}^{{tree}}")).unwrap(), candidate.tree);
        }
        if row == "queue-target-progress" {
            assert_ne!(resolve_branch_sha(p, &format!("{landed}^{{tree}}")).unwrap(), candidate.tree);
        }
        if row == "source-absent" {
            assert_eq!(resolve_branch_sha(p, &format!("{landed}^{{tree}}")).unwrap(), candidate.tree);
        }
        assert!(!git_commit_is_ancestor(p, &candidate.proof.head_commit, "main"));
        if matches!(row, "released-train" | "same-line-evolved" | "batch-target-proof" | "release-inventory-target") {
            // Publication records the reviewed mapping before sibling work
            // evolves the same file. Close must reuse that immutable map.
            git(p, &["push", "-q", "origin", "main"]);
            let verdict = cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap().unwrap();
            core.verify_premerge_promotion(&task, &dispatch, &verdict.id, p, "main").unwrap();
        }
        if row == "batch-target-proof" {
            let proof = super::super::repository_proof::capture_repository_proof_at_target(p, "main", vec![source.clone()]).unwrap();
            dispatch = cas_store::create_verification_dispatch_bound(&root, &task.id, "supervisor-id", "supervisor-id", &VerificationProofBoundary::task_at(proof), chrono::Utc::now() + chrono::Duration::minutes(10), false).unwrap();
            core.cas_verification_add(Parameters(crate::mcp::tools::VerificationAddRequest {
                task_id: task.id.clone(), status: "approved".into(), summary: "Reviewed the landed target before later sibling work".into(), confidence: Some(1.0),
                issues: None, files_reviewed: Some("delivery.rs".into()), duration_ms: None, verification_type: None, verifier_capability: None, dispatch_id: Some(dispatch.id.clone()),
            })).await.unwrap();
        }
        if row == "release-inventory-target" {
            std::fs::write(p.join(".claude/CODEMAP.md"), "release view\n").unwrap();
            std::fs::write(p.join("CHANGELOG.md"), "## [9.9.9] - 2026-11-10\n### Fixed\n- proof entry\n").unwrap();
            git(p, &["rm", "-q", "changelog.d/cas-fee3.md"]);
            git(p, &["add", ".claude/CODEMAP.md", "CHANGELOG.md"]);
            git(p, &["commit", "-qm", "release: v9.9.9"]);
        }
        let frozen_release = head_sha(p);
        if row == "release-inventory-target" {
            git(p, &["rm", "-q", "early.rs"]);
            git(p, &["commit", "-qm", "later target loses earlier task source"]);
        }
        if matches!(row, "same-line-evolved" | "batch-target-proof") {
            std::fs::write(p.join("delivery.rs"), "// later main work replaces the delivered line\n").unwrap();
            git(p, &["add", "delivery.rs"]);
            git(p, &["commit", "-q", "-m", "ordinary later evolution of the same delivered line"]);
        }
        // Later unrelated progress prevents full-target-tree equality being the proof.
        std::fs::write(p.join("later.txt"), "unrelated target progress\n").unwrap();
        git(p, &["add", "later.txt"]); git(p, &["commit", "-q", "-m", "advance target after queue publication"]);
        git(p, &["push", "-q", "origin", "main"]);
        if matches!(row, "released-train" | "partial-patch") {
            // cas-3806 / cas-abb0: after release, the published lane points
            // at main's merge, with the original train on its second parent.
            git(p, &["checkout", "-q", "release-parent"]);
            git(p, &["merge", "-q", "--no-ff", "main", "-m", "publish released train"]);
            git(p, &["push", "-q", "origin", "HEAD:main"]);
            assert!(git_commit_is_ancestor(p, &source, "origin/main"));
            assert!(!git_commit_is_ancestor(p, &candidate.proof.head_commit, "origin/main"));
        }
        if row == "methodology-cleared" {
            use crate::mcp::CasService;
            env.set("CAS_AGENT_ROLE", "supervisor");
            CasService::new(core.clone(), None).task(Parameters(serde_json::from_value(serde_json::json!({
                "action": "update", "id": task.id, "proof_scope_fix": true, "execution_note": "",
                "reason": "Correct the methodology label on the unchanged merged delivery",
            })).unwrap())).await.unwrap();
            task = tasks.get(&task.id).unwrap();
            assert!(task.execution_note.is_none());
            assert_eq!(cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap().state,
                cas_types::VerificationDispatchState::Resolved);
        }
        // Probe the same containment guard as well as full close, so a
        // prior content gate cannot conceal a permissive partial-patch rule.
        match verified_delivery::current(&root, &task) {
            Err(_) if row == "foreign-candidate" => {},
            Ok(Some(reviewed)) => {
                if row == "released-train" {
                    let mut unpublished = task.clone();
                    unpublished.deliverables.green_merge_commit = Some(candidate.proof.head_commit.clone());
                    assert!(reviewed.merge_refusal(&root, p, &unpublished, "main", None).is_some());
                }
                assert_eq!(
                    reviewed.merge_refusal(&root, p, &task, "main", Some(&landed)).is_none(),
                    matches!(row, "queue-landed" | "methodology-cleared" | "released-train" | "queue-target-progress" | "same-line-evolved" | "batch-target-proof" | "release-inventory-target" | "corrected-after-park" | "moved-base" | "stack-landed" | "corrected-stack-landed"), "containment guard: {row}",
                );
            },
            _ => panic!("missing task-bound review: {row}"),
        }
        if row.contains("stack") { continue; }
        if matches!(row, "same-line-evolved" | "batch-target-proof" | "release-inventory-target") {
            let ledger = p.join("release-ledger.md");
            let mut report = "# Release review\ncas-fee3 PASS\n".to_string();
            if row == "release-inventory-target" {
                let blob = |rev: &str, path: &str| resolve_branch_sha(p, &format!("{rev}:{path}")).unwrap();
                let manifest = crate::qa_batch::release_close::ReleaseTransformations {
                    project_id: "cas-192b0-fixture".into(), release_id: "v9.9.9".into(),
                    reviewed_sha: frozen_release.clone(), final_release_sha: frozen_release.clone(),
                    paths: vec![crate::qa_batch::release_close::ReleasePathTransformation {
                        path: ".claude/CODEMAP.md".into(), input_blobs: vec![blob(&source, ".claude/CODEMAP.md")],
                        output_blob: blob(&frozen_release, ".claude/CODEMAP.md"), producing_commit: frozen_release.clone(),
                        producer: "codemap".into(), producer_blob: blob(&frozen_release, "cas-cli/src/builtins/skills/codemap/SKILL.md"),
                    }],
                };
                report.push_str(&format!("\n```cassy-release-transformations\n{}\n```\n", serde_json::to_string(&manifest).unwrap()));
            }
            std::fs::write(&ledger, report).unwrap();
            let artifacts = cas_store::SqliteArtifactStore::open(&root).unwrap();
            let context = crate::artifacts::PublishContext {
                store: &artifacts,
                roots: crate::artifacts::paths::PublishRoots::new(&root, &p.join("artifacts"), &task.id),
                task_id: task.id.clone(), cloud: None,
            };
            let artifact = crate::artifacts::publish(&context, &ledger).unwrap().artifact;
            let reviewed = if row == "release-inventory-target" { frozen_release.clone() } else { head_sha(p) };
            let receipt = crate::qa_batch::prepare_receipt(&root, &agents.get("supervisor-id").unwrap(), "supervisor-id", &[task.id.clone()], &reviewed, &artifact.id, &ledger, cas_store::RELEASE_VERDICT_SCHEMA).unwrap();
            cas_store::record_qa_batch_receipt(&root, &receipt).unwrap();
            let report = if row == "release-inventory-target" {
                use crate::qa_batch::{ReleaseScope, ReleaseProofRef, ReleaseProofKind};
                // Keep configured repository identity separate from local fixture transport.
                git(p, &["config", &format!("url.{}.insteadOf", _bare.path().to_str().unwrap()), "https://github.com/Example/Repo.git"]);
                git(p, &["remote", "set-url", "origin", "https://github.com/Example/Repo.git"]);
                let scope = ReleaseScope {
                    project_id: "cas-192b0-fixture".into(), repository: "Example/Repo".into(), release_id: "v9.9.9".into(),
                    reviewed_sha: frozen_release.clone(), final_release_sha: frozen_release.clone(),
                    promotion_pr: None, release_tag: None, constituent_epic_ids: Vec::new(), included_task_ids: vec![task.id.clone()],
                    no_code_members: Default::default(), proof_refs: vec![ReleaseProofRef {
                        kind: ReleaseProofKind::Review, artifact_id: artifact.id.clone(), sha256: artifact.sha256.clone(),
                        size_bytes: artifact.size_bytes, reviewed_sha: frozen_release.clone(), receipt_id: Some(receipt.id.clone()),
                    }],
                };
                let inventory = crate::qa_batch::resolve_release_inventory(&root, p, &scope).unwrap();
                let mut missing = inventory.clone(); missing.deliveries.clear();
                let bad = core.close_release_inventory_outcomes(&missing).await;
                assert!(matches!(bad.get(&task.id), Some(super::super::merge_close::CassyMergeClose::Held(_))));
                let mut stale = inventory.clone(); stale.deliveries[0].generation = "retired-cycle".into();
                let bad = core.close_release_inventory_outcomes(&stale).await;
                assert!(matches!(bad.get(&task.id), Some(super::super::merge_close::CassyMergeClose::Held(_))));
                // The earlier source commit is absent from today's moving target.
                // Full-range release measurement must retain it at the cut.
                let mut later_receipt = receipt.clone(); later_receipt.staging_sha = head_sha(p);
                let snapshot = tasks.get(&task.id).unwrap();
                let later = crate::qa_batch::release_close::ReleaseClose::for_receipt(&root, p, &snapshot, &later_receipt);
                let loss = later.scope(async { delivery_content_presence_on_target_for_task(p, &source, &head_sha(p), &task.id) }).await;
                assert!(matches!(loss, DeliveryContentPresence::Dropped { ref paths } if paths.contains(&"early.rs".into())));
                // cas-734b: recorded member approval survives a stale
                // whole-release proof; publication does not revalidate it.
                let mut stale_proof = inventory.clone(); stale_proof.scope.proof_refs[0].sha256 = "0".repeat(64);
                let outcomes = core.close_release_inventory_outcomes(&stale_proof).await;
                assert!(matches!(outcomes.get(&task.id), Some(super::super::merge_close::CassyMergeClose::Closed { .. })));
                assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::Closed);
                super::release_parent::probe_deleted_parent_and_single_pending_cycle(&core, &root, p, &scope, &task.id).await;
                outcomes.iter().map(|(id, outcome)| outcome.receipt(id)).collect::<Vec<_>>().join("\n")
            } else { core.close_release_covered_deliveries(&receipt).await };
            assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::Closed, "{row}: {report}");
            assert_eq!(cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap().id, dispatch.id);
            continue;
        }
        let mut req = base_req(&task.id); req.commit_receipt = Some(landed);
        req.supervisor_override = Some(true); req.reason = Some("Reviewed queue delivery; scoped proof deferred to fixture assembly".into());
        let result = core.cas_task_close(Parameters(req)).await;
        let closed = tasks.get(&task.id).unwrap();
        assert_eq!(closed.status == TaskStatus::Closed, matches!(row, "queue-landed" | "methodology-cleared" | "released-train" | "queue-target-progress" | "same-line-evolved" | "batch-target-proof" | "release-inventory-target" | "corrected-after-park" | "moved-base"), "{row}: {result:?}");
        assert_eq!(cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap().id, dispatch.id,
            "close cannot silently replace the reviewed dispatch: {row}");
    }
}

#[tokio::test]
async fn approved_correction_must_land_after_rejected_anchor_cas_53bb() {
    use crate::store::{open_agent_store, open_rule_store, open_skill_store, open_store, open_task_store, open_worktree_store};
    use cas_types::{Agent, AgentRole, VerificationProofBoundary, WorkTarget, Worktree};

    let mut env = TestEnvGuard::temp_home();
    let (dir, bare) = handoff_repo();
    let p = dir.path();
    std::fs::write(p.join(".gitignore"), ".cas/\n").unwrap();
    git(p, &["add", ".gitignore"]);
    git(p, &["commit", "-q", "-m", "fix(cas-53bb): initial delivery A"]);
    let a = head_sha(p);
    let preserved = "factory/worker-cas-53bb";
    git(p, &["branch", preserved]);
    git(p, &["push", "-q", "origin", "factory/worker", preserved]);
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker", "-m", "merge A"]);
    git(p, &["push", "-q", "origin", "main"]);
    let wt = tempfile::tempdir().unwrap();
    git(p, &["worktree", "add", "-q", wt.path().to_str().unwrap(), "factory/worker"]);

    let root = p.join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    env.set("CAS_ROOT", &root);
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id = 'cas-53bb-fixture'\n[verification]\nenabled = true\n[code_review]\nowner = 'worker'\n").unwrap();
    open_store(&root).unwrap().init().unwrap();
    open_rule_store(&root).unwrap().init().unwrap();
    open_skill_store(&root).unwrap().init().unwrap();
    let tasks = open_task_store(&root).unwrap();
    tasks.init().unwrap();
    let agents = open_agent_store(&root).unwrap();
    agents.init().unwrap();
    agents.register(&Agent::new_with_role("worker-id".into(), "worker".into(), AgentRole::Worker)).unwrap();
    agents.register(&Agent::new_with_role("supervisor-id".into(), "supervisor".into(), AgentRole::Supervisor)).unwrap();
    let worktrees = open_worktree_store(&root).unwrap();
    worktrees.init().unwrap();
    let worktree = Worktree::new(Worktree::generate_id(), "factory/worker".into(), "main".into(), wt.path().to_path_buf());
    worktrees.add(&worktree).unwrap();
    let mut task = worker_task("worker");
    task.id = "cas-53bb".into();
    task.status = TaskStatus::AwaitingMerge;
    task.risk = vec![TaskRisk::None];
    task.worktree_id = Some(worktree.id.clone());
    task.deliverables.factory_branch_anchor = Some(a.clone());
    task.deliverables.parked_branch = Some(preserved.into());
    task.deliverables.work_target = Some(WorkTarget { repo_selector: "project:cas-53bb-fixture".into(), target_branch: "main".into() });
    tasks.add(&task).unwrap();
    let supervisor = CasCore::with_daemon(root.clone(), None, None);
    supervisor.set_agent_id_for_testing("supervisor-id".into());
    let worker = CasCore::with_daemon(root.clone(), None, None);
    worker.set_agent_id_for_testing("worker-id".into());
    let dispatch = |head: &str| {
        let proof = super::super::repository_proof::capture_repository_proof_with_anchors(p, wt.path(), vec![head.into()]).unwrap();
        cas_store::create_verification_dispatch_bound(&root, &task.id, "worker-id", "supervisor-id", &VerificationProofBoundary::task_at(proof), chrono::Utc::now() + chrono::Duration::minutes(10), false).unwrap()
    };
    let verdict = |id: String, status: &str| crate::mcp::tools::VerificationAddRequest {
        task_id: task.id.clone(), status: status.into(), summary: "Reviewed exact delivery boundary".into(), confidence: Some(0.99),
        issues: None, files_reviewed: Some("fixed.txt".into()), duration_ms: None, verification_type: None, verifier_capability: None, dispatch_id: Some(id),
    };
    let first = dispatch(&a);
    supervisor.cas_verification_add(Parameters(verdict(first.id, "rejected"))).await.unwrap();
    std::fs::write(wt.path().join("fixed.txt"), "correction B\n").unwrap();
    git(wt.path(), &["add", "fixed.txt"]);
    git(wt.path(), &["commit", "-q", "-m", "fix(cas-53bb): correct rejected A at B"]);
    let b = head_sha(wt.path());
    // The worker pushes its actual lane, never the preservation ref.
    git(wt.path(), &["push", "-q", "origin", "factory/worker"]);
    let second = dispatch(&b);
    supervisor.cas_verification_add(Parameters(verdict(second.id, "approved"))).await.unwrap();
    // Exact-head containment remains mandatory even when a sibling owns
    // the live source and tracking must leave the parked boundary alone.
    let mut sibling = worker_task("worker");
    sibling.id = "cas-sibling".into();
    sibling.deliverables.factory_branch_anchor = Some(b.clone());
    tasks.add(&sibling).unwrap();
    let held = worker.cas_task_close(Parameters(base_req(&task.id))).await.unwrap();
    let handoff = held.content.iter().any(|content| matches!(content, rmcp::model::ContentBlock::Text(text) if text.text.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff)));
    let held = format!("{held:?}");
    assert!(handoff && held.contains(&b), "{held}");
    assert_eq!(tasks.get(&task.id).unwrap().deliverables.factory_branch_anchor.as_deref(), Some(a.as_str()));
    sibling.status = TaskStatus::Closed;
    tasks.update(&sibling).unwrap();
    let response = worker.cas_task_close(Parameters(base_req(&task.id))).await.unwrap();
    let handoff = response.content.iter().any(|content| matches!(content, rmcp::model::ContentBlock::Text(text) if text.text.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff)));
    let text = format!("{response:?}");
    let parked = tasks.get(&task.id).unwrap();
    assert_ne!(parked.status, TaskStatus::Closed, "{text}");
    assert!(handoff && text.contains(&b), "{text}");
    assert_eq!(parked.deliverables.factory_branch_anchor.as_deref(), Some(b.as_str()), "{text}");
    // cas-50b2: the reviewed correction appends B to the parked cycle.
    let cycle = cas_store::delivery_cycles(&root, &task.id).unwrap();
    assert_eq!(cycle.iter().map(|c| (c.cycle, c.anchors.clone(), c.ended)).collect::<Vec<_>>(),
        [(1, vec![a.clone(), b.clone()], false)]);
    assert_eq!(parked.deliverables.parked_branch.as_deref(), Some("factory/worker"), "{text}");
    assert_eq!(task_delivery_branch(p, &parked).as_deref(), Some("factory/worker"));
    assert_eq!(rev_parse_local(p, &format!("origin/{preserved}")), a);
    git(p, &["merge", "-q", "--no-ff", "factory/worker", "-m", "merge correction B"]);
    git(p, &["push", "-q", "origin", "main"]);
    let closed = worker.cas_task_close(Parameters(base_req(&task.id))).await.unwrap();
    assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::Closed, "{closed:?}");
    assert!(git_commit_is_ancestor(p, &b, "origin/main"));
    // Keep the backing remote alive through every close-time fetch.
    drop(bare);
}

#[cfg(unix)]
async fn queue_proof_close_cas_4386(case: &str, supervisor_override: bool) -> (Task, String) {
    use crate::mcp::CasService;
    use crate::store::{open_agent_store, open_rule_store, open_skill_store, open_store, open_task_store};
    use cas_types::{Agent, AgentRole, WorkTarget};

    let automatic = case.starts_with("automatic-");
    let case = case.strip_prefix("automatic-").unwrap_or(case);
    let mut env = TestEnvGuard::temp_home();
    let (dir, bare) = handoff_repo();
    let p = dir.path();
    std::fs::create_dir_all(p.join("cas-cli/tests")).unwrap();
    std::fs::write(p.join("delivery.rs"), "pub fn delivery() {}\n").unwrap();
    std::fs::write(p.join("cas-cli/tests/queue_proof_test.rs"), "// integration target\n").unwrap();
    std::fs::write(p.join(".gitignore"), ".cas/\n").unwrap();
    git(p, &["add", ".gitignore", "cas-cli", "delivery.rs"]);
    git(p, &["commit", "-q", "-m", "test(cas-4386): delivery with scoped proof obligation"]);
    let delivery = head_sha(p);
    git(p, &["push", "-q", "origin", "factory/worker"]);
    let mut tree = rev_parse_local(p, "HEAD^{tree}");
    // A queue's synthetic commit and the landed commit may differ while
    // carrying the same tree. Keep that real Git boundary in the fixture.
    git(p, &["checkout", "-q", "-b", "queue"]);
    git(p, &["commit", "-q", "--allow-empty", "-m", "synthetic queue head"]);
    let mut queue = head_sha(p);
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "--no-commit", "factory/worker"]);
    if case == "dropped" {
        // A merge resolution discards the delivery. A deliberate later
        // edit would instead be legitimate supersession under the
        // existing content policy, and must remain accepted.
        git(p, &["rm", "-f", "delivery.rs"]);
    }
    git(p, &["commit", "-q", "-m", "land delivery"]);
    if case == "dropped" {
        tree = rev_parse_local(p, "HEAD^{tree}");
        git(p, &["checkout", "-q", "-b", "queue-dropped"]);
        git(p, &["commit", "-q", "--allow-empty", "-m", "queue proof of dropping merge"]);
        queue = head_sha(p);
        git(p, &["checkout", "-q", "main"]);
    }
    let landed = head_sha(p);
    assert_ne!(landed, queue);
    let before_delivery = rev_parse_local(p, "main~1");
    let before_tree = rev_parse_local(p, "main~1^{tree}");
    std::fs::write(p.join("later.txt"), "unrelated later main change\n").unwrap();
    git(p, &["add", "later.txt"]);
    git(p, &["commit", "-q", "-m", "advance main after the queue landing"]);
    git(p, &["push", "-q", "origin", "main"]);
    if case == "non-default-target" {
        git(p, &["branch", "staging", "main"]);
        git(p, &["push", "-q", "origin", "staging"]);
    }
    let tree = if case == "wrong-tree" { "a".repeat(40) } else { tree };
    let proof_head = if case == "before-delivery" { before_delivery } else { queue };
    let tree = if case == "before-delivery" { before_tree } else { tree };
    let mut run = serde_json::json!({
        "id": 4386, "event": "merge_group", "status": "completed", "conclusion": "success",
        "path": ".github/workflows/ci.yml", "head_sha": proof_head,
        "head_branch": "gh-readonly-queue/main/pr-1415-seed",
        "repository": {"full_name": "acme/epic"},
        "head_repository": {"full_name": "acme/epic"},
    });
    match case {
        "queue-wrapper" | "queue-wrapper-colon" => run["path"] = serde_json::json!(".github/workflows/full-validation.yml"),
        "failed" => run["conclusion"] = serde_json::json!("failure"),
        "pending" => run["status"] = serde_json::json!("in_progress"),
        "wrong-event" => run["event"] = serde_json::json!("pull_request"),
        "wrong-workflow" => run["path"] = serde_json::json!(".github/workflows/lane.yml"),
        "wrong-target" => run["head_branch"] = serde_json::json!("gh-readonly-queue/staging/pr-1415-seed"),
        "wrong-repo" => run["repository"]["full_name"] = serde_json::json!("other/repo"),
        _ => {}
    }
    let artifacts = if case == "no-gate-receipt" { serde_json::json!([]) } else {
        serde_json::json!([{"name": format!("merge-queue-validated-tree-{tree}"), "expired": case == "expired", "workflow_run": {"id": 4386}}])
    };
    let gh = env.home().join("gh");
    crate::test_paths::warm_stub(&gh, &format!(r#"#!/bin/sh
case "$1 $2" in
'repo view') printf '%s\n' '{{"nameWithOwner":"acme/epic"}}' ;;
'api repos/acme/epic/actions/artifacts?name=merge-queue-validated-tree-'*) printf '%s\n' '{{"artifacts":{artifacts}}}' ;;
'api repos/acme/epic/actions/runs/4386') printf '%s\n' '{run}' ;;
'api repos/acme/epic/actions/runs/4386/artifacts?per_page=100') printf '%s\n' '{{"total_count":{},"artifacts":{artifacts}}}' ;;
'api repos/acme/epic/git/commits/'*) printf '%s\n' '{{"sha":"{proof_head}","tree":{{"sha":"{tree}"}}}}' ;;
*) exit 97 ;;
esac
"#, artifacts.as_array().unwrap().len()));
    env.set(crate::github_issue_attach::GH_BIN_ENV, &gh);
    git(p, &["config", &format!("url.{}.insteadOf", bare.path().display()), "https://github.com/acme/epic"]);
    git(p, &["config", "remote.origin.url", "https://github.com/acme/epic"]);

    let root = p.join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    env.set("CAS_ROOT", &root);
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id = \"cas-4386-fixture\"\n[verification]\nenabled = false\n").unwrap();
    open_store(&root).unwrap().init().unwrap();
    open_rule_store(&root).unwrap().init().unwrap();
    open_skill_store(&root).unwrap().init().unwrap();
    let store = open_task_store(&root).unwrap();
    store.init().unwrap();
    let agents = open_agent_store(&root).unwrap();
    agents.init().unwrap();
    agents.register(&Agent::new_with_role("supervisor-id".into(), "supervisor".into(), AgentRole::Supervisor)).unwrap();
    let core = CasCore::with_daemon(root.clone(), None, None);
    core.set_agent_id_for_testing("supervisor-id".into());
    let service = CasService::new(core, None);
    let mut task = worker_task("worker");
    task.id = "cas-4386".into();
    task.status = TaskStatus::AwaitingMerge;
    task.risk = vec![match case {
        "platform" => TaskRisk::Platform,
        "concurrency" => TaskRisk::Concurrency,
        _ => TaskRisk::None,
    }];
    task.deliverables.factory_branch_anchor = Some(delivery.clone());
    task.deliverables.parked_branch = Some("factory/worker".into());
    task.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:cas-4386-fixture".into(),
        target_branch: if case == "non-default-target" { "staging" } else { "main" }.into(),
    });
    // cas-fe831: replay cas-d4310's evidence at supervisor close: the
    // worker tested its exact tip, then the queue landed the delivery.
    // Its capped receipt deliberately has no SCOPED_PROOF base/head.
    task.notes = format!("WORKER TEST test: PASS {delivery} cas test(queue_proof) 1");
    if automatic {
        task.deliverables.green_merge_commit = Some(landed);
    }
    store.add(&task).unwrap();
    let reason = if case == "no-citation" || automatic { "Reviewed delivery" }
        else if case == "queue-wrapper-colon" { "Reviewed delivery; merge_group_run=4386:" }
        else { "Reviewed delivery; merge_group_run=4386" };
    let response = service.task(Parameters(serde_json::from_value(serde_json::json!({
        "action": "close", "id": task.id, "commit_receipt": delivery,
        "supervisor_override": supervisor_override, "reason": reason,
    })).unwrap())).await.unwrap();
    if matches!(case, "concurrency" | "no-citation") {
        let code = if case == "concurrency" { "G-76" } else { "G-79" };
        let events = crate::store::open_event_store(&root).unwrap()
            .list_by_type(cas_types::EventType::GateRefused, 100).unwrap();
        let facts: Vec<_> = events.iter().filter(|event| event.entity_id == code).collect();
        assert_eq!(facts.len(), 1, "{response:?}");
        assert_eq!(facts[0].metadata.as_ref().unwrap()["task_id"], task.id);
        assert_ne!(response.is_error, Some(true), "{response:?}");
    }
    (store.get(&task.id).unwrap(), format!("{response:?}"))
}

#[cfg(unix)]
#[tokio::test]
async fn merged_concurrency_close_warns_once_and_counts_g76_cas_d8b0() {
    let (task, text) = queue_proof_close_cas_4386("concurrency", false).await;
    assert_eq!(task.status, TaskStatus::Closed, "{text}");
    assert_eq!(task.risk, vec![TaskRisk::Concurrency]);
    assert_eq!(task.notes.matches("[G-76]").count(), 1, "{}", task.notes);
    assert!(!has_loaded_proof_note(&task.notes));
}

#[cfg(unix)]
#[tokio::test]
async fn merged_close_without_scoped_receipt_warns_once_and_counts_g79_cas_d8b0() {
    let (task, text) = queue_proof_close_cas_4386("no-citation", false).await;
    assert_eq!(task.status, TaskStatus::Closed, "{text}");
    assert_eq!(task.notes.matches("[G-79]").count(), 1, "{}", task.notes);
    assert!(scoped_proof_note_base(&task.notes).is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn supervisor_close_reuses_landed_queue_proof_cas_4386() {
    for case in ["green", "queue-wrapper", "queue-wrapper-colon"] {
        let (task, text) = queue_proof_close_cas_4386(case, true).await;
        assert_eq!(task.status, TaskStatus::Closed, "{case}: {text}");
        assert!(task.notes.contains("MERGE_QUEUE_PROOF:"), "{}", task.notes);
        assert!(task.notes.contains("run=4386"), "{}", task.notes);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn direct_to_main_close_reuses_queue_after_capped_receipt_cas_d4310_cas_fe831() {
    for case in ["green", "automatic-green", "automatic-queue-wrapper"] {
        let (task, text) = queue_proof_close_cas_4386(case, false).await;
        assert_eq!(task.status, TaskStatus::Closed, "{case}: {text}");
        assert!(task.notes.contains("MERGE_QUEUE_PROOF:"), "{case}: {}", task.notes);
        assert!(!task.notes.contains("supervisor_override=true accepted"), "{case}: {}", task.notes);
        assert!(!task.notes.contains("SCOPED_PROOF:"), "{case}: {}", task.notes);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn supervisor_close_warns_without_queue_proof_cas_4386() {
    for case in ["no-citation", "failed", "pending", "wrong-event", "wrong-workflow", "wrong-target", "wrong-repo", "wrong-tree", "before-delivery", "no-gate-receipt", "expired"] {
        let cases = if case == "no-citation" {
            vec![(case.to_string(), true)]
        } else {
            vec![(case.to_string(), true), (format!("automatic-{case}"), false)]
        };
        for (case, supervisor_override) in cases {
            let (task, text) = queue_proof_close_cas_4386(&case, supervisor_override).await;
            assert_eq!(task.status, TaskStatus::Closed, "{case}: {text}");
            assert_eq!(task.notes.matches("[G-79]").count(), 1, "{case}: {text}");
            assert!(!task.notes.contains("MERGE_QUEUE_PROOF:"), "{case}: {}", task.notes);
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn supervisor_queue_proof_keeps_delivery_content_gate_cas_4386() {
    for (case, supervisor_override) in [("dropped", true), ("automatic-dropped", false)] {
        let (task, text) = queue_proof_close_cas_4386(case, supervisor_override).await;
        assert_ne!(task.status, TaskStatus::Closed, "{case}: {text}");
        assert!(text.contains("DELIVERY CONTENT DROPPED"), "{case}: {text}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn ordinary_queue_proof_preserves_risk_and_target_gates_cas_fe831() {
    for (case, refusal) in [
        ("platform", "platform_proof"),
    ] {
        let (task, text) = queue_proof_close_cas_4386(case, false).await;
        assert_ne!(task.status, TaskStatus::Closed, "{case}: {text}");
        assert!(text.contains(refusal), "{case}: {text}");
    }
}

#[test]
fn matching_epic_assembly_proves_supervisor_close_without_worker_receipt_cas_d1ee() {
    let dir = init_factory_repo("worker");
    let repo = dir.path();
    let old = head_sha(repo);
    commit_file_at(repo, "delivery.rs", "// delivery\n", "2026-08-04T12:00:00Z");
    let delivery = head_sha(repo);
    let task = worker_task("worker");
    let notes = format!(
        "ASSEMBLY_PROOF: head={delivery} result=PASS command=cargo nextest run --workspace log=assembly.log"
    );
    let covered = matching_assembly_proof(&notes, repo, Some(&delivery));
    assert!(covered.is_some());
    let proofs = if covered.is_some() {
        BuildProofs::DeferredToAssembly
    } else {
        BuildProofs::Required
    };
    let mut task = task;
    task.risk = vec![TaskRisk::Concurrency];
    validate_risk_close_proofs_with_base_and_target_and_cache(
        &task,
        &["cas-cli/src/retrieval_eval.rs".into()],
        repo,
        repo,
        Some(&old),
        Some(&delivery),
        proofs,
        "macOS",
        &mut ScopedProofTargetCache::default(),
    )
    .unwrap();
    assert!(
        matching_assembly_proof(
            &format!("ASSEMBLY_PROOF: head={old} result=PASS"),
            repo,
            Some(&delivery)
        )
        .is_none()
    );
    assert!(
        matching_assembly_proof(
            &format!("{notes}\nASSEMBLY_PROOF: head={delivery} result=FAIL"),
            repo,
            Some(&delivery)
        )
        .is_none()
    );
    assert!(
        matching_assembly_proof("ASSEMBLY_PROOF: result=PASS", repo, Some(&delivery)).is_none()
    );
}

#[test]
fn request_changes_measures_current_delivery_and_reviewed_drop_is_explicit_cas_d1ee() {
    let dir = init_factory_repo("worker");
    let repo = dir.path();
    commit_file_at(
        repo,
        "delivery.rs",
        "// original delivery\n",
        "2026-08-04T12:00:00Z",
    );
    let original = head_sha(repo);
    git(repo, &["checkout", "-q", "main"]);
    git(
        repo,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-s",
            "ours",
            "factory/worker",
            "-m",
            "reviewed integration resolution",
        ],
    );
    let current = head_sha(repo);
    git(repo, &["checkout", "-q", "factory/worker"]);
    git(repo, &["merge", "--ff-only", "main"]);
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(original.clone());
    let req = base_req(&task.id);
    assert!(matches!(
        run_factory_branch_merge_gate(&task, &req, "main", repo),
        MergeStateGateOutcome::Reject(_)
    ));

    let mut window = window_at(0, "supervisor content review");
    window.supervisor_override_reason = Some("reviewed risk mismatch".into());
    let attribution = TaskCommitAttribution {
        receipt: None,
        window: Some(&window),
    };
    assert!(matches!(
        run_factory_branch_merge_gate_with_attribution(&task, &req, "main", repo, attribution),
        MergeStateGateOutcome::Reject(_)
    ));
    window.supervisor_override_reason = Some(format!(
        "reviewed-drop: {current} -- original lines intentionally replaced by the approved sibling"
    ));
    let outcome = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        repo,
        TaskCommitAttribution {
            receipt: None,
            window: Some(&window),
        },
    );
    assert!(matches!(outcome, MergeStateGateOutcome::Reject(_)),
        "a dropping merge is not a superseding first-parent edit: {outcome:?}");
    assert!(reviewed_delivery_drop_reason(Some("reviewed-drop: ")).is_none());
    let _ = validate_task_commit_receipt(repo, &original, "main", &window)
        .unwrap_err();
    commit_file_at(
        repo,
        "unmerged.rs",
        "// never integrated\n",
        "2026-08-04T12:02:00Z",
    );
    let unmerged = head_sha(repo);
    let outcome = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        repo,
        TaskCommitAttribution {
            receipt: Some(&unmerged),
            window: Some(&window),
        },
    );
    assert!(
        matches!(outcome, MergeStateGateOutcome::Reject(_)),
        "reviewed drop must not waive unmerged work: {outcome:?}"
    );
    // Restore the exact already-approved target for the fresh-cycle case.
    git(repo, &["checkout", "-q", "-B", "factory/worker", &current]);

    let root = tempfile::tempdir().unwrap();
    let store = cas_store::SqliteTaskStore::open(root.path()).unwrap();
    cas_store::TaskStore::init(&store).unwrap();
    cas_store::TaskStore::add(&store, &task).unwrap();
    cas_store::request_changes_for_parked_delivery(
        root.path(),
        &task.id,
        "supervisor",
        "Re-deliver the approved current target; no code change required",
    )
    .unwrap();
    let mut fresh = cas_store::TaskStore::get(&store, &task.id).unwrap();
    assert!(fresh.deliverables.factory_branch_anchor.is_none());
    assert!(
        fresh
            .deliverables
            .historical_factory_branch_anchors
            .contains(&original)
    );
    fresh.status = TaskStatus::InProgress;
    // History remains attribution evidence, never the active content anchor.
    let mut fresh_window = window_at(0, "fresh reviewed delivery");
    fresh_window.identity = task_commit_identity(&fresh, None);
    let outcome = run_factory_branch_merge_gate_with_attribution(
        &fresh,
        &req,
        "main",
        repo,
        TaskCommitAttribution {
            receipt: Some(&current),
            window: Some(&fresh_window),
        },
    );
    assert!(
        matches!(outcome, MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_)),
        "{outcome:?}"
    );
    fresh.status = TaskStatus::AwaitingMerge;
    fresh.deliverables.factory_branch_anchor = Some(current);
    assert!(matches!(
        run_factory_branch_merge_gate(&fresh, &req, "main", repo),
        MergeStateGateOutcome::ProceedWithNote(_)
    ));
}

#[test]
fn supervisor_override_uses_merged_anchor_after_worker_branch_moves_cas_46c2() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    commit_file_at(p, "delivered.rs", "// delivered\n", "2026-08-04T12:00:00Z");
    let anchor = head_sha(p);
    assert!(!supervisor_merged_anchor_close(true, Some(&anchor), p, "main"));
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", &anchor, "-m", "merge exact SHA"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["checkout", "-q", "-b", "factory/worker-cas-next"]);
    assert!(supervisor_merged_anchor_close(true, Some(&anchor), p, "main"));
    assert!(!supervisor_merged_anchor_close(false, Some(&anchor), p, "main"));
    assert!(!supervisor_merged_anchor_close(true, None, p, "main"));
    commit_file_at(p, "next.rs", "// unrelated next task\n", "2026-08-04T12:02:00Z");
    let next_head = head_sha(p);
    assert_eq!(close_delivered_tip(p, None, Some(&anchor)), Some(anchor.clone()));
    assert_ne!(close_delivered_tip(p, None, Some(&anchor)), Some(next_head.clone()));
    let assembly_head = rev_parse_local(p, "main");
    let assembly_note = format!("ASSEMBLY_PROOF: head={assembly_head} result=PASS");
    let line = assembly_proof_line(&assembly_note).unwrap();
    let tested_head = scoped_proof_receipt_field(&line, "head=").unwrap();
    let delivered = close_delivered_tip(p, None, Some(&anchor)).unwrap();
    assert!(git_commit_is_ancestor(p, &delivered, &tested_head));
    assert!(!git_commit_is_ancestor(p, &next_head, &tested_head));
    assert!(commit_is_merged_into_parent(p, &anchor, "main"));
}

/// cas-dc1b (M03): PreToolUse denies `git push origin` for local_merge
/// delivery, so MERGE REQUIRED must not tell such a worker to push or
/// open a PR; it asks the supervisor for the local merge instead. Both
/// the trunk-parent and epic-parent remediations are covered.
#[test]
fn local_merge_merge_required_remediation_never_suggests_a_push() {
    let dir = init_factory_repo("worker");
    std::fs::write(dir.path().join("a.rs"), "// a\n").unwrap();
    git(dir.path(), &["add", "a.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "feat: a"]);
    git(dir.path(), &["branch", "epic/local-lane", "main"]);

    let mut task = worker_task("worker");
    task.delivery_mode = cas_types::DeliveryMode::LocalMerge;
    let req = base_req(&task.id);
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_FACTORY_WORKER_CLI", Some("claude")),
        ("CAS_FACTORY_SUPERVISOR_CLI", Some("claude")),
    ]);

    for parent in ["main", "epic/local-lane"] {
        match run_factory_branch_merge_gate(&task, &req, parent, dir.path()) {
            MergeStateGateOutcome::Reject(msg) => {
                assert!(msg.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{parent}: {msg}");
                assert!(
                    !msg.contains("If this gate has now refused you twice"),
                    "routine merge handoff must not suggest a premise stop: {msg}"
                );
                assert!(!msg.contains("git push origin"), "{parent}: {msg}");
                assert!(!msg.contains("Open a PR targeting"), "{parent}: {msg}");
                assert!(msg.contains("merge_request=true"), "{parent}: {msg}");
                assert!(
                    msg.contains(&format!("task action=close id={}`", task.id)),
                    "{parent}: retry must be a complete command: {msg}"
                );
            }
            other => panic!("{parent}: expected Reject, got {other:?}"),
        }
    }
}

#[test]
fn worker_task_close_on_local_epic_branch_points_at_supervisor_merge_not_pr() {
    // cas-c631: when the parent branch is a local-only `epic/<slug>`
    // branch (the supervisor's EPIC workflow convention — never pushed
    // to origin), the remediation must NOT tell the worker to open a PR
    // against it (that `gh pr create --base epic/<slug>` call fails with
    // no matching origin ref — the exact recurring friction this task
    // fixes). It must instead hand the worker a push + supervisor-merge
    // handoff.
    let parent = "epic/epic-triage-fix-the-docs-requests-bug-backlog-veri-cas-fff9";
    let dir = init_factory_repo_with_parent("worker", parent);
    std::fs::write(dir.path().join("a.rs"), "// a\n").unwrap();
    git(dir.path(), &["add", "a.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "feat: a"]);
    let expected_tip = resolve_branch_sha(dir.path(), "factory/worker")
        .expect("factory branch tip should resolve");

    let task = worker_task("worker");
    let req = base_req(&task.id);
    let mut env =
        TestEnvGuard::with_optional_vars(&[("CAS_FACTORY_WORKER_CLI", Some("claude"))]);

    for (harness, coord) in [
        ("claude", "mcp__cas__coordination"),
        ("codex", "mcp__cs__coordination"),
        ("grok", "cas__coordination"),
        ("opencode", "cas_coordination"),
    ] {
        env.set("CAS_FACTORY_WORKER_CLI", harness);
        env.set("CAS_FACTORY_SUPERVISOR_CLI", "codex");
        let out = run_factory_branch_merge_gate(&task, &req, parent, dir.path());

        match out {
            MergeStateGateOutcome::Reject(msg) => {
                assert!(msg.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "missing header: {msg}");
                let prefix = coord.strip_suffix("coordination").unwrap();
                assert!(msg.contains(&format!("{prefix}task action=close")), "{msg}");
                assert!(
                    msg.contains("mcp__cs__task action=request_changes"),
                    "{msg}"
                );
                assert!(
                    msg.contains("factory/worker"),
                    "missing factory branch name: {msg}"
                );
                assert!(msg.contains(parent), "missing parent branch name: {msg}");
                assert!(
                    msg.contains("supervisor_override=true"),
                    "remediation must still call out bypass-immunity: {msg}"
                );
                assert!(
                    !msg.contains("Open a PR targeting"),
                    "must NOT tell the worker to open a PR against a local-only \
                         epic branch: {msg}"
                );
                assert!(
                    msg.contains("do NOT run `gh pr create"),
                    "must explicitly warn against gh pr create on the missing \
                         origin ref: {msg}"
                );
                assert!(
                    msg.contains("supervisor to merge"),
                    "must hand the worker a supervisor-merge-request handoff: {msg}"
                );
                assert!(
                    msg.contains(&format!("`{coord} action=inbox_poll`"))
                        && msg.contains(&format!("`{coord} action=message"))
                        && msg.contains("`No unread messages`")
                        && !msg.contains("daemon transport delivery")
                        && !msg.contains("at-most-once"),
                    "{harness} remediation must use its harness-resolved inbox and \
                         message APIs and require drain-until-empty polling, without \
                         polling internals (cas-90e8): {msg}"
                );
                assert!(
                    msg.contains(&expected_tip),
                    "escalation template must include the current branch tip {expected_tip}: {msg}"
                );
                assert!(
                    msg.contains(&format!("task_id={}", task.id)),
                    "structured merge request must carry the parked task identity: {msg}"
                );
                assert!(
                    msg.contains("merge_request=true summary=\"...\" message=\"...\"")
                        && !msg.contains("Fresh after draining"),
                    "the merge request names its fields but does not dictate the \
                         worker's wording (cas-90e8): {msg}"
                );
                let poll = msg.find("action=inbox_poll").expect("poll step");
                let push = msg.find("Push factory/worker").expect("push step");
                let escalation = msg.find("action=message").expect("escalation step");
                assert!(
                    poll < push && poll < escalation,
                    "polling must precede push/escalation steps for {harness}: {msg}"
                );
            }
            other => panic!("expected Reject for stranded factory branch, got {other:?}"),
        }
    }
}

/// cas-355d (GH #141): when the `epic/<slug>` parent branch IS pushed to
/// origin, the rejection must not assert the opposite. The old wording
/// hardcoded "is a local-only epic branch (not pushed to origin) ... the
/// PR will fail" off the *name* alone, sending workers to re-push a branch
/// that was already published while the real gap — their branch not merged
/// into the epic tip — went unnamed.
#[test]
fn pushed_epic_branch_rejection_names_the_merge_gap_not_a_missing_push_cas_355d() {
    let bare = tempfile::tempdir().unwrap();
    let bare_status = crate::bounded_process::Command::new("git")
        .args(["init", "-q", "--bare"])
        .current_dir(bare.path())
        .status()
        .expect("git init --bare");
    assert!(bare_status.success());

    let parent = "epic/x";
    let dir = init_factory_repo_with_parent("worker", parent);
    let p = dir.path();
    git(
        p,
        &["remote", "add", "origin", bare.path().to_str().unwrap()],
    );
    // Publish the epic branch: origin/epic/x exists AND matches local.
    git(p, &["push", "-q", "origin", parent]);
    assert!(
        git_ref_exists(p, "origin/epic/x"),
        "precondition: origin/epic/x must resolve"
    );
    assert_eq!(
        resolve_branch_sha(p, parent),
        resolve_branch_sha(p, "origin/epic/x"),
        "precondition: local and origin epic tips must match"
    );

    // Unmerged worker commit → the gate rejects.
    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: a"]);

    let task = worker_task("worker");
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, parent, p);

    match out {
        MergeStateGateOutcome::Reject(msg) => {
            assert!(
                !msg.contains("local-only"),
                "must not call a published epic branch local-only: {msg}"
            );
            assert!(
                !msg.contains("not pushed to origin"),
                "must not claim an unverified missing push: {msg}"
            );
            assert!(
                msg.contains("cached origin ref") && msg.contains("does not verify live publication"),
                "must state the scope of the observed ref: {msg}"
            );
            assert!(
                msg.contains("not merged into the epic tip"),
                "must name the real gap (unmerged worker branch): {msg}"
            );
            // The epic handoff STYLE is unchanged: still no PR instruction,
            // still a supervisor-merge request.
            assert!(
                !msg.contains("Open a PR targeting"),
                "epic parents never get PR instructions: {msg}"
            );
            assert!(
                msg.contains("NOT run `gh pr create --base epic/x`"),
                "must still steer away from gh pr create: {msg}"
            );
            assert!(
                msg.contains("supervisor to merge"),
                "must still hand off a supervisor merge: {msg}"
            );
        }
        other => panic!("expected Reject for stranded factory branch, got {other:?}"),
    }
}

#[test]
fn worker_task_close_succeeds_when_factory_branch_merged() {
    // factory/worker has no commits beyond main → 0 stranded → Proceed.
    let dir = init_factory_repo("worker");
    let task = worker_task("worker");
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", dir.path());
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed),
        "fully-merged factory branch must allow close, got {out:?}"
    );
}

/// cas-ff65 (GH #202): a local-only epic ref is shared by the supervisor's
/// merge and the worker's close gate. Once `worktree_merge` updates that
/// ref, the very next close must resolve the moved ref and proceed; it must
/// not wait for a periodic repository-view refresh.
#[test]
fn immediate_close_after_local_epic_merge_proceeds_cas_ff65() {
    let parent = "epic/close-live-ref";
    let dir = init_factory_repo_with_parent("worker", parent);
    let p = dir.path();

    std::fs::write(p.join("delivered.rs"), "// worker delivery\n").unwrap();
    git(p, &["add", "delivered.rs"]);
    git(p, &["commit", "-q", "-m", "feat: delivered work"]);

    let task = worker_task("worker");
    let req = base_req(&task.id);
    assert!(
        matches!(
            run_factory_branch_merge_gate(&task, &req, parent, p),
            MergeStateGateOutcome::Reject(_)
        ),
        "precondition: unmerged worker work must require a merge"
    );

    // Mirrors the supervisor's local-only epic merge. There is
    // deliberately no origin remote to rescue this path: the moved local
    // ref itself is the authority the immediate close must observe.
    git(p, &["checkout", "-q", parent]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "factory/worker",
            "-m",
            "merge worker delivery",
        ],
    );
    git(p, &["checkout", "-q", "factory/worker"]);

    assert!(
        matches!(
            run_factory_branch_merge_gate(&task, &req, parent, p),
            MergeStateGateOutcome::Proceed
        ),
        "the close immediately following a local epic merge must see the live ref"
    );
}

/// Negative companion to the immediate-merge regression: local-only
/// branches remain fail-closed until the supervisor actually integrates
/// the worker tip.
#[test]
fn local_only_epic_without_merge_still_rejects_cas_ff65() {
    let parent = "epic/close-live-ref";
    let dir = init_factory_repo_with_parent("worker", parent);
    let p = dir.path();
    std::fs::write(p.join("stranded.rs"), "// not merged\n").unwrap();
    git(p, &["add", "stranded.rs"]);
    git(p, &["commit", "-q", "-m", "feat: stranded work"]);
    let target_tip = rev_parse_local(p, parent);
    let unreachable_tip = rev_parse_local(p, "factory/worker");

    let task = worker_task("worker");
    let req = base_req(&task.id);
    match run_factory_branch_merge_gate(&task, &req, parent, p) {
        MergeStateGateOutcome::Reject(msg) => assert!(
            msg.contains(&format!(
                "targets={parent}@{target_tip},origin/{parent}@absent"
            )) && msg.contains(&unreachable_tip)
                && msg.contains("origin_fetch_attempted=true"),
            "local-only rejection must carry the self-diagnosing receipt: {msg}"
        ),
        other => panic!(
            "an unchanged local-only epic ref must still reject genuinely unmerged work, got {other:?}"
        ),
    }
}

#[test]
fn worker_task_close_with_bypass_still_rejects_on_unmerged() {
    // Confirms `supervisor_override=true` does NOT skip the
    // merge-state guard. Demonstrated at the type level — the
    // gate function does not consume the bypass flag — and at
    // the behavioral level by setting bypass=Some(true) on the
    // request and asserting the gate still rejects.
    let dir = init_factory_repo("worker");
    std::fs::write(dir.path().join("evil.rs"), "// stranded\n").unwrap();
    git(dir.path(), &["add", "evil.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "feat: stranded"]);

    let task = worker_task("worker");
    let mut req = base_req(&task.id);
    req.supervisor_override = Some(true);
    req.reason = Some("supervisor wants to skip review".to_string());

    let out = run_factory_branch_merge_gate(&task, &req, "main", dir.path());
    match out {
        MergeStateGateOutcome::Reject(msg) => {
            assert!(
                msg.contains("supervisor_override=true"),
                "rejection message must spell out bypass-immunity policy: {msg}"
            );
        }
        other => panic!("supervisor_override must NOT skip merge-state guard, got {other:?}"),
    }
}

#[test]
fn worker_task_close_skipped_for_epic_type() {
    // The epic-close path is owned by check_unmerged_epic_branches
    // (line 161-182) which works at the epic-id branch namespace.
    // This per-task guard MUST NOT fire on epic-type tasks even
    // if their `assignee` field happens to be set (e.g.,
    // supervisor self-assigned an epic).
    let dir = init_factory_repo("worker");
    std::fs::write(dir.path().join("c.rs"), "// c\n").unwrap();
    git(dir.path(), &["add", "c.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "feat: c"]);

    let task = epic_task(Some("worker"));
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", dir.path());
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed),
        "epic-type task must skip the per-task guard, got {out:?}"
    );
}

#[test]
fn worker_task_close_skipped_for_no_assignee() {
    // Orphan tasks have no factory branch convention to resolve.
    // The guard must Proceed (covered by NoAssignee verification
    // policy elsewhere; here we just need it not to false-reject).
    let dir = init_factory_repo("worker");
    // Stranded commits exist on factory/worker, but our task has no assignee.
    std::fs::write(dir.path().join("d.rs"), "// d\n").unwrap();
    git(dir.path(), &["add", "d.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "feat: d"]);

    let mut task = worker_task("worker");
    task.assignee = None;
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", dir.path());
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed),
        "no-assignee task must skip the guard, got {out:?}"
    );
}

#[test]
fn worker_task_close_handles_missing_factory_branch() {
    // Worker convention is `factory/<assignee>`, but for a fresh
    // repo where no such branch ref exists, the guard must
    // Proceed (treat-as-merged) instead of false-rejecting. This
    // mirrors check_additive_only_branch_violations' graceful
    // degradation when git can't reason about history.
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", "main"]);
    std::fs::write(p.join("seed.txt"), "seed\n").unwrap();
    git(p, &["add", "seed.txt"]);
    git(p, &["commit", "-q", "-m", "seed"]);
    // Note: no `factory/ghost` branch is created.

    let task = worker_task("ghost");
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", dir.path());
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed),
        "missing factory branch must be treated as merged (graceful pass), got {out:?}"
    );
}

#[test]
fn cleared_no_code_missing_factory_branch_closes_on_external_proof_cas_3067() {
    let bare = tempfile::tempdir().unwrap();
    git(bare.path(), &["init", "-q", "--bare"]);
    let dir = init_factory_repo("deleted-worker");
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    git(p, &["branch", "-D", "factory/deleted-worker"]);
    git(p, &["remote", "add", "origin", bare.path().to_str().unwrap()]);
    git(p, &["push", "-q", "origin", "main"]);
    let mut task = worker_task("deleted-worker");
    task.status = TaskStatus::Open;
    task.task_type = TaskType::Chore;
    task.execution_note = Some("no-code".into());
    task.external_ref = Some("https://github.com/example/cloud/pull/123".into());
    // Result of the supervisor's proof_scope_fix target_repo="": the
    // active code target and delivery anchor have been cleared.
    task.deliverables.work_target = None;
    task.deliverables.factory_branch_anchor = None;
    task.deliverables.parked_branch = Some("factory/deleted-worker".into());
    let outcome = run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p);
    match outcome {
        MergeStateGateOutcome::ProceedWithNote(note) => {
            assert!(note.contains(task.external_ref.as_deref().unwrap()), "{note}");
            assert!(note.contains("factory/deleted-worker"), "{note}");
            assert!(note.contains("missing"), "{note}");
        }
        other => panic!("cleared no-code delivery must use external proof, not count a missing ref: {other:?}"),
    }
}

#[tokio::test]
async fn missing_lane_scope_repair_closes_through_handler_cas_3067() {
    use crate::mcp::CasService;
    use crate::store::{
        open_agent_store, open_rule_store, open_skill_store, open_store, open_task_store,
    };
    use cas_types::{Agent, AgentRole, WorkTarget};

    let mut env = TestEnvGuard::temp_home();
    let (dir, _bare) = handoff_repo();
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    git(p, &["branch", "-D", "factory/worker"]);
    let cas_dir = p.join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    env.set("CAS_ROOT", &cas_dir);
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    std::fs::write(
        cas_dir.join("config.toml"),
        "[verification]\nenabled = false\n",
    )
    .unwrap();
    open_store(&cas_dir).unwrap().init().unwrap();
    open_rule_store(&cas_dir).unwrap().init().unwrap();
    open_skill_store(&cas_dir).unwrap().init().unwrap();
    let store = open_task_store(&cas_dir).unwrap();
    store.init().unwrap();
    let agents = open_agent_store(&cas_dir).unwrap();
    agents.init().unwrap();
    let actor = "cas-3067-supervisor";
    agents
        .register(&Agent::new_with_role(
            actor.into(),
            "supervisor".into(),
            AgentRole::Supervisor,
        ))
        .unwrap();
    let core = CasCore::with_daemon(cas_dir.clone(), None, None);
    core.set_agent_id_for_testing(actor.into());
    let service = CasService::new(core, None);
    let mut task = worker_task("worker");
    task.task_type = TaskType::Chore;
    task.risk = vec![TaskRisk::None];
    task.deliverables.files_changed = vec!["product.rs".into()];
    store.add(&task).unwrap();

    // Recorded code with missing delivery evidence must leave the task
    // active, without parking a nonexistent branch or merge-tree preflight.
    let request = serde_json::from_value(serde_json::json!({
        "action": "close", "id": task.id, "reason": "Delivery claimed"
    }))
    .unwrap();
    let response = service.task(Parameters(request)).await.unwrap();
    let text = response
        .content
        .into_iter()
        .filter_map(|content| match content {
            rmcp::model::ContentBlock::Text(text) => Some(text.text),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("FACTORY BRANCH MISSING"), "{text}");
    assert!(
        !text.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff)
            && !text.contains("merge-tree")
            && !text.contains("git push"),
        "{text}"
    );
    assert_eq!(store.get(&task.id).unwrap().status, TaskStatus::InProgress);
    assert!(
        store
            .get(&task.id)
            .unwrap()
            .deliverables
            .parked_branch
            .is_none()
    );

    // Reproduce the supervisor's real correction of stale code scope.
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.files_changed.clear();
    task.execution_note = Some("no-code".into());
    task.external_ref = Some("https://example.test/cloud/pull/123".into());
    task.deliverables.work_target = Some(WorkTarget {
        repo_selector: p.to_str().unwrap().into(),
        target_branch: "main".into(),
    });
    // The deleted lane had no usable anchor; scope repair must not
    // discard a retained code anchor to authorize external delivery.
    task.deliverables.factory_branch_anchor = None;
    task.deliverables.parked_branch = Some("factory/worker".into());
    store.update(&task).unwrap();
    let request = serde_json::from_value(serde_json::json!({
        "action": "update", "id": task.id, "proof_scope_fix": true,
        "target_repo": "", "reason": "Reviewed external-only delivery"
    }))
    .unwrap();
    let corrected = service.task(Parameters(request)).await.unwrap();
    assert_ne!(corrected.is_error, Some(true), "{corrected:?}");
    let repaired = store.get(&task.id).unwrap();
    assert_eq!(repaired.status, TaskStatus::Open);
    assert!(repaired.deliverables.work_target.is_none());
    assert!(repaired.deliverables.factory_branch_anchor.is_none());
    let request = serde_json::from_value(serde_json::json!({
        "action": "close", "id": task.id, "reason": "External delivery proven"
    }))
    .unwrap();
    let response = service.task(Parameters(request)).await.unwrap();
    assert_ne!(response.is_error, Some(true), "{response:?}");
    let closed = store.get(&task.id).unwrap();
    assert_eq!(closed.status, TaskStatus::Closed, "{response:?}");
    assert!(
        closed.notes.contains("external_ref")
            && closed.notes.contains("missing locally and on origin"),
        "{}",
        closed.notes
    );
}

#[tokio::test]
async fn shipped_anchor_closes_without_replaying_park_paperwork_cas_4cbf() {
    use crate::mcp::CasService;
    use cas_types::{Agent, AgentRole, FactoryBranchStart, WorkTarget};
    let mut env = TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path();
    git(repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join(".gitignore"), ".cas/\n").unwrap();
    git(repo, &["add", ".gitignore"]);
    git(repo, &["commit", "-qm", "base"]);
    let base = rev_parse_local(repo, "HEAD");
    std::fs::write(repo.join("release.rs"), "fn shipped() {}\n").unwrap();
    git(repo, &["add", "release.rs"]);
    git(repo, &["commit", "-qm", "fix(cas-4cbf1): shipped implementation"]);
    let shipped = rev_parse_local(repo, "HEAD");
    git(repo, &["update-ref", "refs/remotes/origin/main", &shipped]);
    git(repo, &["tag", "v0.1.0", &shipped]);
    git(repo, &["checkout", "-qb", "unshipped"]);
    std::fs::write(repo.join("pending.rs"), "fn pending() {}\n").unwrap();
    git(repo, &["add", "pending.rs"]);
    git(repo, &["commit", "-qm", "new unshipped cycle"]);
    let unshipped = rev_parse_local(repo, "HEAD");
    git(repo, &["checkout", "-q", "main"]);
    let root = crate::store::init_cas_dir(repo).unwrap();
    std::fs::write(root.join("config.toml"),
        "[project]\ncanonical_id='shipped-close-fixture'\n[verification]\nenabled=false\n").unwrap();
    env.set("CAS_ROOT", &root);
    env.set("CAS_CLONE_PATH", repo);
    env.set("CAS_AGENT_ROLE", "supervisor");
    let _cwd = env.enter_dir(repo);
    let actor = "shipped-close-supervisor";
    crate::store::open_agent_store(&root).unwrap().register(&Agent::new_with_role(
        actor.into(), "supervisor".into(), AgentRole::Supervisor)).unwrap();
    let store = crate::store::open_task_store(&root).unwrap();
    let core = CasCore::with_daemon(root.clone(), None, None);
    core.set_agent_id_for_testing(actor.into());
    let service = CasService::new(core, None);
    for (index, case) in ["shipped", "unshipped", "retired", "new-cycle", "foreign-receipt", "rejected"].into_iter().enumerate() {
        let id = format!("cas-4cbf{}", index + 1);
        let mut task = worker_task("retired-peer-worker");
        task.id = id.clone();
        task.status = TaskStatus::AwaitingMerge;
        task.task_type = TaskType::Bug;
        task.risk = vec![TaskRisk::None];
        task.origin_project = Some("shipped-close-fixture".into());
        task.worktree_id = Some("retired-peer-worktree".into());
        let target = WorkTarget { repo_selector: "project:shipped-close-fixture".into(), target_branch: "main".into() };
        task.deliverables.work_target = Some(target.clone());
        task.deliverables.factory_branch_start = Some(FactoryBranchStart {
            work_target: target, branch: "factory/retired-peer-worker".into(), assignee: "retired-peer-worker".into(),
            base_sha: if case == "new-cycle" { unshipped.clone() } else { base.clone() },
        });
        task.deliverables.factory_branch_anchor = (case != "retired").then(||
            if case == "unshipped" { unshipped.clone() } else { shipped.clone() });
        if case == "retired" { task.deliverables.historical_factory_branch_anchors.push(shipped.clone()); }
        store.add(&task).unwrap();
        cas_store::create_verification_dispatch_bound(&root, &id, "task-verifier", actor,
            &cas_types::VerificationProofBoundary::task(),
            chrono::Utc::now() + chrono::Duration::hours(1), false).unwrap();
        cas_store::timeout_verification_dispatch(&root, &id,
            chrono::Utc::now() + chrono::Duration::hours(2)).unwrap();
        if case == "rejected" {
            let mut verdict = Verification::rejected("ver-shipped-rejected".into(), id.clone(), "fixture rejection".into(), Vec::new());
            verdict.provenance = cas_types::VerificationProvenance::System;
            cas_store::add_system_verification(&root, &verdict).unwrap();
        }
        let response = service.task(Parameters(serde_json::from_value(serde_json::json!({
            "action":"close", "id":id, "reason":"shipped delivery ancestry proof",
            "commit_receipt":if case == "foreign-receipt" { &base } else if case == "unshipped" { &unshipped } else { &shipped },
        })).unwrap())).await.unwrap();
        let closes = case == "shipped";
        assert_eq!(response.is_error == Some(true), !closes, "{case}: {response:?}");
        assert_eq!(store.get(&id).unwrap().status == TaskStatus::Closed, closes, "{case}");
    }
}

/// cas-4b22 (GH #1513): a delivery already shipped by a merged PR closes
/// through one supervisor override with its merge SHA. A blocker whose
/// own delivery is on its target no longer holds the close, and the
/// timed-out verifier dispatch passes only when the reason names it.
#[tokio::test]
async fn shipped_override_close_passes_batch_pending_blocker_and_named_timeout_cas_5bbe() {
    use crate::mcp::CasService;
    use crate::store::{
        open_agent_store, open_rule_store, open_skill_store, open_store, open_task_store,
        open_worktree_store,
    };
    use cas_types::{Agent, AgentRole, Dependency, DependencyType, WorkTarget, Worktree};

    let mut env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", "main"]);
    std::fs::write(p.join(".gitignore"), ".cas/\n").unwrap();
    git(p, &["add", ".gitignore"]);
    git(p, &["commit", "-q", "-m", "seed"]);
    let blocker_anchor = rev_parse_local(p, "HEAD");
    let cas_dir = p.join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    std::fs::write(
        cas_dir.join("config.toml"),
        "[project]\ncanonical_id = \"cas-4b22-fixture\"\n\n[verification]\nenabled = false\n",
    )
    .unwrap();
    let worktrees = tempfile::tempdir().unwrap();
    let wt = worktrees.path().join("brisk-otter-4b22");
    git(p, &["worktree", "add", "-q", "-b", "factory/brisk-otter-4b22", wt.to_str().unwrap(), "main"]);
    std::fs::write(wt.join("delivery.rs"), "// cas-4b22 delivery\n").unwrap();
    git(&wt, &["add", "delivery.rs"]);
    git(&wt, &["commit", "-q", "-m", "fix(cas-4b22-a): delivery"]);
    let receipt = rev_parse_local(&wt, "HEAD");
    git(p, &["merge", "-q", "--ff-only", "factory/brisk-otter-4b22"]);
    git(p, &["update-ref", "refs/remotes/origin/main", &receipt]);

    env.set("CAS_ROOT", &cas_dir);
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    open_store(&cas_dir).unwrap().init().unwrap();
    open_rule_store(&cas_dir).unwrap().init().unwrap();
    open_skill_store(&cas_dir).unwrap().init().unwrap();
    let store = open_task_store(&cas_dir).unwrap();
    store.init().unwrap();
    let worktree_store = open_worktree_store(&cas_dir).unwrap();
    worktree_store.init().unwrap();
    worktree_store
        .add(&Worktree::new("wt-4b22".into(), "factory/brisk-otter-4b22".into(), "main".into(), wt.clone()))
        .unwrap();
    let agents = open_agent_store(&cas_dir).unwrap();
    agents.init().unwrap();
    let actor = "cas-4b22-supervisor";
    agents
        .register(&Agent::new_with_role(actor.into(), "supervisor".into(), AgentRole::Supervisor))
        .unwrap();
    let core = CasCore::with_daemon(cas_dir.clone(), None, None);
    core.set_agent_id_for_testing(actor.into());
    let service = CasService::new(core, None);

    let target = WorkTarget { repo_selector: "project:cas-4b22-fixture".into(), target_branch: "main".into() };
    let mut blocker = worker_task("idle-heron-4b22");
    blocker.id = "cas-4b22-blocker".into();
    blocker.status = TaskStatus::AwaitingMerge;
    blocker.deliverables.factory_branch_anchor = Some(blocker_anchor);
    blocker.deliverables.work_target = Some(target.clone());
    // Replay the administrative post-merge return and evidence-only restart.
    let accepted = blocker.deliverables.factory_branch_anchor.clone().unwrap();
    cas_store::record_observed_delivery_merge(&cas_dir, &blocker.id, "factory/idle-heron-4b22",
        "main", &accepted, &receipt, actor).unwrap();
    cas_store::defer_qa_batch_evidence(&cas_dir, &blocker.id, &accepted).unwrap();
    blocker.status = TaskStatus::Blocked;
    store.add(&blocker).unwrap();
    assert_eq!(crate::qa_batch::shipped_anchor(&cas_dir, &blocker), Some(accepted.clone()));
    blocker.deliverables.decline_factory_branch_anchor();
    store.update(&blocker).unwrap();
    // Merged, closed and reopened for rework: only history names the old tip.
    let mut reopened = worker_task("idle-heron-4b22");
    reopened.id = "cas-4b22-reopened".into();
    reopened.status = TaskStatus::Open;
    reopened.deliverables.historical_factory_branch_anchors = vec![accepted.clone()];
    reopened.deliverables.work_target = blocker.deliverables.work_target.clone();
    store.add(&reopened).unwrap();
    let mut task = worker_task("brisk-otter-4b22");
    task.id = "cas-4b22-a".into();
    task.task_type = TaskType::Bug;
    task.risk = vec![TaskRisk::None];
    task.worktree_id = Some("wt-4b22".into());
    task.deliverables.factory_branch_anchor = Some(receipt.clone());
    task.deliverables.delivery_pr_number = Some(1513);
    task.deliverables.delivery_pr_merged_at = Some(chrono::Utc::now());
    task.deliverables.work_target = Some(target);
    store.add(&task).unwrap();
    for to in [&blocker.id, &reopened.id] {
        store
            .add_dependency(&Dependency::new(task.id.clone(), to.clone(), DependencyType::Blocks))
            .unwrap();
    }
    let dispatch = cas_store::create_verification_dispatch_bound(
        &cas_dir, &task.id, "task-verifier", actor,
        &cas_types::VerificationProofBoundary::task(),
        chrono::Utc::now() + chrono::Duration::hours(1), false,
    )
    .unwrap();
    cas_store::timeout_verification_dispatch(&cas_dir, &task.id, chrono::Utc::now() + chrono::Duration::hours(2))
        .unwrap()
        .unwrap();
    let close = |reason: String, commit_receipt: &str| {
        let request = serde_json::from_value(serde_json::json!({
            "action": "close", "id": task.id, "supervisor_override": true,
            "reason": reason, "commit_receipt": commit_receipt,
        }))
        .unwrap();
        let service = &service;
        async move {
            let response = service.task(Parameters(request)).await.unwrap();
            let text = response.content.into_iter().filter_map(|content| match content {
                rmcp::model::ContentBlock::Text(text) => Some(text.text),
                _ => None,
            }).collect::<Vec<_>>().join("\n");
            (response.is_error == Some(true), text)
        }
    };

    let named = format!("shipped by PR 1513; verifier dispatch {} timed out", dispatch.id);
    let (refused, text) = close(named.clone(), &receipt).await;
    assert!(refused, "{text}");
    assert!(text.contains("blocking dependencies are still open: cas-4b22-reopened."), "a reopened blocker holds: {text}");
    store.remove_dependency(&task.id, &reopened.id).unwrap();

    // Another task's commit on origin/main is not this task's shipped receipt.
    let foreign = accepted.clone();
    let (refused, text) = close(named.clone(), &foreign).await;
    assert!(refused, "{text}");
    let latest = cas_store::get_latest_verification_dispatch(&cas_dir, &task.id).unwrap().unwrap();
    assert_eq!(latest.id, dispatch.id);
    assert_eq!(latest.state, cas_types::VerificationDispatchState::TimedOut);

    let (refused, text) = close("shipped by PR 1513".into(), &receipt).await;
    assert!(refused, "{text}");
    let latest = cas_store::get_latest_verification_dispatch(&cas_dir, &task.id).unwrap().unwrap();
    assert_eq!(latest.id, dispatch.id);
    assert_eq!(latest.state, cas_types::VerificationDispatchState::TimedOut);
    assert!(!text.contains("blocking dependencies"), "shipped blocker must not hold: {text}");
    assert_ne!(store.get(&task.id).unwrap().status, TaskStatus::Closed);

    let (refused, text) = close(named, &receipt).await;
    assert!(!refused, "{text}");
    let closed = store.get(&task.id).unwrap();
    assert_eq!(closed.status, TaskStatus::Closed, "{text}");
    assert!(closed.notes.contains("Blocker cas-4b22-blocker already shipped"), "{}", closed.notes);
    assert!(closed.notes.contains(&format!("passed timed-out verification dispatch {}", dispatch.id)), "{}", closed.notes);
}

/// Execute the machine calls in the epic timeout refusal, including every
/// advertised alternative, so guidance cannot offer an unusable escape.
#[tokio::test]
async fn epic_timeout_recovery_commands_execute_cas_bf13() {
    use crate::mcp::CasService;
    use cas_types::{Agent, AgentRole, VerificationProofBoundary};

    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    let (dir, _bare) = handoff_repo();
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    git(p, &["branch", "-D", "factory/worker"]);
    git(p, &["branch", "epic/timeout"]);
    git(p, &["push", "-q", "origin", "epic/timeout"]);
    let receipt = rev_parse_local(p, "origin/main");
    let cas_dir = crate::store::init_cas_dir(p).unwrap();
    env.set("CAS_ROOT", &cas_dir);
    std::fs::write(cas_dir.join("config.toml"), "[verification]\nenabled = true\n").unwrap();
    let core = CasCore::with_daemon(cas_dir.clone(), None, None);
    let actor = "cas-bf13-supervisor";
    core.open_agent_store().unwrap().register(&Agent::new_with_role(
        actor.into(), "supervisor".into(), AgentRole::Supervisor,
    )).unwrap();
    core.set_agent_id_for_testing(actor.into());
    let store = core.open_task_store().unwrap();
    let mut epic = Task::new("cas-bf13-epic".into(), "Timed-out epic".into());
    epic.task_type = TaskType::Epic;
    epic.status = TaskStatus::InProgress;
    epic.branch = Some("epic/timeout".into());
    epic.epic_verification_owner = Some(actor.into());
    epic.risk = vec![TaskRisk::None];
    store.add(&epic).unwrap();
    let service = CasService::new(core, None);
    let create_dispatch = |deadline| cas_store::create_verification_dispatch_bound(
        &cas_dir, &epic.id, "task-verifier", actor,
        &VerificationProofBoundary::task(), deadline, true,
    ).unwrap();
    let stale = create_dispatch(chrono::Utc::now() - chrono::Duration::minutes(1));
    cas_store::timeout_verification_dispatch(&cas_dir, &epic.id, chrono::Utc::now()).unwrap();
    let current = create_dispatch(chrono::Utc::now() + chrono::Duration::minutes(1));
    let stale_verdict = serde_json::from_value(serde_json::json!({
        "action": "add", "task_id": epic.id, "dispatch_id": stale.id,
        "status": "approved", "verification_type": "epic", "summary": "Reviewed old epic",
    })).unwrap();
    let old_result = service.verification(Parameters(stale_verdict)).await.unwrap();
    assert_ne!(old_result.is_error, Some(true), "{old_result:?}");
    assert_eq!(cas_store::get_verification_dispatch(&cas_dir, &current.id).unwrap().state,
        cas_types::VerificationDispatchState::Pending);
    cas_store::timeout_verification_dispatch(
        &cas_dir, &epic.id, chrono::Utc::now() + chrono::Duration::minutes(2),
    ).unwrap();
    let request = serde_json::json!({
        "action": "close", "id": epic.id, "supervisor_override": true,
        "commit_receipt": receipt,
        "reason": format!("shipped; verifier dispatch {} timed out", current.id),
    });
    let response = service.task(Parameters(serde_json::from_value(request).unwrap())).await.unwrap();
    assert_eq!(response.is_error, Some(true), "an unshipped epic cannot waive review");
    let text = response.content.iter().filter_map(|content| match content {
        rmcp::model::ContentBlock::Text(text) => Some(text.text.as_str()), _ => None,
    }).collect::<Vec<_>>().join("\n");
    // Backtick-delimited MCP payloads are the refusal's copyable interface.
    // Consume parameters, not prose; fill only the documented placeholders.
    let fields = regex::Regex::new(r#"(\w+)=("[^"]*"|<[^>]*>|[^\s]+)"#).unwrap();
    let commands: Vec<_> = text.split('`').skip(1).step_by(2).filter_map(|command| {
        let tool = command.split_whitespace().next()?;
        (tool.ends_with("verification") || tool.ends_with("task")).then(|| {
            let mut args = serde_json::Map::new();
            for capture in fields.captures_iter(command) {
                let key = &capture[1];
                let value = capture[2].trim_matches('"');
                args.insert(key.into(), match key {
                    "supervisor_override" => serde_json::json!(value == "true"),
                    "commit_receipt" => serde_json::json!(receipt),
                    "summary" => serde_json::json!("Reviewed assembled epic"),
                    _ => serde_json::json!(value),
                });
            }
            (tool.ends_with("verification"), serde_json::Value::Object(args))
        })
    }).collect();
    // Try every advertised alternate escape before recording the verdict.
    for (_, args) in commands.iter().filter(|(verification, args)| !verification && args.get("supervisor_override").is_some()) {
        let result = service.task(Parameters(serde_json::from_value(args.clone()).unwrap())).await.unwrap();
        assert_ne!(result.is_error, Some(true), "advertised recovery failed: {result:?}");
    }
    let verdicts: Vec<_> = commands.iter().filter(|(verification, _)| *verification).collect();
    assert_eq!(verdicts.len(), 1, "one exact-dispatch recovery command");
    for (_, args) in verdicts {
        assert_eq!(args["dispatch_id"], current.id);
        let result = service.verification(Parameters(serde_json::from_value(args.clone()).unwrap())).await.unwrap();
        assert_ne!(result.is_error, Some(true), "{result:?}");
    }
    let verdict = cas_store::get_verification_for_dispatch(&cas_dir, &current.id).unwrap().unwrap();
    assert_eq!(verdict.verification_type, VerificationType::Epic);
    assert_eq!(verdict.provenance, cas_types::VerificationProvenance::SupervisorDirect);
    for (_, args) in commands.iter().filter(|(verification, args)| !verification && args.get("supervisor_override").is_none()) {
        let result = service.task(Parameters(serde_json::from_value(args.clone()).unwrap())).await.unwrap();
        assert_ne!(result.is_error, Some(true), "{result:?}");
    }
    assert_eq!(store.get(&epic.id).unwrap().status, TaskStatus::Closed);
    assert_eq!(cas_store::get_verification_dispatch(&cas_dir, &stale.id).unwrap().state,
        cas_types::VerificationDispatchState::Resolved);
}

/// cas-f01b (GH #1068): the gabber-studio cas-cfd8 sequence through the
/// real handler. A worker delivers on its recorded System-A branch, the
/// delivery lands on the target by squash, and the worker starts its next
/// task on a per-task branch in the same checkout. The task never parked.
/// A worker self-close is still refused on the branch mismatch; a
/// supervisor override close naming the merged commit closes it.
#[tokio::test]
async fn override_close_with_merged_receipt_ignores_workers_next_branch_cas_f01b() {
    use crate::mcp::CasService;
    use crate::store::{
        open_agent_store, open_rule_store, open_skill_store, open_store, open_task_store,
        open_worktree_store,
    };
    use cas_types::{Agent, AgentRole, WorkTarget, Worktree};

    let mut env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", "main"]);
    std::fs::write(p.join("seed.txt"), "seed\n").unwrap();
    git(p, &["add", "seed.txt"]);
    git(p, &["commit", "-q", "-m", "seed"]);
    let cas_dir = p.join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    std::fs::write(
        cas_dir.join("config.toml"),
        "[project]\ncanonical_id = \"cas-f01b-fixture\"\n\n[verification]\nenabled = false\n",
    )
    .unwrap();
    std::fs::write(p.join(".gitignore"), ".cas/\n").unwrap();
    git(p, &["add", ".gitignore"]);
    git(p, &["commit", "-q", "-m", "ignore store"]);

    // The worker's System-A checkout, recorded on factory/rapid-cobra-76.
    let worktrees = tempfile::tempdir().unwrap();
    let wt = worktrees.path().join("rapid-cobra-76");
    git(
        p,
        &["worktree", "add", "-q", "-b", "factory/rapid-cobra-76", wt.to_str().unwrap(), "main"],
    );
    std::fs::write(wt.join("delivery.rs"), "// cas-cfd8 delivery\n").unwrap();
    git(&wt, &["add", "delivery.rs"]);
    git(&wt, &["commit", "-q", "-m", "feat(cas-f01b-a): delivery"]);
    // Batch squash onto the target; the task never parked.
    git(p, &["merge", "-q", "--squash", "factory/rapid-cobra-76"]);
    git(p, &["commit", "-q", "-m", "squash: batch delivery (cas-f01b-a)"]);
    let squash = rev_parse_local(p, "HEAD");
    // The worker moved on to its next task in the same checkout.
    git(&wt, &["checkout", "-q", "-b", "factory/rapid-cobra-76-1ae5"]);

    env.set("CAS_ROOT", &cas_dir);
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    open_store(&cas_dir).unwrap().init().unwrap();
    open_rule_store(&cas_dir).unwrap().init().unwrap();
    open_skill_store(&cas_dir).unwrap().init().unwrap();
    let store = open_task_store(&cas_dir).unwrap();
    store.init().unwrap();
    let worktree_store = open_worktree_store(&cas_dir).unwrap();
    worktree_store.init().unwrap();
    worktree_store
        .add(&Worktree::new(
            "wt-f01b".into(),
            "factory/rapid-cobra-76".into(),
            "main".into(),
            wt.clone(),
        ))
        .unwrap();
    let agents = open_agent_store(&cas_dir).unwrap();
    agents.init().unwrap();
    let actor = "cas-f01b-supervisor";
    agents
        .register(&Agent::new_with_role(
            actor.into(),
            "supervisor".into(),
            AgentRole::Supervisor,
        ))
        .unwrap();
    let core = CasCore::with_daemon(cas_dir.clone(), None, None);
    core.set_agent_id_for_testing(actor.into());
    let service = CasService::new(core, None);

    let mut task = worker_task("rapid-cobra-76");
    task.id = "cas-f01b-a".into();
    task.task_type = TaskType::Bug;
    task.risk = vec![TaskRisk::None];
    task.worktree_id = Some("wt-f01b".into());
    task.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:cas-f01b-fixture".into(),
        target_branch: "main".into(),
    });
    store.add(&task).unwrap();
    let text = |response: rmcp::model::CallToolResult| {
        response
            .content
            .into_iter()
            .filter_map(|content| match content {
                rmcp::model::ContentBlock::Text(text) => Some(text.text),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    // A worker's own close still validates the current checkout even
    // when a merged receipt exists; supervisor authority is required.
    agents
        .register(&Agent::new_with_role(
            "rapid-cobra-76".into(),
            "rapid-cobra-76".into(),
            AgentRole::Worker,
        ))
        .unwrap();
    let worker_core = CasCore::with_daemon(cas_dir.clone(), None, None);
    worker_core.set_agent_id_for_testing("rapid-cobra-76".into());
    let worker_service = CasService::new(worker_core, None);
    let request = serde_json::from_value(serde_json::json!({
        "action": "close", "id": task.id, "reason": "delivered",
        "commit_receipt": squash,
    }))
    .unwrap();
    let refused = text(worker_service.task(Parameters(request)).await.unwrap());
    assert!(
        refused.contains("expected task worktree branch `factory/rapid-cobra-76`")
            && refused.contains("factory/rapid-cobra-76-1ae5"),
        "{refused}"
    );
    assert_ne!(store.get(&task.id).unwrap().status, TaskStatus::Closed);

    // The supervisor's override close of the merged receipt succeeds.
    let request = serde_json::from_value(serde_json::json!({
        "action": "close", "id": task.id, "supervisor_override": true,
        "reason": "merged by batch squash; worker is on its next task",
        "commit_receipt": squash,
    }))
    .unwrap();
    let response = service.task(Parameters(request)).await.unwrap();
    let is_error = response.is_error == Some(true);
    let closed = text(response);
    assert!(!is_error, "{closed}");
    assert!(!closed.contains("PRE-CLOSE HOOK CONTEXT REJECTED"), "{closed}");
    eprintln!("real close reply: {} chars\n{closed}", closed.chars().count());
    assert!(closed.contains("Worktree removal not recorded"), "{closed}");

    assert_eq!(store.get(&task.id).unwrap().status, TaskStatus::Closed, "{closed}");
}

/// A live worker is legitimately detached at another QA task's bound tip.
/// The supervisor receipt names the old delivery on its declared target;
/// closing it must not require a review-gate override.
async fn detached_assignee_close_cas_258f(supervisor: bool, self_close: bool, merged: bool) {
    use crate::mcp::CasService;
    use crate::store::{
        open_agent_store, open_rule_store, open_skill_store, open_store, open_task_store,
        open_worktree_store,
    };
    use cas_types::{Agent, AgentRole, WorkTarget, Worktree};

    let mut env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", "main"]);
    std::fs::write(p.join("seed.md"), "seed\n").unwrap();
    std::fs::write(p.join(".gitignore"), ".cas/\n").unwrap();
    git(p, &["add", "seed.md", ".gitignore"]);
    git(p, &["commit", "-q", "-m", "seed"]);
    let seed = rev_parse_local(p, "HEAD");
    let cas_dir = p.join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    std::fs::write(
        cas_dir.join("config.toml"),
        "[project]\ncanonical_id = \"cas-258f-fixture\"\n\n[verification]\nenabled = false\n",
    )
    .unwrap();

    let worker = "active-raven-258f";
    let branch = "factory/active-raven-258f";
    let worktrees = tempfile::tempdir().unwrap();
    let wt = worktrees.path().join(worker);
    git(
        p,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            branch,
            wt.to_str().unwrap(),
            "main",
        ],
    );
    std::fs::write(wt.join("report.md"), "delivered report\n").unwrap();
    git(&wt, &["add", "report.md"]);
    git(
        &wt,
        &["commit", "-q", "-m", "docs(cas-258f): delivered report"],
    );
    let receipt = rev_parse_local(&wt, "HEAD");
    if merged {
        git(p, &["merge", "-q", "--ff-only", branch]);
    }
    git(
        &wt,
        &[
            "checkout",
            "-q",
            "-b",
            "factory/active-raven-258f-cas-other",
            &seed,
        ],
    );
    std::fs::write(wt.join("other.md"), "another QA task\n").unwrap();
    git(&wt, &["add", "other.md"]);
    git(
        &wt,
        &[
            "commit",
            "-q",
            "-m",
            "docs(cas-other): unrelated QA bound tip",
        ],
    );
    let qa_tip = rev_parse_local(&wt, "HEAD");
    git(&wt, &["checkout", "-q", "--detach"]);
    assert!(!git_commit_is_ancestor(&wt, &receipt, "HEAD"));
    assert_eq!(git_commit_is_ancestor(p, &receipt, "main"), merged);

    env.set("CAS_ROOT", &cas_dir);
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    // A role string cannot authorize the receipt-only path for a worker.
    env.set("CAS_AGENT_ROLE", "supervisor");
    open_store(&cas_dir).unwrap().init().unwrap();
    open_rule_store(&cas_dir).unwrap().init().unwrap();
    open_skill_store(&cas_dir).unwrap().init().unwrap();
    let store = open_task_store(&cas_dir).unwrap();
    store.init().unwrap();
    let worktree_store = open_worktree_store(&cas_dir).unwrap();
    worktree_store.init().unwrap();
    worktree_store
        .add(&Worktree::new(
            "wt-258f".into(),
            branch.into(),
            "main".into(),
            wt.clone(),
        ))
        .unwrap();
    let agents = open_agent_store(&cas_dir).unwrap();
    agents.init().unwrap();
    agents
        .register(&Agent::new_with_role(
            worker.into(),
            worker.into(),
            AgentRole::Worker,
        ))
        .unwrap();
    let actor = if self_close {
        worker
    } else {
        "cas-258f-caller"
    };
    if !self_close {
        agents
            .register(&Agent::new_with_role(
                actor.into(),
                actor.into(),
                if supervisor {
                    AgentRole::Supervisor
                } else {
                    AgentRole::Worker
                },
            ))
            .unwrap();
    }
    let core = CasCore::with_daemon(cas_dir.clone(), None, None);
    core.set_agent_id_for_testing(actor.into());
    let service = CasService::new(core, None);
    let mut task = worker_task(worker);
    task.id = "cas-258f".into();
    task.task_type = TaskType::Bug;
    task.risk = vec![TaskRisk::None];
    task.worktree_id = Some("wt-258f".into());
    task.deliverables.factory_branch_anchor = Some(receipt.clone());
    task.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:cas-258f-fixture".into(),
        target_branch: "main".into(),
    });
    store.add(&task).unwrap();
    let request = serde_json::from_value(serde_json::json!({
        "action": "close", "id": task.id, "reason": "close the target-bound delivery",
        "commit_receipt": receipt,
    }))
    .unwrap();
    let response = service.task(Parameters(request)).await.unwrap();
    let is_error = response.is_error == Some(true);
    let text = response
        .content
        .into_iter()
        .filter_map(|content| match content {
            rmcp::model::ContentBlock::Text(text) => Some(text.text),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let after = store.get(&task.id).unwrap();
    if supervisor && merged {
        assert!(
            !is_error,
            "merged receipt must close without override: {text}"
        );
        assert_eq!(after.status, TaskStatus::Closed, "{text}");
        let hook = after
            .deliverables
            .pre_close_hook
            .as_ref()
            .expect("target-bound hook evidence");
        assert_eq!(hook.task_tip.as_deref(), Some(receipt.as_str()));
        assert!(
            hook.worktree_branch.is_none(),
            "assignee checkout must not supply proof"
        );
    } else {
        assert!(is_error, "unsafe receipt/actor must be refused: {text}");
        assert_ne!(after.status, TaskStatus::Closed, "{text}");
        assert!(text.contains("PRE-CLOSE HOOK CONTEXT REJECTED"), "{text}");
        assert!(text.contains("expected task worktree branch"), "{text}");
        assert!(
            after.deliverables.pre_close_hook.is_none(),
            "no hook may run on unrelated checkout"
        );
    }
    assert_eq!(
        rev_parse_local(&wt, "HEAD"),
        qa_tip,
        "close must leave QA checkout untouched"
    );
}

#[tokio::test]
async fn supervisor_merged_receipt_ignores_detached_assignee_without_override_cas_258f() {
    detached_assignee_close_cas_258f(true, false, true).await;
}

#[tokio::test]
async fn supervisor_unmerged_receipt_cannot_skip_detached_assignee_cas_258f() {
    detached_assignee_close_cas_258f(true, false, false).await;
}

#[tokio::test]
async fn worker_self_close_still_validates_detached_checkout_cas_258f() {
    detached_assignee_close_cas_258f(false, true, true).await;
}

#[tokio::test]
async fn non_supervisor_close_cannot_skip_detached_assignee_cas_258f() {
    detached_assignee_close_cas_258f(false, false, true).await;
}
/// A reopened delivery remains on origin after its retired author's
/// checkout switches to unrelated work. Exercise the public close entry,
/// rather than manufacturing pre-close hook evidence directly.
async fn retired_worker_receipt_close_cas_9ffa(status: TaskStatus, published: bool) {
    use crate::mcp::CasService;
    use crate::store::{
        open_agent_store, open_rule_store, open_skill_store, open_store, open_task_store,
    };
    use cas_types::{Agent, AgentRole, AgentStatus, WorkTarget};

    let mut env = TestEnvGuard::temp_home();
    let bare = tempfile::tempdir().unwrap();
    git(bare.path(), &["init", "-q", "--bare"]);
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", "main"]);
    std::fs::write(p.join("seed.txt"), "seed\n").unwrap();
    std::fs::write(p.join(".gitignore"), ".cas/\n").unwrap();
    git(p, &["add", "seed.txt", ".gitignore"]);
    git(p, &["commit", "-q", "-m", "seed"]);
    git(p, &["remote", "add", "origin", bare.path().to_str().unwrap()]);
    git(p, &["push", "-q", "origin", "main"]);

    let worker = "retired-raven-9ffa";
    let branch = "factory/retired-raven-9ffa-cas-9ffa";
    let wt = p.join(".cas/worktrees").join(worker);
    git(p, &["worktree", "add", "-q", "-b", branch, wt.to_str().unwrap(), "main"]);
    std::fs::write(wt.join("delivery.rs"), "pub fn delivery() {}\n").unwrap();
    git(&wt, &["add", "delivery.rs"]);
    git(&wt, &["commit", "-q", "-m", "feat(cas-9ffa): original delivery"]);
    let original = rev_parse_local(&wt, "HEAD");
    std::fs::write(wt.join("delivery.rs"), "pub fn corrected_delivery() {}\n").unwrap();
    git(&wt, &["add", "delivery.rs"]);
    git(&wt, &["commit", "-q", "-m", "fix(cas-9ffa): requested correction"]);
    let corrected = rev_parse_local(&wt, "HEAD");
    if published {
        git(&wt, &["push", "-q", "origin", branch]);
    }
    git(&wt, &["checkout", "-q", "-b", "factory/retired-raven-9ffa-cas-other", "main"]);
    std::fs::write(wt.join("other.rs"), "pub fn unrelated() {}\n").unwrap();
    git(&wt, &["add", "other.rs"]);
    git(&wt, &["commit", "-q", "-m", "feat(cas-other): unrelated task"]);
    git(&wt, &["checkout", "-q", "--detach"]);
    // No local delivery branch can authorize this close. Only the pushed
    // per-task ref may establish the supervisor's explicit boundary.
    git(p, &["branch", "-D", branch]);
    if status == TaskStatus::InProgress && published {
        git(p, &["branch", branch, &original]);
    }
    assert!(!git_commit_is_ancestor(p, &corrected, "main"));
    assert!(!git_commit_is_ancestor(&wt, &corrected, "HEAD"));

    let cas_dir = p.join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    env.set("CAS_ROOT", &cas_dir);
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    std::fs::write(cas_dir.join("config.toml"),
        "[project]\ncanonical_id = \"cas-9ffa-fixture\"\n\n[verification]\nenabled = false\n[qa]\nmode='per_task'\n").unwrap();
    open_store(&cas_dir).unwrap().init().unwrap();
    open_rule_store(&cas_dir).unwrap().init().unwrap();
    open_skill_store(&cas_dir).unwrap().init().unwrap();
    let store = open_task_store(&cas_dir).unwrap();
    store.init().unwrap();
    let agents = open_agent_store(&cas_dir).unwrap();
    agents.init().unwrap();
    let mut retired = Agent::new_with_role(worker.into(), worker.into(), AgentRole::Worker);
    retired.status = AgentStatus::Shutdown;
    agents.register(&retired).unwrap();
    let actor = "cas-9ffa-supervisor";
    agents.register(&Agent::new_with_role(actor.into(), "supervisor".into(), AgentRole::Supervisor)).unwrap();
    let core = CasCore::with_daemon(cas_dir.clone(), None, None);
    core.set_agent_id_for_testing(actor.into());
    let service = CasService::new(core, None);
    let mut task = worker_task(worker);
    task.id = "cas-9ffa".into();
    task.status = status;
    task.task_type = TaskType::Bug;
    task.risk = vec![TaskRisk::None];
    task.demo_statement = "Corrected delivery renders the fix".into();
    task.deliverables.factory_branch_anchor = Some(original.clone());
    task.deliverables.parked_branch = Some(branch.into());
    task.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:cas-9ffa-fixture".into(), target_branch: "main".into(),
    });
    task.notes = "Reopened after request_changes; assignee retired before re-parking".into();
    store.add(&task).unwrap();
    let request = serde_json::from_value(serde_json::json!({
        "action": "close", "id": task.id, "supervisor_override": true,
        "commit_receipt": corrected, "reason": "Inspected the pushed corrected delivery of the retired worker",
    })).unwrap();
    let response = service.task(Parameters(request)).await.unwrap();
    let text = response.content.into_iter().filter_map(|content| match content {
        rmcp::model::ContentBlock::Text(text) => Some(text.text), _ => None,
    }).collect::<Vec<_>>().join("\n");
    let after = store.get(&task.id).unwrap();
    if published {
        assert!(!text.contains("PRE-CLOSE HOOK CONTEXT REJECTED"), "{text}");
        assert!(text.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{text}");
        assert_eq!(after.status, TaskStatus::AwaitingMerge, "{text}");
        assert_eq!(after.deliverables.factory_branch_anchor.as_deref(), Some(corrected.as_str()), "{text}");
        assert_eq!(after.deliverables.parked_branch.as_deref(), Some(branch), "{text}");
    } else {
        assert_eq!(response.is_error, Some(true), "{text}");
        assert_eq!(after.status, status, "unpublished delivery must not be parked: {text}");
        assert_eq!(after.deliverables.factory_branch_anchor.as_deref(), Some(original.as_str()));
    }
    assert_eq!(rev_parse_local(&wt, "HEAD"), rev_parse_local(&wt, "factory/retired-raven-9ffa-cas-other"));
}

#[tokio::test]
async fn supervisor_parks_reopened_retired_workers_pushed_receipt_cas_9ffa() {
    retired_worker_receipt_close_cas_9ffa(TaskStatus::Open, true).await;
}

#[tokio::test]
async fn supervisor_parks_inprogress_retired_workers_pushed_receipt_cas_9ffa() {
    retired_worker_receipt_close_cas_9ffa(TaskStatus::InProgress, true).await;
}

#[tokio::test]
async fn supervisor_refuses_unpublished_retired_workers_receipt_cas_9ffa() {
    retired_worker_receipt_close_cas_9ffa(TaskStatus::Open, false).await;
}

/// cas-f1f4 (GH #1087): the gabber-studio cas-4c7d sequence through the
/// real handler. A worker parks task A's anchor, commits task B on top in
/// the same checkout, and the supervisor's close of A (which has no
/// validated task worktree) used to be refused with "PRE-CLOSE HOOK
/// CONTEXT REJECTED … not reachable from the validated task worktree".
/// It must instead reach the merge gate and park A as awaiting_merge.
#[tokio::test]
async fn supervisor_close_of_stacked_delivery_parks_for_merge_cas_f1f4() {
    use crate::mcp::CasService;
    use crate::store::{
        open_agent_store, open_rule_store, open_skill_store, open_store, open_task_store,
        open_worktree_store,
    };
    use cas_types::{Agent, AgentRole, WorkTarget};

    let mut env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", "main"]);
    std::fs::write(p.join("seed.txt"), "seed\n").unwrap();
    git(p, &["add", "seed.txt"]);
    git(p, &["commit", "-q", "-m", "seed"]);
    let cas_dir = p.join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    std::fs::write(
        cas_dir.join("config.toml"),
        "[project]\ncanonical_id = \"cas-f1f4-fixture\"\n\n[verification]\nenabled = false\n[qa]\nmode='per_task'\n",
    )
    .unwrap();
    std::fs::write(p.join(".gitignore"), ".cas/\n").unwrap();
    git(p, &["add", ".gitignore"]);
    git(p, &["commit", "-q", "-m", "ignore store"]);

    // The worker's checkout: task A, then task B stacked on it.
    let worktrees = tempfile::tempdir().unwrap();
    let wt = worktrees.path().join("watchful-dolphin-12");
    git(
        p,
        &["worktree", "add", "-q", "-b", "factory/watchful-dolphin-12", wt.to_str().unwrap(), "main"],
    );
    std::fs::write(wt.join("task_a.rs"), "pub fn task_a() {}\n").unwrap();
    git(&wt, &["add", "task_a.rs"]);
    git(&wt, &["commit", "-q", "-m", "feat(cas-f1f4-a): task A"]);
    let anchor_a = rev_parse_local(&wt, "HEAD");
    std::fs::write(wt.join("task_b.rs"), "pub fn task_b() {}\n").unwrap();
    git(&wt, &["add", "task_b.rs"]);
    git(&wt, &["commit", "-q", "-m", "feat(cas-f1f4-b): task B on A"]);

    let source_tip = rev_parse_local(&wt, "HEAD");
    env.set("CAS_ROOT", &cas_dir);
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    open_store(&cas_dir).unwrap().init().unwrap();
    open_rule_store(&cas_dir).unwrap().init().unwrap();
    open_skill_store(&cas_dir).unwrap().init().unwrap();
    open_worktree_store(&cas_dir).unwrap().init().unwrap();
    let store = open_task_store(&cas_dir).unwrap();
    store.init().unwrap();
    let agents = open_agent_store(&cas_dir).unwrap();
    agents.init().unwrap();
    let actor = "cas-f1f4-supervisor";
    agents
        .register(&Agent::new_with_role(
            actor.into(),
            "supervisor".into(),
            AgentRole::Supervisor,
        ))
        .unwrap();
    let core = CasCore::with_daemon(cas_dir.clone(), None, None);
    core.set_agent_id_for_testing(actor.into());
    let service = CasService::new(core, None);

    let mut task = worker_task("watchful-dolphin-12");
    task.id = "cas-f1f4-a".into();
    task.task_type = TaskType::Bug;
    task.risk = vec![TaskRisk::None];
    task.deliverables.factory_branch_anchor = Some(anchor_a.clone());
    task.demo_statement = "Open the composer and the stacked card renders".into();
    task.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:cas-f1f4-fixture".into(),
        target_branch: "main".into(),
    });
    store.add(&task).unwrap();

    let request = serde_json::from_value(serde_json::json!({
        "action": "close", "id": task.id, "supervisor_override": true,
        "reason": "stacked delivery: task B is built on task A's tip",
    }))
    .unwrap();
    let response = service.task(Parameters(request)).await.unwrap();
    let text = response
        .content
        .into_iter()
        .filter_map(|content| match content {
            rmcp::model::ContentBlock::Text(text) => Some(text.text),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!text.contains("PRE-CLOSE HOOK CONTEXT REJECTED"), "{text}");
    assert!(text.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{text}");
    let parked = store.get(&task.id).unwrap();
    assert_eq!(parked.status, TaskStatus::AwaitingMerge, "{text}");
    assert!(parked.notes.contains("Task parked as awaiting_merge"), "{}", parked.notes);
    assert_eq!(
        parked.deliverables.factory_branch_anchor.as_deref(),
        Some(source_tip.as_str())
    );

    assert!(!cas_store::has_active_verification_dispatch(&cas_dir, &task.id).unwrap());
    let request = serde_json::from_value(serde_json::json!({
        "action": "close", "id": task.id,
    }))
    .unwrap();
    let refusal = service.task(Parameters(request)).await.unwrap();
    assert_eq!(refusal.is_error, Some(true), "{refusal:?}");
    let data = refusal.structured_content.as_ref().unwrap();
    assert_eq!(data["code"], "worktree_merge_required", "{refusal:?}");
    assert_ne!(data["mutation_outcome"], "COMMITTED", "{refusal:?}");
    assert!(data["next_action"].as_str().unwrap().ends_with(
        "factory action=worktree_merge id=factory/watchful-dolphin-12 task_id=cas-f1f4-a"
    ));
    let unchanged = store.get(&task.id).unwrap();
    assert_eq!(unchanged.status, parked.status);
    assert_eq!(unchanged.deliverables.factory_branch_anchor, parked.deliverables.factory_branch_anchor);
}

/// What one cas-74cb handler close of a fixture epic produced.
struct EpicCloseRun {
    is_error: bool,
    text: String,
    elapsed: std::time::Duration,
    task: Task,
}

/// Close an epic through the real handler with supervisor_override and a
/// stranded-branch override, as the cas-f0c7 and cas-459b closes did.
/// `children` terminal children point at lanes and anchors that are gone
/// locally and on origin. `checker` is the project's committed
/// `scripts/check-scoped-test-surface.sh`. `setup` receives the
/// repository (on `main`, pushed to origin) and returns the epic branch
/// and its notes.
#[cfg(unix)]
async fn run_epic_override_close_cas_74cb(
    children: usize,
    checker: &str,
    setup: impl FnOnce(&std::path::Path) -> (String, String),
) -> EpicCloseRun {
    run_epic_close_fixture_cas_7e91e(children, checker, setup, None, false).await
}

#[cfg(unix)]
async fn run_epic_close_fixture_cas_7e91e(
    children: usize,
    checker: &str,
    setup: impl FnOnce(&std::path::Path) -> (String, String),
    ci: Option<(&str, bool)>,
    owner_verification: bool,
) -> EpicCloseRun {
    use crate::mcp::CasService;
    use crate::store::{
        open_agent_store, open_rule_store, open_skill_store, open_store, open_task_store,
    };
    use cas_types::{Agent, AgentRole, Dependency, DependencyType};
    use std::os::unix::fs::PermissionsExt;

    let mut env = TestEnvGuard::temp_home();
    let (dir, _bare) = handoff_repo();
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    std::fs::create_dir_all(p.join("scripts")).unwrap();
    std::fs::create_dir_all(p.join("cas-cli/tests")).unwrap();
    // A real integration target, so a resolving checker yields a
    // required target the epic has no receipt for.
    std::fs::write(p.join("cas-cli/tests/epic_proof_test.rs"), "// target\n").unwrap();
    let checker_path = p.join("scripts/check-scoped-test-surface.sh");
    std::fs::write(&checker_path, checker).unwrap();
    std::fs::set_permissions(&checker_path, std::fs::Permissions::from_mode(0o755)).unwrap();
    git(p, &["add", "scripts", "cas-cli"]);
    git(p, &["commit", "-q", "-m", "chore: project surface checker"]);
    git(p, &["push", "-q", "origin", "main"]);
    // Every child lane is gone locally and was never on origin.
    git(p, &["branch", "-D", "factory/worker"]);
    let (epic_branch, epic_notes) = setup(p);
    git(p, &["checkout", "-q", "main"]);
    if let Some((gh_body, _)) = ci {
        let origin = rev_parse_local(p, "origin/main");
        let fake_gh = env.home().join("gh");
        crate::test_paths::warm_stub(&fake_gh, gh_body);
        env.set(crate::github_issue_attach::GH_BIN_ENV, &fake_gh);
        std::fs::write(p.join(".git/info/exclude"), "gh-requests.log\n").unwrap();
        // Keep all Git operations on the local bare fixture while the
        // provider identity remains the explicit GitHub origin.
        let bare = _bare.path().to_str().unwrap();
        git(p, &["config", &format!("url.{bare}.insteadOf"), "https://github.com/acme/epic"]);
        git(p, &["config", "remote.origin.url", "https://github.com/acme/epic"]);
        assert_eq!(origin, rev_parse_local(p, "origin/main"));
    }

    let cas_dir = p.join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    env.set("CAS_ROOT", &cas_dir);
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    std::fs::write(
        cas_dir.join("config.toml"),
        if owner_verification {
            "[verification]\nenabled = true\n"
        } else {
            "[verification]\nenabled = false\n"
        },
    )
    .unwrap();
    open_store(&cas_dir).unwrap().init().unwrap();
    open_rule_store(&cas_dir).unwrap().init().unwrap();
    open_skill_store(&cas_dir).unwrap().init().unwrap();
    let store = open_task_store(&cas_dir).unwrap();
    store.init().unwrap();
    let agents = open_agent_store(&cas_dir).unwrap();
    agents.init().unwrap();
    let actor = "cas-74cb-supervisor";
    agents
        .register(&Agent::new_with_role(
            actor.into(),
            "supervisor".into(),
            AgentRole::Supervisor,
        ))
        .unwrap();
    if owner_verification {
        env.set("CAS_AGENT_ROLE", "supervisor");
        env.set("CAS_FACTORY_SUPERVISOR_CLI", "codex");
    }
    let core = CasCore::with_daemon(cas_dir.clone(), None, None);
    core.set_agent_id_for_testing(actor.into());
    let service = CasService::new(core, None);

    // The epic binds to the store's own repository (`<repo>/.cas`), as a
    // supervisor's epic in the project checkout does.
    let mut epic = Task {
        id: "cas-74cb-epic".to_string(),
        title: "deleted-lane epic".to_string(),
        task_type: TaskType::Epic,
        status: TaskStatus::Open,
        branch: Some(epic_branch),
        risk: vec![TaskRisk::None],
        notes: epic_notes,
        epic_verification_owner: owner_verification.then(|| actor.to_string()),
        ..Default::default()
    };
    epic.deliverables.files_changed = vec!["delivery.rs".to_string()];
    store.add(&epic).unwrap();
    for index in 0..children {
        let mut child = Task {
            id: format!("cas-74cb-child-{index:02}"),
            title: format!("deleted lane child {index}"),
            status: TaskStatus::Closed,
            assignee: Some(format!("gone-{index:02}")),
            ..Default::default()
        };
        child.deliverables.factory_branch_anchor = Some(format!("{:040x}", index + 1));
        child.deliverables.parked_branch = Some(format!("factory/gone-{index:02}"));
        store.add(&child).unwrap();
        store
            .add_dependency(&Dependency::new(
                child.id.clone(),
                epic.id.clone(),
                DependencyType::ParentChild,
            ))
            .unwrap();
    }

    let started = std::time::Instant::now();
    let request: cas_mcp::TaskRequest = serde_json::from_value(serde_json::json!({
        "action": "close",
        "id": epic.id,
        "supervisor_override": !owner_verification && ci.is_none_or(|(_, override_requested)| override_requested),
        "reason": "inspected every terminal child delivery against main",
        "stranded_branch_override": "inspected every child lane: each factory branch and anchor is deleted locally and on origin after its delivery shipped",
    }))
    .unwrap();
    let mut response = service.task(Parameters(request.clone())).await.unwrap();
    if owner_verification {
        assert_ne!(
            store.get(&epic.id).unwrap().status,
            TaskStatus::Closed,
            "epic ownership and assembly proof must not replace the epic verdict: {response:?}"
        );
        let dispatch = cas_store::get_latest_verification_dispatch(&cas_dir, &epic.id)
            .unwrap()
            .expect("owner close must mint the active proof boundary");
        assert_eq!(
            dispatch.repository.as_ref().unwrap().head_commit,
            rev_parse_local(p, &format!("origin/{}", epic.branch.as_deref().unwrap())),
            "epic dispatch must bind the published epic, never the unrelated supervisor HEAD"
        );
        assert_ne!(dispatch.repository.as_ref().unwrap().head_commit, rev_parse_local(p, "HEAD"));
        assert!(!dispatch.repository.as_ref().unwrap().anchor_commits.contains(&rev_parse_local(p, "HEAD")));
        let reject = serde_json::from_value(serde_json::json!({
            "action": "add", "task_id": epic.id, "dispatch_id": dispatch.id,
            "verification_type": "epic", "status": "rejected",
            "summary": "Step 0A: REJECT stale epic flow walk; assembled tip differs from the recorded walk. Live deployment evidence is retained; current-tip evidence is owed.",
        })).unwrap();
        let verdict = service.verification(Parameters(reject)).await.unwrap();
        assert_ne!(verdict.is_error, Some(true), "{verdict:?}");
        let latest = crate::store::open_verification_store(&cas_dir)
            .unwrap()
            .get_latest_for_task_by_type(&epic.id, VerificationType::Epic)
            .unwrap()
            .unwrap();
        assert_eq!(latest.status, VerificationStatus::Rejected);
        assert_eq!(latest.dispatch_id.as_deref(), Some(dispatch.id.as_str()));
        assert_ne!(store.get(&epic.id).unwrap().status, TaskStatus::Closed);

        // A rejected walk remains in the audit log. A corrected evidence
        // review gets a new exact dispatch, rather than reusing rejection.
        response = service.task(Parameters(request.clone())).await.unwrap();
        assert_ne!(
            store.get(&epic.id).unwrap().status,
            TaskStatus::Closed,
            "{response:?}"
        );
        let fresh = cas_store::get_latest_verification_dispatch(&cas_dir, &epic.id)
            .unwrap()
            .unwrap();
        assert_ne!(fresh.id, dispatch.id);
        let approve = serde_json::from_value(serde_json::json!({
            "action": "add", "task_id": epic.id, "dispatch_id": fresh.id,
            "verification_type": "epic", "status": "approved",
            "summary": "Fixture: current-tip assembly and epic walk accepted after the recorded stale-walk rejection.",
        })).unwrap();
        let verdict = service.verification(Parameters(approve)).await.unwrap();
        assert_ne!(verdict.is_error, Some(true), "{verdict:?}");
        response = service.task(Parameters(request)).await.unwrap();
    }
    let elapsed = started.elapsed();
    let text = response
        .content
        .iter()
        .filter_map(|content| match content {
            rmcp::model::ContentBlock::Text(text) => Some(text.text.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let text = format!("{text}\nRequests: {}", std::fs::read_to_string(p.join("gh-requests.log")).unwrap_or_default());
    EpicCloseRun {
        is_error: response.is_error == Some(true),
        text,
        elapsed,
        task: store.get(&epic.id).unwrap(),
    }
}


// Real close-handler controls: the epic delivery landed as main's tip, so
// CI must belong to it, never an older main commit without the delivery.
#[cfg(unix)]
async fn landed_epic_ci_close_cas_7e91e(
    queue: &str,
    checks: &str,
    override_requested: bool,
) -> EpicCloseRun {
    landed_epic_close_gh2825(
        queue,
        r#"printf '%s\n' '{"checks":[{"context":"Tests","app_id":null}]}'"#,
        checks,
        override_requested,
        None,
    )
    .await
    .0
}

/// [`landed_epic_ci_close_cas_7e91e`] with the shell that answers the
/// required-checks read and an optional `ASSEMBLY_PROOF` note (`Some(true)`
/// covers the exact main SHA, `Some(false)` an older one without the
/// delivery). Also returns the exact main SHA the gate reads.
#[cfg(unix)]
async fn landed_epic_close_gh2825(
    queue: &str,
    protection: &str,
    checks: &str,
    override_requested: bool,
    proof: Option<bool>,
) -> (EpicCloseRun, String) {
    let gh = format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> gh-requests.log
case "$1 $2" in
'repo view') printf '%s\n' '{{"nameWithOwner":"acme/epic"}}' ;;
'api graphql') printf '%s\n' '{queue}' ;;
'api --method')
  case "$4" in
  repos/acme/epic/branches/main/protection/required_status_checks)
    {protection} ;;
  repos/acme/epic/commits/$(git rev-parse origin/main)/check-runs)
    printf '%s\n' '{checks}' ;;
  *) exit 97 ;;
  esac ;;
*) exit 97 ;;
esac
"#
    );
    let mut main_sha = String::new();
    let run = run_epic_close_fixture_cas_7e91e(
        0,
        "#!/bin/sh\ncat >/dev/null\n",
        |p| {
            let old = rev_parse_local(p, "main");
            std::fs::write(p.join("delivery.js"), "export const delivered = true;\n").unwrap();
            git(p, &["add", "delivery.js"]);
            git(p, &["commit", "-q", "-m", "main integration"]);
            git(p, &["push", "-q", "origin", "main"]);
            git(p, &["branch", "epic/landed", "main"]);
            main_sha = rev_parse_local(p, "main");
            let notes = proof.map_or_else(String::new, |current| {
                let head = if current { &main_sha } else { &old };
                format!("ASSEMBLY_PROOF: head={head} result=PASS command=integrated-suite log=assembly.log")
            });
            ("epic/landed".into(), notes)
        },
        Some((&gh, override_requested)),
        false,
    )
    .await;
    (run, main_sha)
}

/// GH #2825: a private repository on GitHub Free answers the
/// required-checks read with 403 "Upgrade to GitHub Pro". The gate's own
/// fallbacks, every check-run green on the exact main SHA or an
/// ASSEMBLY_PROOF for it, must then close the epic. Neither fallback, or
/// an answer that says nothing about what the repository requires, still
/// refuses and names the exact SHA and receipt format.
#[cfg(unix)]
#[tokio::test]
async fn epic_close_falls_back_to_exact_sha_ci_without_required_check_metadata_gh2825() {
    let no_queue = r#"{"data":{"repository":{"mergeQueue":null}}}"#;
    let green = r#"{"check_runs":[{"name":"Tests","status":"completed","conclusion":"success"}]}"#;
    let red = r#"{"check_runs":[{"name":"Tests","status":"completed","conclusion":"failure"}]}"#;
    let skipped_jobs = r#"{"check_runs":[{"name":"Tests","status":"completed","conclusion":"success"},{"name":"deploy","status":"completed","conclusion":"skipped"}]}"#;
    let none = r#"{"check_runs":[]}"#;
    let refusal = |body: &str, message: &str, code: u16| {
        format!(
            r#"printf '%s\n' '{{"message":"{body}","status":"{code}"}}'; printf '%s\n' 'gh: {message} (HTTP {code})' >&2; exit 1"#
        )
    };
    let plan = refusal(
        "Upgrade to GitHub Pro or make this repository public to enable this feature.",
        "Upgrade to GitHub Pro or make this repository public to enable this feature.",
        403,
    );
    let team_plan = refusal(
        "Upgrade to GitHub Team or make this repository public to enable this feature.",
        "Upgrade to GitHub Team or make this repository public to enable this feature.",
        403,
    );
    let unprotected = refusal("Branch not protected", "Branch not protected", 404);
    let no_status_checks = refusal("Required status checks not enabled", "Required status checks not enabled", 404);
    let rate_limited = refusal("API rate limit exceeded for user.", "API rate limit exceeded for user.", 403);
    let no_scope = refusal("Resource not accessible by personal access token", "Resource not accessible by personal access token", 403);
    let none_declared = r#"printf '%s\n' '{"checks":[],"contexts":[]}'"#.to_string();
    let transport = "exit 1".to_string();

    for (case, protection, checks, proof, closes) in [
        ("plan answer, green main", &plan, green, None, true),
        ("team plan answer, green main", &team_plan, green, None, true),
        ("unprotected branch, green main", &unprotected, green, None, true),
        ("protected without status checks, green main", &no_status_checks, green, None, true),
        ("no required checks declared, green main", &none_declared, green, None, true),
        ("plan answer, green main with skipped jobs", &plan, skipped_jobs, None, true),
        ("plan answer, exact-SHA proof, no CI", &plan, none, Some(true), true),
        ("plan answer, red main", &plan, red, None, false),
        ("plan answer, no CI at all", &plan, none, None, false),
        ("plan answer, proof for an older SHA", &plan, none, Some(false), false),
        ("rate limited", &rate_limited, green, None, false),
        ("token lacks the scope", &no_scope, green, None, false),
        ("transport failure", &transport, green, None, false),
    ] {
        let (run, sha) = landed_epic_close_gh2825(no_queue, protection, checks, false, proof).await;
        assert_eq!(run.task.status == TaskStatus::Closed, closes, "{case}: {}", run.text);
        assert_eq!(run.is_error, !closes, "{case}: {}", run.text);
        if !closes {
            // Every refusal hands over the receipt the gate would accept.
            assert!(
                run.text.contains(&format!("ASSEMBLY_PROOF: head={sha} result=PASS")),
                "{case}: {}",
                run.text
            );
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn epic_close_requires_exact_main_ci_without_queue_cas_7e91e() {
    for checks in [
        r#"{"check_runs":[]}"#,
        r#"{"check_runs":[{"name":"Tests","status":"completed","conclusion":"cancelled"}]}"#,
        r#"{"check_runs":[{"name":"Tests","status":"completed","conclusion":"startup_failure"}]}"#,
        r#"{"check_runs":[{"name":"Tests","status":"completed","conclusion":"skipped"}]}"#,
        r#"{"check_runs":[{"name":"Tests","status":"queued","conclusion":null}]}"#,
        r#"{"check_runs":[{"name":"Tests","status":"completed","conclusion":"failure"}]}"#,
        r#"{"check_runs":[{"name":"Tests","status":"completed","conclusion":"neutral"}]}"#,
        r#"{"check_runs":[{"name":"Tests","status":"completed","conclusion":"skipped"},{"name":"Lint","status":"completed","conclusion":"success"}]}"#,
        r#"{"check_runs":[{"name":"Tests","conclusion":"success"}]}"#,
        r#"{"check_runs":[{"name":"Tests","head_sha":"wrong-sha","status":"completed","conclusion":"success"}]}"#,
        r#"{"total_count":101,"check_runs":[{"name":"Tests","status":"completed","conclusion":"success"}]}"#,
    ] {
        let run = landed_epic_ci_close_cas_7e91e(
            r#"{"data":{"repository":{"mergeQueue":null}}}"#,
            checks,
            false,
        )
        .await;
        assert!(run.is_error, "untested main must be refused: {}", run.text);
        assert_ne!(run.task.status, TaskStatus::Closed, "{}", run.text);
        assert!(run.text.contains("EPIC CI REQUIRED"), "{}", run.text);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn epic_close_green_main_and_queue_controls_cas_7e91e() {
    // GH #2269 / #2150: the actual epic-close path, with authenticated
    // API boundaries and real merge trees. Required check identities are
    // protocol data; no job-name vocabulary grants CI authority.
    for case in [
        "equivalent", "arbitrary-green", "different-tree", "different-config",
        "source-failed", "source-cancelled", "source-budget-blocked", "source-missing",
        "source-wrong-head", "different-app", "target-failed", "target-pending",
        "required-missing", "metadata-unavailable",
    ] {
        let check = |name: &str, conclusion: &str| serde_json::json!({
            "name":name, "app":{"id":15368}, "status":"completed", "conclusion":conclusion,
        });
        let mut source = vec![check("frontend checks", "success"), check("backend checks", "success")];
        let mut target = vec![check("frontend checks", "skipped"), check("backend checks", "skipped"), check("Post-merge receipt", "success")];
        match case {
            "arbitrary-green" => target = vec![check("frontend checks", "success"), check("backend checks", "success"), check("deploy", "success")],
            "source-failed" => source[0]["conclusion"] = serde_json::json!("failure"),
            "source-cancelled" => source[0]["conclusion"] = serde_json::json!("cancelled"),
            "source-budget-blocked" => source[0]["conclusion"] = serde_json::json!("startup_failure"),
            "source-missing" => { source.pop(); },
            "source-wrong-head" => source[0]["head_sha"] = serde_json::json!("wrong"),
            "different-app" => source[0]["app"]["id"] = serde_json::json!(999),
            "target-failed" => target[2]["conclusion"] = serde_json::json!("failure"),
            "target-pending" => target[2]["status"] = serde_json::json!("in_progress"),
            _ => {},
        }
        let mut required = vec![serde_json::json!({"context":"frontend checks", "app_id":15368}), serde_json::json!({"context":"backend checks", "app_id":15368})];
        if case == "required-missing" {
            required.push(serde_json::json!({"context":"necessary security job", "app_id":15368}));
        }
        let metadata = serde_json::json!({"checks":required});
        let metadata_status = if case == "metadata-unavailable" { "exit 1" } else { "exit 0" };
        let gh = format!(r#"#!/bin/sh
printf '%s\n' "$*" >> gh-requests.log
case "$1 $2" in
'repo view') printf '%s\n' '{{"nameWithOwner":"acme/epic"}}' ;;
'api graphql') printf '%s\n' '{{"data":{{"repository":{{"mergeQueue":null}}}}}}' ;;
'api --method')
  case "$4" in
  repos/acme/epic/branches/main/protection/required_status_checks)
    printf '%s\n' '{metadata}'; {metadata_status} ;;
  repos/acme/epic/commits/$(git rev-parse origin/main)/check-runs)
    printf '%s\n' '{{"check_runs":{target}}}' ;;
  repos/acme/epic/commits/$(git rev-parse epic/landed)/check-runs)
    printf '%s\n' '{{"check_runs":{source}}}' ;;
  *) exit 97 ;;
  esac ;;
*) exit 97 ;;
esac
"#, target=serde_json::to_string(&target).unwrap(), source=serde_json::to_string(&source).unwrap());
        let run = run_epic_close_fixture_cas_7e91e(0, "#!/bin/sh\ncat >/dev/null\n", |p| {
            git(p, &["checkout", "-q", "-b", "epic/landed", "main"]);
            std::fs::create_dir_all(p.join(".github/workflows")).unwrap();
            std::fs::write(p.join(".github/workflows/ci.yml"), "name: CI\non: [pull_request, push]\njobs: {}\n").unwrap();
            std::fs::write(p.join("delivery.js"), "export const delivered = true;\n").unwrap();
            git(p, &["add", ".github", "delivery.js"]);
            git(p, &["commit", "-q", "-m", "tested delivery and workflow"]);
            git(p, &["checkout", "-q", "main"]);
            if case == "different-tree" {
                std::fs::write(p.join("unrelated.js"), "export const untested = true;\n").unwrap();
                git(p, &["add", "unrelated.js"]);
                git(p, &["commit", "-q", "-m", "untested target change"]);
            }
            git(p, &["merge", "-q", "--no-ff", "epic/landed", "-m", "integrate epic"]);
            if case == "different-config" {
                std::fs::write(p.join(".github/workflows/ci.yml"), "name: changed CI\n").unwrap();
                git(p, &["add", ".github"]);
                git(p, &["commit", "-q", "--amend", "--no-edit"]);
                assert_eq!(git_commit_parent_count(p, "HEAD"), 2);
            }
            git(p, &["push", "-q", "origin", "main"]);
            ("epic/landed".into(), String::new())
        }, Some((&gh, false)), false).await;
        let closes = matches!(case, "equivalent" | "arbitrary-green");
        assert_eq!(run.task.status == TaskStatus::Closed, closes, "{case}: {}", run.text);
        assert_eq!(run.is_error, !closes, "{case}: {}", run.text);
    }

    let green = landed_epic_ci_close_cas_7e91e(
        r#"{"data":{"repository":{"mergeQueue":null}}}"#,
        r#"{"check_runs":[{"name":"Tests","status":"completed","conclusion":"success"}]}"#,
        false,
    )
    .await;
    assert!(!green.is_error, "{}", green.text);
    assert_eq!(green.task.status, TaskStatus::Closed, "{}", green.text);
    assert!(
        green.text.contains("branch=main")
            && green.text.contains("owner=acme")
            && green.text.contains("name=epic"),
        "{}",
        green.text
    );
    assert!(green.text.contains("/check-runs"), "{}", green.text);
    assert!(
        green.task.notes.contains("CI") && green.task.notes.contains("origin/main"),
        "{}",
        green.task.notes
    );

    let queued = landed_epic_ci_close_cas_7e91e(
        r#"{"data":{"repository":{"mergeQueue":{"id":"queue"}}}}"#,
        r#"{"check_runs":[]}"#,
        false,
    )
    .await;
    assert!(!queued.is_error, "{}", queued.text);
    assert_eq!(queued.task.status, TaskStatus::Closed);
    assert!(
        !queued.text.contains("/check-runs"),
        "queue proof must not add a CI run or lookup: {}",
        queued.text
    );

    let override_refused = landed_epic_ci_close_cas_7e91e(
        r#"{"data":{"repository":{"mergeQueue":null}}}"#,
        r#"{"check_runs":[{"name":"Tests","status":"completed","conclusion":"failure"}]}"#,
        true,
    )
    .await;
    assert!(override_refused.is_error, "{}", override_refused.text);
    assert!(override_refused.text.contains("[G-71]"), "{}", override_refused.text);
    assert_eq!(override_refused.task.status, TaskStatus::Open);
}

#[cfg(unix)]
#[tokio::test]
async fn epic_close_unknown_queue_preserves_existing_containment_cas_7e91e() {
    for queue in [
        "not-json",
        r#"{"data":{"repository":null}}"#,
        r#"{"errors":[{"message":"forbidden"}],"data":{"repository":{"mergeQueue":null}}}"#,
        r#"{"data":{"repository":{"mergeQueue":{}}}}"#,
    ] {
        let run = landed_epic_ci_close_cas_7e91e(
            queue,
            r#"{"check_runs":[{"name":"Tests","status":"completed","conclusion":"success"}]}"#,
            false,
        )
        .await;
        assert!(
            !run.is_error,
            "unknown queue preserves prior behaviour: {}",
            run.text
        );
        assert_eq!(run.task.status, TaskStatus::Closed);
        assert!(
            run.task.notes.contains("merge queue state is unconfirmed"),
            "{}",
            run.task.notes
        );
        assert!(
            !run.text.contains("/check-runs"),
            "unknown queue adds no CI policy: {}",
            run.text
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn epic_close_exact_default_assembly_receipt_cas_7e91e() {
    for queue in [
        r#"{"data":{"repository":{"mergeQueue":null}}}"#,
        r#"{"data":null}"#,
    ] {
        let gh = format!(
            r#"#!/bin/sh
case "$1 $2" in
'repo view') printf '%s\n' '{{"nameWithOwner":"acme/epic"}}' ;;
'api graphql') printf '%s\n' '{queue}' ;;
*) exit 97 ;;
esac
"#
        );
        for current in [false, true] {
            let run = run_epic_close_fixture_cas_7e91e(0, "#!/bin/sh\ncat >/dev/null\n", |p| {
            let old = rev_parse_local(p, "main");
            std::fs::write(p.join("delivery.js"), "export const integrated = true;\n").unwrap();
            git(p, &["add", "delivery.js"]);
            git(p, &["commit", "-q", "-m", "main integration"]);
            git(p, &["push", "-q", "origin", "main"]);
            git(p, &["branch", "epic/landed", "main"]);
            let head = if current { rev_parse_local(p, "main") } else { old };
            ("epic/landed".into(), format!("ASSEMBLY_PROOF: head={head} result=PASS command=integrated-suite log=assembly.log"))
        }, Some((&gh, false)), false).await;
            let closes = current || queue == r#"{"data":null}"#;
            assert_eq!(run.is_error, !closes, "{}", run.text);
            assert_eq!(
                run.task.status == TaskStatus::Closed,
                closes,
                "{}",
                run.text
            );
        }
    }
}

/// A surface checker that resolves at once and requires a real target.
#[cfg(unix)]
const FAST_REQUIRING_CHECKER_CAS_74CB: &str = concat!(
    "#!/usr/bin/env bash\n",
    "cat > /dev/null\n",
    "printf '%s\\n' 'SCOPED_PROOF_TARGET_ARGS: --test epic_proof_test'\n",
);

/// Commit an unreleased epic lane `epic/unreleased` and return its tip.
#[cfg(unix)]
fn unreleased_epic_lane_cas_74cb(p: &std::path::Path) -> String {
    git(p, &["checkout", "-q", "-b", "epic/unreleased", "main"]);
    std::fs::write(p.join("epic.rs"), "// unreleased epic work\n").unwrap();
    git(p, &["add", "epic.rs"]);
    git(p, &["commit", "-q", "-m", "feat: unreleased epic work"]);
    let tip = git_command(p, &["rev-parse", "HEAD"]).output().unwrap();
    String::from_utf8(tip.stdout).unwrap().trim().to_string()
}

/// cas-74cb: the cas-f0c7 production shape through the real handler. A
/// supervisor override close of an epic whose 64 terminal children point
/// at factory lanes and anchors deleted both locally and on origin must
/// return inside the 55 s MCP deadline and close the epic. On the released runtime the
/// epic merge gate finished in about 8.5 s (cas-9069 bounds it), then the
/// scoped-proof gate spawned the project's surface checker over the
/// epic's whole attributed diff with no bound: 38 s for 1228 paths, then a
/// second run to build the suggested command. This fixture's checker
/// sleeps past the deadline instead. The epic tip is contained in main
/// (released), so the close defers its build proof to that assembly.
#[cfg(unix)]
#[tokio::test]
async fn epic_override_close_with_deleted_child_lanes_closes_in_budget_cas_74cb() {
    let run = run_epic_override_close_cas_74cb(
        64,
        "#!/usr/bin/env bash\nsleep 60\n",
        |_| ("main".to_string(), String::new()),
    )
    .await;
    assert!(
        run.elapsed < std::time::Duration::from_secs(30),
        "epic override close must answer inside the MCP deadline, took {:?}: {}",
        run.elapsed,
        run.text
    );
    assert!(!run.is_error, "{}", run.text);
    assert_eq!(run.task.status, TaskStatus::Closed, "{}", run.text);
    assert!(
        run.task.notes.contains("BUILD PROOF deferred to epic assembly")
            && run.task.notes.contains("already contained in"),
        "the released epic defers to the release's assembly: {}",
        run.task.notes
    );
}

/// cas-74cb case (b), the cas-459b / cas-a25c shape: the epic's lane was
/// deleted after release and its tip is contained in the default branch.
/// A resolving checker would demand a scoped proof the epic does not
/// carry; release containment stands for it instead.
#[cfg(unix)]
#[tokio::test]
async fn released_epic_tip_defers_build_proof_cas_74cb() {
    let run = run_epic_override_close_cas_74cb(8, FAST_REQUIRING_CHECKER_CAS_74CB, |p| {
        unreleased_epic_lane_cas_74cb(p);
        git(p, &["checkout", "-q", "main"]);
        git(p, &["merge", "-q", "--no-ff", "epic/unreleased", "-m", "release epic"]);
        git(p, &["push", "-q", "origin", "main"]);
        // The epic lane was never kept on origin; only the local ref the
        // supervisor recreated at the released tip remains.
        git(p, &["branch", "-m", "epic/unreleased", "epic/released"]);
        ("epic/released".to_string(), String::new())
    })
    .await;
    assert!(!run.is_error, "{}", run.text);
    assert_eq!(run.task.status, TaskStatus::Closed, "{}", run.text);
    assert!(
        run.task.notes.contains("already contained in")
            && !run.text.contains("SCOPED_PROOF"),
        "release containment must replace the scoped proof: {}\n{}",
        run.text,
        run.task.notes
    );
}

/// cas-74cb case (a): an unreleased epic whose own passing ASSEMBLY_PROOF
/// head is the epic tip defers to that assembly.
#[cfg(unix)]
#[tokio::test]
async fn epic_with_covering_assembly_proof_defers_build_proof_cas_74cb() {
    let run = run_epic_close_fixture_cas_7e91e(8, FAST_REQUIRING_CHECKER_CAS_74CB, |p| {
        let tip = unreleased_epic_lane_cas_74cb(p);
        git(p, &["push", "-q", "origin", "epic/unreleased"]);
        git(p, &["checkout", "-q", "main"]);
        // A stale local epic ref must not displace its published delivery.
        git(p, &["branch", "-f", "epic/unreleased", "main"]);
        let notes = format!(
            "[2026-10-02 20:00] PROGRESS ASSEMBLY_PROOF: head={tip} result=PASS command=assembly-proof log=/tmp/assembly.log"
        );
        ("epic/unreleased".to_string(), notes)
    }, None, true)
    .await;
    assert!(!run.is_error, "{}", run.text);
    assert_eq!(run.task.status, TaskStatus::Closed, "{}", run.text);
    assert!(
        run.task.notes.contains("BUILD PROOF deferred to epic assembly")
            && run.task.notes.contains("covers its tip"),
        "{}",
        run.task.notes
    );
}

#[cfg(unix)]
#[tokio::test]
async fn epic_without_assembly_basis_warns_about_build_proof_cas_74cb() {
    let run = run_epic_override_close_cas_74cb(8, FAST_REQUIRING_CHECKER_CAS_74CB, |p| {
        unreleased_epic_lane_cas_74cb(p);
        // A passing proof of some other head does not cover this tip.
        (
            "epic/unreleased".to_string(),
            "[2026-10-02 20:00] PROGRESS ASSEMBLY_PROOF: head=0000000000000000000000000000000000000001 result=PASS command=x log=/tmp/x".to_string(),
        )
    })
    .await;
    assert!(!run.is_error, "{}", run.text);
    assert_eq!(run.task.status, TaskStatus::Closed, "{}", run.text);
    assert_eq!(run.task.notes.matches("[G-79]").count(), 1, "{}", run.task.notes);
    assert!(
        run.elapsed < std::time::Duration::from_secs(30),
        "{:?}",
        run.elapsed
    );
}

#[test]
fn missing_factory_branch_reports_unresolved_evidence_cas_3067() {
    let (dir, _bare) = handoff_repo();
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    git(p, &["branch", "-D", "factory/worker"]);
    let task = worker_task("worker");
    match run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p) {
        MergeStateGateOutcome::Unresolved(message) => {
            assert!(message.contains("factory/worker"), "{message}");
            assert!(
                !message.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff),
                "{message}"
            );
            assert!(
                message.contains("supervisor") && message.contains("commit_receipt"),
                "{message}"
            );
        }
        other => panic!("missing evidence must not become a merge count: {other:?}"),
    }
}

#[test]
fn missing_no_code_branch_still_requires_portable_proof_cas_3067() {
    let (dir, _bare) = handoff_repo();
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    git(p, &["branch", "-D", "factory/worker"]);
    for reference in [None, Some("token=secret-shaped")] {
        let mut task = worker_task("worker");
        task.execution_note = Some("no-code".into());
        task.external_ref = reference.map(str::to_string);
        match run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p) {
            MergeStateGateOutcome::Unresolved(message) => {
                assert!(message.contains("NO-CODE PROOF REQUIRED"), "{message}")
            }
            other => panic!("missing lane does not waive portable proof: {other:?}"),
        }
    }
}

#[test]
fn missing_no_code_branch_does_not_waive_retained_anchor_cas_3067() {
    let (dir, _bare) = handoff_repo();
    let p = dir.path();
    let anchor = head_sha(p);
    git(p, &["checkout", "-q", "main"]);
    git(p, &["branch", "-D", "factory/worker"]);
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.execution_note = Some("no-code".into());
    task.external_ref = Some("https://example.test/proof".into());
    task.deliverables.factory_branch_anchor = Some(anchor.clone());
    match run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p) {
        MergeStateGateOutcome::Unresolved(message) => {
            assert!(message.contains(&anchor), "{message}");
        }
        other => panic!("recorded code delivery stays binding: {other:?}"),
    }
    task.deliverables.factory_branch_anchor =
        Some("1234567890123456789012345678901234567890".into());
    assert!(
        matches!(
            run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p),
            MergeStateGateOutcome::Unresolved(_)
        ),
        "an unavailable retained anchor must not authorize no-code close"
    );
}

#[test]
fn missing_lane_requires_integrated_receipt_cas_3067() {
    let (dir, _bare) = handoff_repo();
    let p = dir.path();
    let receipt = head_sha(p);
    let task = worker_task("worker");
    git(p, &["checkout", "-q", "main"]);
    git(p, &["branch", "-D", "factory/worker"]);
    let window = TaskCommitReceiptWindow {
        supervisor_override_reason: None,
        not_before: chrono::Utc::now() - chrono::Duration::hours(1),
        basis: "task work cycle",
        task_floor: chrono::Utc::now() - chrono::Duration::hours(1),
        identity: TaskCommitIdentity {
            superseded_commits: Vec::new(),
            approved_merge_parents: Vec::new(),
            start_base: None,
            task_id: Some(task.id.clone()),
            known_commits: vec![receipt.clone()],
        },
    };
    let outcome = || {
        run_factory_branch_merge_gate_with_attribution(
            &task,
            &base_req(&task.id),
            "main",
            p,
            TaskCommitAttribution {
                receipt: Some(&receipt),
                window: Some(&window),
            },
        )
    };
    assert!(
        matches!(outcome(), MergeStateGateOutcome::Unresolved(_)),
        "unmerged receipt cannot replace missing branch evidence"
    );
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "integrated receipt",
            &receipt,
        ],
    );
    git(p, &["push", "-q", "origin", "main"]);
    match outcome() {
        MergeStateGateOutcome::ProceedWithNote(note) => {
            assert!(
                note.contains(&receipt) && note.contains("missing locally and on origin"),
                "{note}"
            );
        }
        other => panic!("validated integrated receipt survives lane deletion: {other:?}"),
    }
}
#[test]
fn pruned_local_lane_uses_origin_evidence_cas_3067() {
    let (dir, _bare) = handoff_repo();
    let p = dir.path();
    git(p, &["push", "-q", "origin", "factory/worker"]);
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "integrate delivery",
            "factory/worker",
        ],
    );
    git(p, &["push", "-q", "origin", "main"]);
    git(p, &["branch", "-D", "factory/worker"]);
    let task = worker_task("worker");
    assert!(
        matches!(
            run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p),
            MergeStateGateOutcome::Proceed
        ),
        "remote-only delivered lane must remain measurable"
    );
}
// --- cas-e33f (GH #1004): close after a worker → supervisor handoff -----

/// A `main` repo with a bare `origin` (so the trunk target is
/// remote-backed, the shape the GH #1004 staging target had) and a
/// worker branch `factory/worker` carrying one task commit.
fn handoff_repo() -> (TempDir, TempDir) {
    let bare = tempfile::tempdir().unwrap();
    git(bare.path(), &["init", "-q", "--bare"]);
    let dir = init_factory_repo("worker");
    let p = dir.path();
    git(p, &["remote", "add", "origin", bare.path().to_str().unwrap()]);
    git(p, &["push", "-q", "origin", "main"]);
    std::fs::write(p.join("delivery.rs"), "// task delivery\n").unwrap();
    git(p, &["add", "delivery.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task delivery"]);
    (dir, bare)
}

/// The task as `task action=transfer` leaves it: assignee is the
/// supervisor session (which has no factory branch), the worker's branch
/// is recorded, and the audit note names the handing-off agent.
fn handed_off_task() -> Task {
    let mut task = worker_task("0f4c2d9e-supervisor-session");
    task.deliverables
        .record_handoff_branch("factory/worker");
    task.notes = "[2026-09-24 15:05] Handoff from worker-session to \
                      0f4c2d9e-supervisor-session: merged to main"
        .to_string();
    task
}

fn merge_worker_into_origin_main(p: &std::path::Path) {
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker", "-m", "merge worker"]);
    git(p, &["push", "-q", "origin", "main"]);
    git(p, &["checkout", "-q", "factory/worker"]);
}

/// GH #1004 regression: worker merges to the target, transfers the task
/// to the supervisor, supervisor closes. The gate must measure the
/// worker's branch (merged) — not `factory/<supervisor>`, which does not
/// exist and used to read as one stranded commit.
#[test]
fn supervisor_close_after_handoff_measures_worker_branch_cas_e33f() {
    let (dir, _bare) = handoff_repo();
    let p = dir.path();
    merge_worker_into_origin_main(p);

    let task = handed_off_task();
    assert!(
        !git_ref_exists(p, "factory/0f4c2d9e-supervisor-session"),
        "precondition: the supervisor has no factory branch"
    );
    assert_eq!(
        close_measured_factory_branch(p, &task, "0f4c2d9e-supervisor-session"),
        "factory/worker"
    );
    let mut req = base_req(&task.id);
    req.supervisor_override = Some(true);
    let out = run_factory_branch_merge_gate(&task, &req, "main", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed),
        "merged worker delivery must close cleanly after a handoff, got {out:?}"
    );
}

/// The same handoff with the worker's commit NOT merged still refuses —
/// and names the worker's real branch, never the supervisor's.
#[test]
fn handoff_with_unmerged_worker_commit_rejects_naming_worker_branch_cas_e33f() {
    let (dir, _bare) = handoff_repo();
    let p = dir.path();

    let task = handed_off_task();
    let req = base_req(&task.id);
    match run_factory_branch_merge_gate(&task, &req, "main", p) {
        MergeStateGateOutcome::Reject(msg) => {
            assert!(msg.contains("factory/worker has 1 commit"), "{msg}");
            assert!(!msg.contains("0f4c2d9e-supervisor-session"), "{msg}");
        }
        other => panic!("unmerged handed-off work must still reject, got {other:?}"),
    }
}

/// A handoff whose worker branch is gone (pruned after merge) and that
/// left no anchor has no deliverable commits: the missing
/// supervisor-owned branch is not unmerged work.
#[test]
fn handoff_with_no_resolvable_branch_counts_no_deliverable_commits_cas_e33f() {
    let (dir, _bare) = handoff_repo();
    let p = dir.path();
    merge_worker_into_origin_main(p);
    git(p, &["checkout", "-q", "main"]);
    git(p, &["branch", "-D", "factory/worker"]);

    let task = handed_off_task();
    let req = base_req(&task.id);
    match run_factory_branch_merge_gate(&task, &req, "main", p) {
        MergeStateGateOutcome::ProceedWithNote(note) => {
            assert!(note.contains("no deliverable commits"), "{note}");
        }
        other => panic!("absent branches after a handoff must not strand, got {other:?}"),
    }
}

/// With the worker branch gone but the commit-time delivery anchor
/// recorded, the anchor is what gets measured: unmerged anchored work
/// still refuses.
#[test]
fn handoff_without_branch_measures_recorded_anchor_cas_e33f() {
    let (dir, _bare) = handoff_repo();
    let p = dir.path();
    let anchor = rev_parse_local(p, "factory/worker");
    git(p, &["checkout", "-q", "main"]);
    git(p, &["branch", "-D", "factory/worker"]);

    let mut task = handed_off_task();
    task.deliverables.factory_branch_anchor = Some(anchor);
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Unresolved(_)),
        "an unmerged anchored delivery must still reject, got {out:?}"
    );
}

/// Legacy transfers recorded only the audit note. The branch named by
/// the handing-off agent is found from it.
#[test]
fn legacy_handoff_note_alone_locates_worker_branch_cas_e33f() {
    let (dir, _bare) = handoff_repo();
    let p = dir.path();
    merge_worker_into_origin_main(p);

    let mut task = worker_task("0f4c2d9e-supervisor-session");
    task.notes = "[2026-09-24 15:05] Handoff from worker to 0f4c2d9e-supervisor-session".into();
    assert_eq!(task_delivery_branch(p, &task).as_deref(), Some("factory/worker"));
    let out = run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p);
    assert!(matches!(out, MergeStateGateOutcome::Proceed), "got {out:?}");
}

/// Scope guard: a task that never changed hands keeps measuring its own
/// assignee branch exactly as before.
#[test]
fn untransferred_task_keeps_measuring_own_branch_cas_e33f() {
    let (dir, _bare) = handoff_repo();
    let p = dir.path();
    let mut task = worker_task("worker");
    task.deliverables.parked_branch = Some("factory/worker".into());
    assert!(!task_changed_hands(&task));
    assert_eq!(close_measured_factory_branch(p, &task, "worker"), "factory/worker");
    let out = run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p);
    assert!(matches!(out, MergeStateGateOutcome::Reject(_)), "got {out:?}");
}

#[test]
fn handoff_prior_holders_reads_transfer_audit_notes_cas_e33f() {
    let notes = "[2026-09-24 14:00] Handoff from alpha to beta: first\n\n\
                     free text mentioning Handoff from nobody\n\n\
                     [2026-09-24 15:00] SUPERVISOR FORCE-TRANSFER by sup: released live lease \
                     from 'beta', reassigned to 'gamma'\n\n\
                     [2026-09-24 16:00] Handoff from gamma to sup";
    assert_eq!(handoff_prior_holders(notes), vec!["gamma", "beta", "alpha"]);
}

// --- cas-73b8: a per-task branch while factory/<worker> is frozen -------

/// `factory/worker` carries another task's parked delivery (frozen, one
/// unmerged commit). This task's commits live on the worker's per-task
/// branch `factory/worker-<task-id>`. The gate measures that branch: it
/// refuses naming it while unmerged, and proceeds once it is merged, even
/// though the frozen branch is still unmerged.
#[test]
fn per_task_branch_is_measured_while_the_worker_branch_is_frozen_cas_73b8() {
    let (dir, _bare) = handoff_repo();
    let p = dir.path();
    let task = worker_task("worker");
    let task_branch = format!("factory/worker-{}", task.id);
    git(p, &["checkout", "-q", "-b", &task_branch, "main"]);
    std::fs::write(p.join("next.rs"), "// next task\n").unwrap();
    git(p, &["add", "next.rs"]);
    git(p, &["commit", "-q", "-m", "feat: next task"]);

    assert_eq!(
        close_measured_factory_branch(p, &task, "worker"),
        task_branch
    );
    assert_eq!(
        task_delivery_branch(p, &task).as_deref(),
        Some(task_branch.as_str())
    );
    assert!(!task_changed_hands(&task));
    match run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p) {
        MergeStateGateOutcome::Reject(msg) => {
            assert!(msg.contains(&task_branch), "{msg}");
        }
        other => panic!("an unmerged per-task branch must refuse, got {other:?}"),
    }

    // Merge only the per-task branch; the frozen factory/worker stays out.
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            &task_branch,
            "-m",
            "merge next task",
        ],
    );
    git(p, &["push", "-q", "origin", "main"]);
    let out = run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p);
    assert!(
        matches!(
            out,
            MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_)
        ),
        "the merged per-task delivery must close, got {out:?}"
    );

    // A park that recorded the per-task branch is not a handoff.
    let mut parked = task.clone();
    parked.deliverables.parked_branch = Some(task_branch.clone());
    assert!(!task_changed_hands(&parked));

    // Only the remote copy left locally: origin/<branch> is measured.
    git(p, &["push", "-q", "origin", &task_branch]);
    git(p, &["fetch", "-q", "origin"]);
    git(p, &["branch", "-D", &task_branch]);
    assert_eq!(
        close_measured_factory_branch(p, &task, "worker"),
        format!("origin/{task_branch}")
    );
}

#[test]
fn qa_paths_use_task_tip_not_older_worker_lane_gh_1040() {
    let (dir, _bare) = handoff_repo();
    let repo = dir.path();
    let task = worker_task("worker");
    git(repo, &["checkout", "-q", "factory/worker"]);
    std::fs::create_dir_all(repo.join("web/src/components")).unwrap();
    std::fs::write(repo.join("web/src/components/EntryBox.tsx"), "export default null;\n").unwrap();
    git(repo, &["add", "web/src/components/EntryBox.tsx"]);
    git(repo, &["commit", "-q", "-m", "older UI task"]);
    let task_branch = format!("factory/worker-{}", task.id);
    git(repo, &["checkout", "-q", "-b", &task_branch, "main"]);
    std::fs::write(repo.join("next.py"), "print('next')\n").unwrap();
    git(repo, &["add", "next.py"]);
    git(repo, &["commit", "-q", "-m", "next task"]);
    let head = rev_parse_local(repo, "HEAD");

    assert_eq!(close_measured_factory_branch(repo, &task, "worker"), task_branch);
    let paths = crate::qa_pass::changed_paths_for_delivery(repo, "main", &head).unwrap();
    assert_eq!(paths, vec!["next.py"]);
    assert!(
        !crate::qa_pass::user_facing_reasons(
            &task,
            &crate::config::QaConfig::default(),
            Some(&paths),
            &[],
        )
        .is_eligible(),
        "the older lane's EntryBox.tsx must not make this Python delivery user-facing",
    );
}

/// cas-a472: a release-note park (CHANGELOG.md plus a docs/release-notes
/// draft) opened hub QA on "journeys:HUB-J1..HUB-J11". The installed
/// binary measured the worker's base lane, which still held a
/// hub-web/src/main.ts delivery (a Surface-wide path in the catalog).
/// Measured from the task's own tip, through the real journey catalog
/// and its helper, a docs-only diff maps to no journey and dispatches no
/// QA, while the hub-web source path still maps to its journeys.
#[test]
fn docs_only_park_maps_to_no_journey_while_hub_source_still_does_cas_a472() {
    let (dir, _bare) = handoff_repo();
    let repo = dir.path();
    let task = worker_task("worker");
    git(repo, &["checkout", "-q", "factory/worker"]);
    std::fs::create_dir_all(repo.join("hub-web/src")).unwrap();
    std::fs::write(repo.join("hub-web/src/main.ts"), "export {};\n").unwrap();
    git(repo, &["add", "hub-web/src/main.ts"]);
    git(repo, &["commit", "-q", "-m", "older hub-web task"]);
    let task_branch = format!("factory/worker-{}", task.id);
    git(repo, &["checkout", "-q", "-b", &task_branch, "main"]);
    std::fs::create_dir_all(repo.join("docs/release-notes")).unwrap();
    std::fs::write(repo.join("CHANGELOG.md"), "# Changelog\n").unwrap();
    std::fs::write(repo.join("docs/release-notes/2026-09-27-v34-slack.md"), "# Draft\n").unwrap();
    git(repo, &["add", "CHANGELOG.md", "docs/release-notes/2026-09-27-v34-slack.md"]);
    git(repo, &["commit", "-q", "-m", "release notes"]);
    let head = rev_parse_local(repo, "HEAD");
    // The project's real catalog and helper, left untracked so they are
    // in neither diff.
    // Embedded at build time: an archived test runs away from the
    // producer checkout, so it must not read it at runtime.
    std::fs::create_dir_all(repo.join("scripts")).unwrap();
    std::fs::create_dir_all(repo.join("docs/qa")).unwrap();
    std::fs::write(
        repo.join("scripts/journeys-for-diff.py"),
        include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../scripts/journeys-for-diff.py")),
    )
    .unwrap();
    std::fs::write(
        repo.join("docs/qa/journeys.md"),
        include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../docs/qa/journeys.md")),
    )
    .unwrap();
    let qa = crate::config::QaConfig::default();

    let docs = crate::qa_pass::changed_paths_for_delivery(repo, "main", &head).unwrap();
    assert_eq!(docs, vec!["CHANGELOG.md", "docs/release-notes/2026-09-27-v34-slack.md"]);
    let docs_journeys = crate::qa_pass::catalog_journeys_for(repo, None, &docs);
    assert!(docs_journeys.is_empty(), "a docs-only diff maps to no journey: {docs_journeys:?}");
    assert!(
        !crate::qa_pass::user_facing_reasons(&task, &qa, Some(&docs), &docs_journeys).is_eligible(),
        "a docs-only park is not user-facing",
    );

    let lane = crate::qa_pass::changed_paths_for_delivery(repo, "main", "factory/worker").unwrap();
    assert!(lane.contains(&"hub-web/src/main.ts".to_string()), "{lane:?}");
    let lane_journeys = crate::qa_pass::catalog_journeys_for(repo, None, &lane);
    assert!(
        ["HUB-J1", "HUB-J8", "HUB-J12"].iter().all(|id| lane_journeys.iter().any(|journey| journey == id)),
        "hub-web/src/main.ts is Surface-wide and maps to every hub journey: {lane_journeys:?}",
    );
    let reasons = crate::qa_pass::user_facing_reasons(&task, &qa, Some(&lane), &lane_journeys).reasons;
    assert!(reasons.iter().any(|reason| reason.starts_with("journeys:HUB-J1")), "{reasons:?}");

    let one = crate::qa_pass::catalog_journeys_for(repo, None, &["hub-web/src/connection.ts".to_string()]);
    assert!(
        !one.is_empty() && one.len() < lane_journeys.len(),
        "a narrower hub-web source path maps to its own journeys, not all: {one:?}",
    );
}

/// cas-93db fixture (the cas-1451 shape): the worker's plain
/// `factory/worker` ends in cas-0906's delivery, already merged into the
/// target; this task's commit, when `with_delivery`, sits on the per-task
/// branch the worker opened for another task, `factory/worker-cas-6b75`.
fn plain_branch_claims_another_task_fixture(with_delivery: bool) -> TempDir {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(p.join("other.rs"), "fn other() {}\n").unwrap();
    git(p, &["add", "other.rs"]);
    git(p, &["commit", "-q", "-m", "fix(task): another task's delivery (cas-0906)"]);
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker", "-m", "Merge branch 'factory/worker'"]);
    git(p, &["checkout", "-q", "-b", "factory/worker-cas-6b75", "main"]);
    std::fs::write(p.join("prior.rs"), "fn prior() {}\n").unwrap();
    git(p, &["add", "prior.rs"]);
    git(p, &["commit", "-q", "-m", "fix(task): the per-task branch's own task (cas-6b75)"]);
    if with_delivery {
        std::fs::write(p.join("mine.rs"), "fn mine() {}\n").unwrap();
        git(p, &["add", "mine.rs"]);
        git(p, &["commit", "-q", "-m", "fix(task): this task's delivery (cas-test1)"]);
    }
    git(p, &["checkout", "-q", "main"]);
    dir
}

/// cas-93db: closing a task whose commit lives on another per-task branch
/// measures the branch whose commits claim it, never the plain branch
/// that ends in another task's merged delivery.
#[test]
fn close_binds_the_branch_claiming_the_task_not_a_plain_branch_claiming_another_cas_93db() {
    let dir = plain_branch_claims_another_task_fixture(true);
    let p = dir.path();
    let task = worker_task("worker");
    assert_eq!(close_measured_factory_branch(p, &task, "worker"), "factory/worker-cas-6b75");
    match run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p) {
        MergeStateGateOutcome::Reject(message) => {
            assert!(message.contains("factory/worker-cas-6b75"), "{message}")
        }
        other => panic!("the unmerged delivery must not close against cas-0906's tip: {other:?}"),
    }
}

/// cas-93db: when no branch claims the task and the plain branch ends in
/// another task's delivery, close refuses with a reason instead of
/// binding to that delivery.
#[test]
fn close_refuses_when_only_a_plain_branch_claiming_another_task_resolves_cas_93db() {
    let dir = plain_branch_claims_another_task_fixture(false);
    let p = dir.path();
    let task = worker_task("worker");
    assert_ne!(close_measured_factory_branch(p, &task, "worker"), "factory/worker");
    match run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p) {
        MergeStateGateOutcome::Unresolved(message) => {
            assert!(message.contains("DELIVERY BRANCH UNRESOLVED"), "{message}");
            assert!(message.contains("cas-0906"), "{message}");
        }
        other => panic!("another task's merged delivery must not close this task: {other:?}"),
    }
}

fn transferred_delivery_gh1180() -> (TempDir, Task, String) {
    let dir = init_factory_repo("original");
    let p = dir.path();
    std::fs::write(p.join("delivered.rs"), "fn delivered() {}\n").unwrap();
    git(p, &["add", "delivered.rs"]);
    git(p, &["commit", "-q", "-m", "finished delivery"]);
    let anchor = head_sha(p);
    git(p, &["checkout", "-q", "-b", "factory/receiver", "main"]);
    std::fs::write(p.join("other.rs"), "fn other() {}\n").unwrap();
    git(p, &["add", "other.rs"]);
    git(p, &["commit", "-q", "-m", "other work (cas-0906)"]);
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/original", "-m", "merge delivery"]);
    let mut task = worker_task("receiver");
    task.deliverables.parked_branch = Some("factory/original".into());
    task.deliverables.factory_branch_anchor = Some(anchor.clone());
    (dir, task, anchor)
}

#[test]
fn transferred_merged_delivery_resolves_parked_branch_gh1180() {
    let (dir, task, anchor) = transferred_delivery_gh1180();
    let p = dir.path();
    assert_eq!(
        resolve_close_delivery_branch(p, &task, "receiver").unwrap(),
        "factory/original",
    );
    let mut req = base_req(&task.id);
    let merge_receipt = head_sha(p);
    let window = window_at(1_000_000_000, "latest task lease claim/transfer");
    for receipt in [&anchor, &merge_receipt] {
        req.commit_receipt = Some(receipt.clone());
        let out = run_factory_branch_merge_gate_with_attribution(
            &task, &req, "main", p,
            TaskCommitAttribution { receipt: Some(receipt), window: Some(&window) },
        );
        assert!(matches!(out, MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_)), "{out:?}");
    }
}

/// GH #1664: a squash-integrated parked delivery must outrank the
/// assignee's unrelated current lane, including a remote-only source.
#[test]
fn parked_squash_delivery_outranks_reassigned_lane_cas_0876() {
    let (dir, mut task, anchor) = transferred_delivery_gh1180();
    let p = dir.path();
    // Remove the merge's ancestry while retaining the delivered content.
    git(p, &["reset", "--hard", "HEAD^1"]);
    git(p, &["merge", "--squash", "factory/original"]);
    git(p, &["commit", "-q", "-m", "squash delivery (cas-test1)"]);
    let receipt = head_sha(p);
    assert!(!git_commit_is_ancestor(p, &anchor, "main"));
    // Ordinary untagged commits on the new lane cannot override durable
    // delivery identity merely because there is no foreign task tag.
    git(p, &["checkout", "-q", "factory/receiver"]);
    git(p, &["commit", "--amend", "-q", "-m", "current lane work"]);
    git(p, &["checkout", "-q", "main"]);
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:fixture".into(), target_branch: "main".into(),
    });
    for remote_only in [false, true] {
        let expected = if remote_only {
            git(p, &["update-ref", "refs/remotes/origin/factory/original", &anchor]);
            git(p, &["branch", "-D", "factory/original"]);
            "origin/factory/original"
        } else { "factory/original" };
        assert_eq!(task_delivery_branch(p, &task).as_deref(), Some(expected));
        assert_eq!(resolve_close_delivery_branch(p, &task, "receiver").unwrap(), expected);
        let mut req = base_req(&task.id);
        req.commit_receipt = Some(receipt.clone());
        let window = TaskCommitReceiptWindow {
            identity: task_commit_identity(&task, None),
            ..window_at(1_000_000_000, "latest task lease claim/transfer")
        };
        let out = run_factory_branch_merge_gate_with_attribution(
            &task, &req, "main", p,
            TaskCommitAttribution { receipt: Some(&receipt), window: Some(&window) },
        );
        assert!(matches!(out, MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_)), "{out:?}");
    }
}

#[test]
fn transferred_merged_delivery_resolves_remote_handoff_branch_gh1180() {
    let (dir, mut task, anchor) = transferred_delivery_gh1180();
    let p = dir.path();
    git(p, &["update-ref", "refs/remotes/origin/factory/original", &anchor]);
    git(p, &["branch", "-D", "factory/original"]);
    task.deliverables.parked_branch = None;
    task.deliverables.record_handoff_branch("factory/original");
    assert_eq!(
        resolve_close_delivery_branch(p, &task, "receiver").unwrap(),
        "origin/factory/original",
    );
    let out = run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p);
    assert!(matches!(out, MergeStateGateOutcome::Proceed), "{out:?}");
}

#[test]
fn transferred_merged_delivery_identity_survives_new_lease_gh1180() {
    let (dir, mut task, receipt) = transferred_delivery_gh1180();
    // Legacy handoffs may retain the branch without a parked SHA. Its
    // exact tip still links a prior-cycle receipt to this task.
    task.deliverables.factory_branch_anchor = None;
    let known = current_factory_branch_receipt_for_identity(dir.path(), &task, &receipt);
    assert_eq!(known.as_deref(), Some(receipt.as_str()));
    let window = TaskCommitReceiptWindow {
        not_before: chrono::Utc::now() + chrono::Duration::hours(1),
        task_floor: chrono::Utc::now() - chrono::Duration::hours(1),
        basis: "latest task lease claim/transfer",
        supervisor_override_reason: None,
        identity: task_commit_identity(&task, known),
    };
    validate_task_commit_receipt(dir.path(), &receipt, "main", &window)
        .expect("transfer must preserve attribution of the merged delivery");
}

#[test]
fn transferred_merged_delivery_rejects_foreign_handoff_gh1180() {
    let (dir, mut task, _) = transferred_delivery_gh1180();
    task.deliverables.factory_branch_anchor = None;
    git(dir.path(), &["branch", "-f", "factory/original", "factory/receiver"]);
    let error = resolve_close_delivery_branch(dir.path(), &task, "receiver")
        .expect_err("a handoff branch recycled for another task is not this delivery");
}

#[test]
fn transferred_merged_delivery_missing_branch_validates_receipt_gh1180() {
    let (dir, mut task, receipt) = transferred_delivery_gh1180();
    let p = dir.path();
    git(p, &["branch", "-D", "factory/original"]);
    task.deliverables.factory_branch_anchor = None;
    let mut req = base_req(&task.id);
    let window = window_at(1_000_000_000, "latest task lease claim/transfer");
    let unmerged = rev_parse_local(p, "factory/receiver");
    for (supplied, refusal) in [
        ("not-a-commit", Some("hexadecimal")),
        (unmerged.as_str(), Some("not an ancestor")),
        (receipt.as_str(), None),
    ] {
        req.commit_receipt = Some(supplied.into());
        let out = run_factory_branch_merge_gate_with_attribution(
            &task, &req, "main", p,
            TaskCommitAttribution { receipt: Some(supplied), window: Some(&window) },
        );
        match (refusal, out) {
            (Some(reason), MergeStateGateOutcome::Unresolved(message)) => {
                assert!(message.contains(reason), "{message}");
            }
            (None, MergeStateGateOutcome::ProceedWithNote(note)) => {
                assert!(note.contains(&receipt), "{note}");
            }
            (expected, other) => panic!("expected {expected:?}, got {other:?}"),
        }
    }
}

/// cas-a44a: a task reopened and reassigned keeps the previous worker's
/// `parked_branch`. When the new worker re-parks from its own per-task
/// branch, the merge-request, close and QA readers all name that branch,
/// and the anchor is the new tip. The old branch stays a handoff record.
#[test]
fn re_park_after_reassignment_records_the_new_workers_branch_cas_a44a() {
    let dir = init_factory_repo("old");
    let p = dir.path();
    git(p, &["checkout", "-q", "-b", "factory/old-cas-test1"]);
    std::fs::write(p.join("draft.md"), "first cycle\n").unwrap();
    git(p, &["add", "draft.md"]);
    git(p, &["commit", "-q", "-m", "first cycle (cas-test1)"]);
    let old_tip = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/old-cas-test1", "-m", "merge first cycle"]);
    git(p, &["checkout", "-q", "-b", "factory/new-cas-test1"]);
    std::fs::write(p.join("draft.md"), "second cycle\n").unwrap();
    git(p, &["add", "draft.md"]);
    git(p, &["commit", "-q", "-m", "second cycle (cas-test1)"]);
    let new_tip = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);

    // Reopened (anchor retired) and reassigned to `new`.
    let mut task = worker_task("new");
    task.deliverables.parked_branch = Some("factory/old-cas-test1".into());
    task.deliverables.factory_branch_anchor = Some(old_tip.clone());
    task.deliverables.retain_factory_branch_anchor_as_history();

    // The re-park records what the merge gate measured.
    let measured = close_measured_factory_branch(p, &task, "new");
    let measured_tip = resolve_branch_sha(p, &measured);
    task.deliverables
        .record_park(Some(&measured), measured_tip.as_deref(), Some("new"));
    task.status = TaskStatus::AwaitingMerge;

    assert_eq!(task.deliverables.factory_branch_anchor.as_deref(), Some(new_tip.as_str()));
    assert_eq!(
        crate::prompt_revalidation::merge_request_branch(Some(&task), Some(p)).as_deref(),
        Some("factory/new-cas-test1"),
        "the merge-request reader names the new worker's branch"
    );
    assert_eq!(close_measured_factory_branch(p, &task, "new"), "factory/new-cas-test1");
    assert_eq!(
        task.deliverables.parked_branch.as_deref(),
        Some("factory/new-cas-test1")
    );
    assert!(
        task.deliverables
            .handoff_branches
            .iter()
            .any(|branch| branch == "factory/old-cas-test1"),
        "the previous worker's branch stays linked to the task: {:?}",
        task.deliverables.handoff_branches
    );
    assert!(task.deliverables.historical_factory_branch_anchors.contains(&old_tip));
}

/// cas-a44a: an AwaitingMerge retry after a handoff to the supervisor
/// keeps the parked branch; a re-park on the same branch keeps the
/// commit-time anchor.
#[test]
fn re_park_on_the_same_branch_keeps_its_records_cas_a44a() {
    let mut deliverables = cas_types::TaskDeliverables {
        parked_branch: Some("factory/worker-cas-test1".into()),
        factory_branch_anchor: Some("a".repeat(40)),
        ..Default::default()
    };
    deliverables.record_park(Some("origin/factory/worker-cas-test1"), Some(&"b".repeat(40)), Some("worker"));
    assert_eq!(deliverables.parked_branch.as_deref(), Some("factory/worker-cas-test1"));
    assert_eq!(deliverables.factory_branch_anchor, Some("a".repeat(40)));
    assert!(deliverables.handoff_branches.is_empty());
}

#[test]
fn per_task_close_ignores_legacy_start_on_parked_lane_gh1353() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let base = head_sha(p);
    std::fs::create_dir_all(p.join(".cas")).unwrap();
    std::fs::write(p.join(".cas/config.toml"), "[project]\ncanonical_id = \"gh1353\"\n").unwrap();
    let target = cas_types::WorkTarget {
        repo_selector: "project:gh1353".into(), target_branch: "main".into(),
    };
    // The old runtime recorded the reusable lane, which still backs
    // the parked task's open PR. It must never be suggested for push.
    std::fs::write(p.join("parked.rs"), "// parked\n").unwrap();
    git(p, &["add", "parked.rs"]);
    git(p, &["commit", "-q", "-m", "parked work"]);
    let parked = head_sha(p);
    git(p, &["checkout", "-q", "-b", "factory/worker-cas-test1", "main"]);
    std::fs::write(p.join("own.rs"), "// own\n").unwrap();
    git(p, &["add", "own.rs"]);
    git(p, &["commit", "-q", "-m", "fix(cas-test1): own work"]);
    let tip = head_sha(p);
    let mut task = worker_task("worker");
    task.deliverables.work_target = Some(target.clone());
    task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target: target, assignee: "worker".into(),
        branch: "factory/worker".into(), base_sha: base.clone(),
    });
    let branch = resolve_close_delivery_branch(p, &task, "worker").unwrap();
    assert_eq!(branch, "factory/worker-cas-test1");
    let refusal = unpushed_delivery_tip_refusal(&branch, &tip, Some(&base));

    assert_eq!(head_sha(p), tip);
    assert_eq!(rev_parse_local(p, "factory/worker"), parked);
}

/// cas-985f: merging the released trunk into an epic-bound lane, as
/// instructed and without a rebase, brings other tasks' released commits.
/// They are upstream, so the lane still resolves to its own commit; an
/// unreleased branch carrying another task's work is still refused.
#[test]
fn merging_released_main_into_an_epic_lane_is_upstream_but_unreleased_work_is_foreign_cas_985f() {
    let mut failures = Vec::new();
    for (merged, foreign, shadow, octopus) in [
        ("main", false, false, false),
        ("factory/other-cas-0e2b", true, false, false),
        // cas-77b81: a branch cannot impersonate the released remote.
        ("factory/other-cas-0e2b", true, true, false),
        // Each side parent may independently belong to target or trunk.
        ("main", false, false, true),
    ] {
        let dir = init_factory_repo_with_parent("worker", "main");
        let p = dir.path();
        std::fs::create_dir_all(p.join(".cas")).unwrap();
        std::fs::write(p.join(".cas/config.toml"), "[project]\ncanonical_id = \"cas985f\"\n").unwrap();
        git(p, &["branch", "epic/next", "main"]);
        git(p, &["checkout", "-q", "-b", "factory/worker-cas-test1", "epic/next"]);
        let base = head_sha(p);
        std::fs::write(p.join("own.rs"), "// own\n").unwrap();
        git(p, &["add", "own.rs"]);
        git(p, &["commit", "-q", "-m", "fix(cas-test1): own work"]);
        let own = head_sha(p);
        // Released on main by another task, after this lane started.
        git(p, &["checkout", "-q", "main"]);
        std::fs::write(p.join("released.rs"), "// released\n").unwrap();
        git(p, &["add", "released.rs"]);
        git(p, &["commit", "-q", "-m", "fix(cas-0e1a): released work"]);
        git(p, &["checkout", "-q", "-b", "factory/other-cas-0e2b", "main"]);
        std::fs::write(p.join("unreleased.rs"), "// unreleased\n").unwrap();
        git(p, &["add", "unreleased.rs"]);
        git(p, &["commit", "-q", "-m", "fix(cas-0e2b): unreleased work"]);
        if shadow {
            git(p, &["update-ref", "refs/remotes/origin/main", "refs/heads/main"]);
            git(p, &["branch", "origin/main", "factory/other-cas-0e2b"]);
        }
        if octopus {
            git(p, &["checkout", "-q", "epic/next"]);
            commit_local(p, "epic.rs", "fix(cas-0e3b): integrated epic work");
        }
        git(p, &["checkout", "-q", "factory/worker-cas-test1"]);
        if octopus {
            git(p, &["merge", "-q", "--no-ff", "--no-edit", "epic/next", "main"]);
            let parents = git_stdout_lines(p, &["rev-list", "--parents", "-n", "1", "HEAD"]).unwrap();
            assert_eq!(parents[0].split_whitespace().count(), 4);
        } else {
            git(p, &["merge", "-q", "--no-ff", "--no-edit", merged]);
        }
        let target = cas_types::WorkTarget {
            repo_selector: "project:cas985f".into(), target_branch: "epic/next".into(),
        };
        let mut task = worker_task("worker");
        task.deliverables.work_target = Some(target.clone());
        task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: target, assignee: "worker".into(),
            branch: "factory/worker-cas-test1".into(), base_sha: base,
        });
        match task_attribution::started_delivery(p, &task) {
            Ok(delivery) if !foreign => {
                assert_eq!(delivery.map(|d| d.commits), Some(vec![own.clone()]), "merging {merged}");
            }
            Err(error) if foreign => {
                assert!(error.contains("cas-0e2b"), "{error}");
            }
            other => failures.push(format!("merging {merged}, shadow={shadow}: unexpected {:?}", other.map(|d| d.map(|d| d.commits)))),
        }
        if octopus && !parked_anchor_advance_with_target_is_attributable(
            p, &own, &head_sha(p), &task.id, None, "epic/next",
        ) {
            failures.push("mixed epic/main octopus sync must retain the parked delivery identity".into());
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Without a per-task branch the worker's own branch is measured, as
/// before.
#[test]
fn without_a_per_task_branch_the_worker_branch_is_measured_cas_73b8() {
    let (dir, _bare) = handoff_repo();
    let p = dir.path();
    let task = worker_task("worker");
    assert_eq!(
        close_measured_factory_branch(p, &task, "worker"),
        "factory/worker"
    );
    assert!(worker_task_branch_ref(p, "worker", &task.id).is_none());
}

// --- cas-e74c (GH #80 / #62 symptoms 3-4): delivery-scoped guard -------
//
// The guard used to evaluate the worker's ENTIRE registered lane
// branch. Three real deadlocks followed: a cherry-pick delivery from a
// reused lane could never close even with a valid, target-reachable
// `commit_receipt`; a zero-commit task inherited the lane's unrelated
// commits; and work done on a clean task-local branch, merged before
// close, still bounced because the guard keyed on the lane name.

/// Commit with an explicit committer/author date so a test can place
/// commits before or after a task's attribution window.
fn git_at(dir: &std::path::Path, args: &[&str], date: &str) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@test")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@test")
        .env("GIT_AUTHOR_DATE", date)
        .env("GIT_COMMITTER_DATE", date)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .status()
        .expect("git");
    assert!(status.success(), "git {args:?} failed");
}

fn commit_file_at(dir: &std::path::Path, name: &str, body: &str, date: &str) {
    std::fs::write(dir.join(name), body).unwrap();
    git_at(dir, &["add", name], date);
    git_at(dir, &["commit", "-q", "-m", &format!("feat: {name}")], date);
}

fn window_at(epoch: i64, basis: &'static str) -> TaskCommitReceiptWindow {
    TaskCommitReceiptWindow {
        supervisor_override_reason: None,
        not_before: chrono::DateTime::from_timestamp(epoch, 0).unwrap(),
        basis,
        task_floor: chrono::DateTime::from_timestamp(epoch, 0).unwrap(),
        identity: TaskCommitIdentity::default(),
    }
}

fn head_sha(dir: &std::path::Path) -> String {
    let out = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(dir)
        .output()
        .expect("git rev-parse");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// GH #80: the lane carries prior-session commits the supervisor
/// deliberately refused to merge; the task's own work was cherry-picked
/// onto the parent and handed back as a `commit_receipt`. The receipt IS
/// the delivery evidence — close must pass, logging the lane residue.
#[test]
fn reused_lane_close_with_valid_receipt_proceeds_with_residue_note() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    // Two prior-session commits stranded on the reused lane.
    commit_file_at(p, "old-a.rs", "// a\n", "2020-01-01T00:00:00Z");
    commit_file_at(p, "old-b.rs", "// b\n", "2020-01-02T00:00:00Z");
    // This task's delivery, cherry-picked onto main as a new SHA.
    git(p, &["checkout", "-q", "main"]);
    commit_file_at(p, "delivery.rs", "// delivered\n", "2026-08-04T12:00:00Z");
    let receipt = head_sha(p);
    git(p, &["checkout", "-q", "factory/worker"]);

    let task = worker_task("worker");
    let mut req = base_req(&task.id);
    req.commit_receipt = Some(receipt.clone());
    let window = window_at(1_000_000_000, "latest task lease claim/transfer");

    let out = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        p,
        TaskCommitAttribution {
            receipt: Some(&receipt),
            window: Some(&window),
        },
    );
    match out {
        MergeStateGateOutcome::ProceedWithNote(note) => {
            assert!(
                note.contains(&receipt),
                "note must record the accepted receipt: {note}"
            );
            assert!(
                note.contains("factory/worker") && note.contains("2 commit"),
                "note must log the unmerged lane residue: {note}"
            );
        }
        other => panic!("valid receipt must clear the lane guard, got {other:?}"),
    }
    let reused = init_factory_repo("worker");
    let p = reused.path();
    commit_file_at(p, "prior.rs", "fn prior_task() {}\n", "2020-01-01T00:00:00Z");
    let prior = head_sha(p);
    commit_file_at(p, "current.rs", "fn current_task() {}\n", "2026-08-04T12:00:00Z");
    let current_receipt = head_sha(p);
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "--no-ff", "factory/worker", "-m", "integrate reused lane"]);
    git(p, &["revert", "--no-edit", &prior]);
    validate_task_commit_receipt(p, &current_receipt, "main", &window)
        .expect("a receipt must not inherit an earlier task's reverted path on the reused lane");
}

/// cas-da3f (GH #382): a child whose parent epic has not been advanced
/// after a squash delivery to main must not deadlock. The receipt is the
/// integration commit (not the rewritten factory SHA), and the note must
/// preserve the exact stale-epic evidence for later status/review flows.
#[test]
fn lagging_clean_epic_accepts_receipt_fully_validated_on_integration_branch() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let epic = "epic/lagging-after-main-delivery";

    git(p, &["checkout", "-q", "main"]);
    git(p, &["checkout", "-q", "-b", epic]);
    let epic_tip = head_sha(p);
    git(p, &["checkout", "-q", "factory/worker"]);
    commit_file_at(p, "delivered.rs", "// delivered\n", "2026-08-14T12:00:00Z");

    // GitHub-style squash delivery creates integration commit B rather
    // than retaining worker commit A in main's ancestry.
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--squash", "factory/worker"]);
    git_at(
        p,
        &["commit", "-q", "-m", "feat: delivered via squash"],
        "2026-08-14T12:01:00Z",
    );
    let receipt = head_sha(p);
    let integration_tip = receipt.clone();
    assert!(
        git_commit_is_ancestor(p, &epic_tip, &integration_tip),
        "precondition: epic must be a clean ancestor of main"
    );
    assert_ne!(epic_tip, integration_tip, "precondition: epic must lag");
    git(p, &["checkout", "-q", "factory/worker"]);

    let task = worker_task("worker");
    let mut req = base_req(&task.id);
    req.commit_receipt = Some(receipt.clone());
    let window = window_at(1_000_000_000, "latest task lease claim/transfer");
    let out = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        epic,
        p,
        TaskCommitAttribution {
            receipt: Some(&receipt),
            window: Some(&window),
        },
    );

    match out {
        MergeStateGateOutcome::ProceedWithNote(note) => {
            assert!(
                note.contains("CAS_CLOSE_LAGGING_EPIC_RECEIPT_V1"),
                "lagging-epic acceptance must be machine-readable: {note}"
            );
            assert!(
                note.contains("integration_branch=main")
                    && note.contains(&format!("epic_branch={epic}"))
                    && note.contains(&format!("epic_tip={epic_tip}"))
                    && note.contains(&format!("integration_tip={integration_tip}")),
                "lagging-epic note must retain resolved branch and exact tips: {note}"
            );
            assert!(
                note.contains(&receipt) && note.contains("accepted commit_receipt"),
                "the ordinary receipt proof must remain visible in the audit note: {note}"
            );
        }
        other => panic!(
            "clean-behind epic with a receipt fully valid on main must proceed, got {other:?}"
        ),
    }
}

/// A diverged epic cannot be advanced safely by a close gate. Even a
/// receipt valid on main must retain the normal epic-target rejection.
#[test]
fn divergent_epic_does_not_accept_main_receipt_fallback() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let epic = "epic/diverged-from-main";

    git(p, &["checkout", "-q", "main"]);
    git(p, &["checkout", "-q", "-b", epic]);
    commit_file_at(
        p,
        "epic-only.rs",
        "// explicit epic work\n",
        "2026-08-14T11:00:00Z",
    );
    let epic_tip = head_sha(p);
    git(p, &["checkout", "-q", "factory/worker"]);
    commit_file_at(p, "delivered.rs", "// delivered\n", "2026-08-14T12:00:00Z");

    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--squash", "factory/worker"]);
    git_at(
        p,
        &["commit", "-q", "-m", "feat: delivered via squash"],
        "2026-08-14T12:01:00Z",
    );
    let receipt = head_sha(p);
    assert!(
        !git_commit_is_ancestor(p, &epic_tip, &receipt),
        "precondition: an epic with its own commit must diverge from main"
    );
    git(p, &["checkout", "-q", "factory/worker"]);

    let task = worker_task("worker");
    let mut req = base_req(&task.id);
    req.commit_receipt = Some(receipt.clone());
    let window = window_at(1_000_000_000, "latest task lease claim/transfer");
    let out = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        epic,
        p,
        TaskCommitAttribution {
            receipt: Some(&receipt),
            window: Some(&window),
        },
    );

    match out {
        MergeStateGateOutcome::Reject(message) => {
            assert!(
                message.contains("not an ancestor of epic/diverged-from-main"),
                "divergent epic must retain the detailed epic-target receipt rejection: {message}"
            );
            assert!(
                !message.contains("CAS_CLOSE_LAGGING_EPIC_RECEIPT_V1"),
                "a divergent epic must never receive the lagging-epic acceptance: {message}"
            );
        }
        other => panic!("divergent epic must remain fail-closed, got {other:?}"),
    }
}

/// GH #62 symptom 4: the delivery lives on a clean task-local branch that
/// was merged into the parent BEFORE close. The guard must resolve merge
/// state from the receipt's ancestry, not the registered lane name.
///
/// cas-b62d: the task-local branch must not be named
/// `factory/<assignee>-<task-id>`. Since cas-73b8 that is the worker's own
/// per-task branch, which the close gate measures directly (see
/// `merged_per_task_branch_is_measured_and_proceeds_cas_73b8`). The old
/// fixture name took that path and never reached the receipt-ancestry
/// logic this test exists for.
#[test]
fn clean_task_local_branch_merged_before_close_proceeds() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    commit_file_at(p, "unrelated.rs", "// other task\n", "2020-03-01T00:00:00Z");
    // Task work on its own branch, cut from main and merged into main.
    git(p, &["checkout", "-q", "main"]);
    git(p, &["checkout", "-q", "-b", "task-local/cas-test1"]);
    commit_file_at(p, "scoped.rs", "// scoped\n", "2026-08-04T12:00:00Z");
    let receipt = head_sha(p);
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "task-local/cas-test1",
            "-m",
            "merge",
        ],
    );
    git(p, &["checkout", "-q", "factory/worker"]);

    let task = worker_task("worker");
    assert_eq!(
        close_measured_factory_branch(p, &task, "worker"),
        "factory/worker",
        "the fixture must measure the lane, not a cas-73b8 per-task branch"
    );
    let mut req = base_req(&task.id);
    req.commit_receipt = Some(receipt.clone());
    let window = window_at(1_000_000_000, "latest task lease claim/transfer");

    let out = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        p,
        TaskCommitAttribution {
            receipt: Some(&receipt),
            window: Some(&window),
        },
    );
    assert!(
        matches!(out, MergeStateGateOutcome::ProceedWithNote(_)),
        "receipt merged into parent before close must clear the guard, got {out:?}"
    );
}

/// cas-73b8: a worker whose factory branch was frozen committed this task
/// on `factory/<assignee>-<task-id>`. The close gate measures that branch
/// itself, and once it is merged into the parent the guard proceeds with
/// nothing stranded, even though the lane carries another task's commit.
#[test]
fn merged_per_task_branch_is_measured_and_proceeds_cas_73b8() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    commit_file_at(p, "unrelated.rs", "// other task\n", "2020-03-01T00:00:00Z");
    git(p, &["checkout", "-q", "main"]);
    git(p, &["checkout", "-q", "-b", "factory/worker-cas-test1"]);
    commit_file_at(p, "scoped.rs", "// scoped\n", "2026-08-04T12:00:00Z");
    let receipt = head_sha(p);
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "factory/worker-cas-test1",
            "-m",
            "merge",
        ],
    );
    git(p, &["checkout", "-q", "factory/worker"]);

    let task = worker_task("worker");
    assert_eq!(
        close_measured_factory_branch(p, &task, "worker"),
        "factory/worker-cas-test1"
    );
    let mut req = base_req(&task.id);
    req.commit_receipt = Some(receipt.clone());
    let window = window_at(1_000_000_000, "latest task lease claim/transfer");

    let out = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        p,
        TaskCommitAttribution {
            receipt: Some(&receipt),
            window: Some(&window),
        },
    );
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed),
        "a merged per-task branch strands nothing, got {out:?}"
    );
}

/// GH #62 symptom 3: an epic-less, zero-commit task inherited the lane's
/// 34 unrelated commits. No commit is attributable to this task's work
/// cycle, so the guard must not fire.
#[test]
fn zero_task_attributable_commits_proceeds_despite_lane_residue() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    commit_file_at(p, "other-1.rs", "// 1\n", "2020-01-01T00:00:00Z");
    commit_file_at(p, "other-2.rs", "// 2\n", "2020-01-02T00:00:00Z");

    let task = worker_task("worker");
    let req = base_req(&task.id);
    // Work cycle started long after those commits were made.
    let window = window_at(1_700_000_000, "latest task lease claim/transfer");

    let out = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        p,
        TaskCommitAttribution {
            receipt: None,
            window: Some(&window),
        },
    );
    match out {
        MergeStateGateOutcome::ProceedWithNote(note) => {
            assert!(
                note.contains("2 commit"),
                "residue must be logged, not fatal: {note}"
            );
        }
        other => {
            panic!("zero task-attributable commits must not trip the guard, got {other:?}")
        }
    }
}

/// GH #1028: an override cannot silently discard a pre-task delivery as
/// lane residue. A receipt identifies the historical tip for the normal
/// merge gate, and after integration it supplies the QA path attribution.
#[test]
fn supervisor_override_requires_receipt_for_pre_task_delivery_gh_1028() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    commit_file_at(p, "delivery.rs", "// delivered\n", "2020-01-01T00:00:00Z");
    let receipt = head_sha(p);
    let task = worker_task("worker");
    let mut req = base_req(&task.id);
    req.supervisor_override = Some(true);
    req.reason = Some("adopt historical delivery".into());
    let mut window = window_at(1_700_000_000, "latest task lease claim/transfer");
    window.supervisor_override_reason = req.reason.clone();
    window.identity = task_commit_identity(&task, None);

    let close_gate = |request: &TaskCloseRequest, window: &TaskCommitReceiptWindow| {
        run_factory_branch_merge_gate_with_attribution(
            &task,
            request,
            "main",
            p,
            TaskCommitAttribution {
                receipt: request.commit_receipt.as_deref(),
                window: Some(window),
            },
        )
    };
    match close_gate(&req, &window) {
        MergeStateGateOutcome::Reject(message) => {
            assert!(message.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{message}");
            assert!(message.contains("commit_receipt"), "{message}");
        }
        other => panic!("historical delivery closed without receipt: {other:?}"),
    }

    let mut test_first_task = task.clone();
    test_first_task.execution_note = Some("test-first".into());
    match run_factory_branch_merge_gate_with_attribution(
        &test_first_task,
        &req,
        "main",
        p,
        TaskCommitAttribution {
            receipt: None,
            window: Some(&window),
        },
    ) {
        MergeStateGateOutcome::Reject(message) => {
            assert!(message.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{message}");
            assert!(message.contains("commit_receipt"), "{message}");
        }
        other => panic!("test-first historical delivery closed without receipt: {other:?}"),
    }

    req.commit_receipt = Some(receipt.clone());
    window.identity.known_commits.push(receipt.clone());
    match close_gate(&req, &window) {
        MergeStateGateOutcome::Reject(message) => {
            assert!(message.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{message}");
        }
        other => panic!("unmerged historical receipt closed: {other:?}"),
    }

    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker", "-m", "merge delivery"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    assert!(matches!(close_gate(&req, &window), MergeStateGateOutcome::Proceed));
    assert!(
        task_attribution::paths(p, "main", &window, Some(&receipt))
            .is_some_and(|paths| paths.iter().any(|path| path == "delivery.rs")),
        "QA must inspect the historical delivery path after merge"
    );
}

/// The scoping must not become a bypass: commits made inside the task's
/// own work cycle and left unmerged still reject, and the count reported
/// is the task-attributable one (not the whole lane).
#[test]
fn task_attributable_unmerged_commits_still_reject() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    commit_file_at(p, "other-1.rs", "// 1\n", "2020-01-01T00:00:00Z");
    commit_file_at(p, "mine.rs", "// mine\n", "2026-08-04T12:00:00Z");

    let task = worker_task("worker");
    let req = base_req(&task.id);
    let window = window_at(1_700_000_000, "latest task lease claim/transfer");

    let out = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        p,
        TaskCommitAttribution {
            receipt: None,
            window: Some(&window),
        },
    );
    match out {
        MergeStateGateOutcome::Reject(msg) => {
            assert!(msg.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "missing header: {msg}");
            assert!(
                msg.contains("1 commit(s) from this task"),
                "rejection must count only task-attributable commits: {msg}"
            );
        }
        other => panic!("unmerged task-own commits must still reject, got {other:?}"),
    }
}

fn commit_file_with_message_at(dir: &std::path::Path, name: &str, message: &str, date: &str) {
    std::fs::write(dir.join(name), format!("// {name}\n")).unwrap();
    git_at(dir, &["add", name], date);
    git_at(dir, &["commit", "-q", "-m", message], date);
}

/// cas-2664: after cas-b412 merged, its worker started cas-f0a6 on the
/// same lane. Closing cas-b412 then counted cas-f0a6's commits as its own
/// stranded delivery. A commit naming another task is that task's work;
/// an unlabelled commit inside the window still counts (fail closed).
#[test]
fn next_task_commits_on_the_same_lane_are_not_attributed_cas_2664() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    commit_file_with_message_at(p, "gate.rs", "fix(close): gate (cas-test1)", "2026-08-04T12:00:00Z");
    let anchor = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker", "-m", "merge cas-test1"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    commit_file_with_message_at(p, "snap.rs", "fix(close): snapshot gate (cas-f0a6)", "2026-08-04T13:00:00Z");
    commit_file_with_message_at(p, "more.rs", "test(close): cover it (cas-f0a6)", "2026-08-04T13:05:00Z");

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor);
    let req = base_req(&task.id);
    let mut window = window_at(1_700_000_000, "task work cycle");
    window.identity = task_commit_identity(&task, None);
    assert_eq!(
        count_task_attributable_unmerged_commits(p, "factory/worker", "main", &window, None),
        Some(0)
    );
    // Also with a supervisor override and no receipt: the merged anchor
    // identifies the delivery, so the remainder is not pre-task work.
    window.supervisor_override_reason = Some("supervisor close of merged delivery".into());
    match run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        p,
        TaskCommitAttribution {
            receipt: None,
            window: Some(&window),
        },
    ) {
        MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_) => {}
        other => panic!("the next task's commits must not block this close, got {other:?}"),
    }

    // An unlabelled commit inside the window is still attributed.
    commit_file_with_message_at(p, "anon.rs", "wip", "2026-08-04T13:10:00Z");
    window.supervisor_override_reason = None;
    assert_eq!(
        count_task_attributable_unmerged_commits(p, "factory/worker", "main", &window, None),
        Some(1)
    );
}

/// cas-2664 (7), the cas-ef5e shape: lane commit → merge of the epic tip
/// into the lane (as the supervisor asked, to resolve overlap) → lane
/// commit. The merged-in epic content is other tasks' delivery; only the
/// lane's own commits are attributed, for paths, base and diff stat.
#[test]
fn target_merged_into_lane_is_not_attributed_to_the_task_cas_2664() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    commit_file_with_message_at(p, "own-a.rs", "feat: first half (cas-test1)", "2026-08-04T12:00:00Z");
    git(p, &["checkout", "-q", "main"]);
    // Other tasks' deliveries land on the epic (target) meanwhile; one
    // names no task at all.
    commit_file_with_message_at(p, "epic-gate.rs", "fix(close): gate (cas-b412)", "2026-08-04T12:10:00Z");
    commit_file_with_message_at(p, "epic-hook.rs", "hook policy", "2026-08-04T12:20:00Z");
    git(p, &["checkout", "-q", "factory/worker"]);
    git_at(
        p,
        &["merge", "-q", "--no-ff", "main", "-m", "Merge epic tip into factory/worker"],
        "2026-08-04T12:30:00Z",
    );
    commit_file_with_message_at(p, "own-b.rs", "feat: second half (cas-test1)", "2026-08-04T12:40:00Z");

    let task = worker_task("worker");
    let mut window = window_at(0, "task work cycle");
    window.identity = task_commit_identity(&task, None);
    let paths = task_attribution::paths(p, "main", &window, None).expect("attribution");
    assert_eq!(paths, vec!["own-a.rs".to_string(), "own-b.rs".to_string()]);
    let stat = task_attribution::diff_stat(p, "main", &window, None).expect("diff stat");
    assert!(!stat.stat.contains("epic-"), "{}", stat.stat);
    assert!(stat.stat.contains("own-a.rs") && stat.stat.contains("own-b.rs"), "{}", stat.stat);

    // A merge of a branch that is NOT on the target is still attributed.
    git(p, &["checkout", "-q", "-b", "side", "main"]);
    commit_file_with_message_at(p, "side.rs", "side work", "2026-08-04T12:50:00Z");
    git(p, &["checkout", "-q", "factory/worker"]);
    git_at(p, &["merge", "-q", "--no-ff", "side", "-m", "merge side"], "2026-08-04T12:55:00Z");
    let paths = task_attribution::paths(p, "main", &window, None).expect("attribution");
    assert!(paths.contains(&"side.rs".to_string()), "{paths:?}");
    assert!(!paths.iter().any(|path| path.starts_with("epic-")), "{paths:?}");
}

#[test]
fn message_claims_other_task_matches_only_foreign_task_ids_cas_2664() {
    assert!(message_claims_other_task("fix (cas-f0a6)", Some("cas-b412")));
    assert!(!message_claims_other_task("fix (cas-b412)", Some("cas-b412")));
    assert!(!message_claims_other_task("fix cas-b412 per cas-f2eb", Some("cas-b412")));
    assert!(!message_claims_other_task("touch cas-cli and cas-src", Some("cas-b412")));
    assert!(!message_claims_other_task("wip", Some("cas-b412")));
    assert!(message_claims_other_task("CAS-F0A6: thing", Some("cas-b412")));
}

/// cas-08f9: a parked delivery bounced for a merge conflict. The worker
/// rebased (new commit ids, committed before the restart), then ran the
/// merge-recovery `task start`, which moved the lease window past those
/// commits and retired the old anchor. The rebased commits name the task,
/// so they are still this task's unmerged delivery: MERGE REQUIRED, not a
/// silent pass that later reads as "merged without a delivery".
#[test]
fn merge_recovery_rebase_before_restart_is_still_this_tasks_delivery_cas_08f9() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    // Someone else's residue on the reused lane.
    commit_file_at(p, "other-1.rs", "// 1\n", "2020-01-01T00:00:00Z");
    // The rebased delivery: made before the restart, message names the task.
    commit_file_with_message_at(
        p,
        "fix.rs",
        "hub-web: the fix (cas-test1)",
        "2026-08-04T12:00:00Z",
    );
    commit_file_with_message_at(
        p,
        "dist.js",
        "hub-web: rebuild dist for cas-test1",
        "2026-08-04T12:00:05Z",
    );

    let mut task = worker_task("worker");
    // The pre-rebase anchor survives only as history, under an id the
    // rebase replaced.
    task.deliverables.historical_factory_branch_anchors =
        vec!["0123456789abcdef0123456789abcdef01234567".to_string()];
    let req = base_req(&task.id);
    // The restart's lease claim is later than the rebase.
    let mut window = window_at(1_800_000_000, "latest task lease claim/transfer");
    window.identity = task_commit_identity(&task, None);

    let out = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        p,
        TaskCommitAttribution {
            receipt: None,
            window: Some(&window),
        },
    );
    match out {
        MergeStateGateOutcome::Reject(msg) => {
            assert!(msg.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "missing header: {msg}");
            assert!(
                msg.contains("2 commit(s) from this task"),
                "both rebased commits name the task; the residue does not: {msg}"
            );
        }
        other => {
            panic!("a rebased, unmerged delivery must not clear the guard, got {other:?}")
        }
    }
    assert_eq!(
        count_task_attributable_unmerged_commits(p, "factory/worker", "main", &window, None),
        Some(2)
    );
}

/// cas-08f9 counterpart: a commit that names the task but whose patch is
/// already on the target (it landed as a cherry-pick) is not stranded work.
#[test]
fn task_named_commit_already_on_target_as_an_equivalent_patch_is_not_attributed_cas_08f9() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    commit_file_with_message_at(
        p,
        "fix.rs",
        "hub-web: the fix (cas-test1)",
        "2026-08-04T12:00:00Z",
    );
    let delivered = head_sha(p);
    git(p, &["checkout", "-q", "main"]);
    git_at(p, &["cherry-pick", &delivered], "2026-08-04T13:00:00Z");
    git(p, &["checkout", "-q", "factory/worker"]);

    let task = worker_task("worker");
    let mut window = window_at(1_800_000_000, "latest task lease claim/transfer");
    window.identity = task_commit_identity(&task, None);
    assert_eq!(
        count_task_attributable_unmerged_commits(p, "factory/worker", "main", &window, None),
        Some(0)
    );
    // A message naming another task (a longer id) is never attributed.
    commit_file_with_message_at(
        p,
        "other.rs",
        "fix: unrelated (cas-test10)",
        "2026-08-04T14:00:00Z",
    );
    assert_eq!(
        count_task_attributable_unmerged_commits(p, "factory/worker", "main", &window, None),
        Some(0)
    );
}

/// cas-08f9: the QA backstop's "cannot tell which commit" refusal never
/// claims a merge when the branch tip is not on the target.

/// GH #849: `request_changes` deliberately clears the active parked
/// anchor before the worker starts a fresh lease.  The declined delivery
/// is still this task's work, however; it must not become anonymous lane
/// residue merely because its commit predates the new lease.  This is the
/// pure gate shape from the production report (the factory tip is
/// unmerged on the target, regardless of whether an external PR is open).
#[test]
fn request_changes_fresh_cycle_still_rejects_prior_unmerged_delivery_gh_849() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    commit_file_at(
        p,
        "declined.rs",
        "// declined delivery remains unmerged\n",
        "2026-08-17T21:00:00Z",
    );

    let cas_root = tempfile::tempdir().unwrap();
    let task_store = cas_store::SqliteTaskStore::open(cas_root.path()).unwrap();
    cas_store::TaskStore::init(&task_store).unwrap();
    let mut parked = worker_task("worker");
    parked.status = TaskStatus::AwaitingMerge;
    parked.deliverables.factory_branch_anchor = Some(head_sha(p));
    parked.deliverables.parked_branch = Some("factory/worker".to_string());
    cas_store::TaskStore::add(&task_store, &parked).unwrap();
    cas_store::request_changes_for_parked_delivery(
        cas_root.path(),
        &parked.id,
        "supervisor",
        "The delivery needs correction before re-delivery.",
    )
    .unwrap();

    // Model the real worker start after the supervisor's request_changes:
    // the active anchor is gone, but this remains the same task and the
    // existing delivery commit is still on its factory branch.
    let mut task = cas_store::TaskStore::get(&task_store, &parked.id).unwrap();
    assert!(task.deliverables.factory_branch_anchor.is_none());
    assert_eq!(
        task.deliverables
            .historical_factory_branch_anchors
            .as_slice(),
        [parked.deliverables.factory_branch_anchor.clone().unwrap()]
    );
    task.status = TaskStatus::InProgress;
    cas_store::TaskStore::update(&task_store, &task).unwrap();
    task = cas_store::TaskStore::get(&task_store, &parked.id).unwrap();

    let req = base_req(&task.id);
    // `request_changes` clears the active anchor and `task start` moves
    // the attribution window past this already-produced commit.  The
    // current implementation therefore reproduces the production false
    // Proceed unless this commit remains durable task identity.
    let mut window = window_at(1_800_000_000, "latest task lease claim/transfer");
    window.identity = task_commit_identity(&task, None);
    let out = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        p,
        TaskCommitAttribution {
            receipt: None,
            window: Some(&window),
        },
    );
    assert!(
        matches!(out, MergeStateGateOutcome::Reject(_)),
        "a declined delivery still unmerged after request_changes/start must reject close, got {out:?}"
    );

    // The historical identity is not an approval shortcut: once the
    // target actually contains the delivery, the same fresh-cycle task
    // may proceed through the ordinary proof/review gates.
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "factory/worker",
            "-m",
            "merge declined delivery after fresh proof",
        ],
    );
    git(p, &["checkout", "-q", "factory/worker"]);
    assert!(
        matches!(
            run_factory_branch_merge_gate_with_attribution(
                &task,
                &req,
                "main",
                p,
                TaskCommitAttribution {
                    receipt: None,
                    window: Some(&window),
                },
            ),
            MergeStateGateOutcome::Proceed
        ),
        "after the target merge, the fresh-cycle task must pass the merge gate"
    );
}

/// A receipt that does not validate (here: not reachable from the parent)
/// must NOT clear the guard.
#[test]
fn invalid_receipt_does_not_clear_the_guard() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    commit_file_at(p, "mine.rs", "// mine\n", "2026-08-04T12:00:00Z");
    let receipt = head_sha(p); // on the lane, never merged to main

    let task = worker_task("worker");
    let mut req = base_req(&task.id);
    req.commit_receipt = Some(receipt.clone());
    let window = window_at(1_000_000_000, "latest task lease claim/transfer");

    let out = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        p,
        TaskCommitAttribution {
            receipt: Some(&receipt),
            window: Some(&window),
        },
    );
    match out {
        MergeStateGateOutcome::Reject(msg) => {
            assert!(
                msg.contains("commit_receipt"),
                "rejection should explain why the supplied receipt was not accepted: {msg}"
            );
        }
        other => panic!("unmerged receipt must not clear the guard, got {other:?}"),
    }
}

/// GH #473: a worker can be restarted after committing but before close.
/// The new lease timestamp is then after the real delivery commit, so a
/// timestamp-only attribution window must not mistake that commit for
/// somebody else's lane residue and accept an unmerged close.
#[test]
fn restarted_task_with_known_unmerged_delivery_receipt_still_requires_merge_gh_473() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    commit_file_at(
        p,
        "delivery.rs",
        "// delivered but unmerged\n",
        "2026-08-17T21:00:00Z",
    );
    let receipt = head_sha(p);

    let task = worker_task("worker");
    let mut req = base_req(&task.id);
    req.commit_receipt = Some(receipt.clone());
    let mut window = window_at(1_800_000_000, "restart claim after delivery commit");
    window.identity.known_commits.push(receipt.clone());

    let out = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        p,
        TaskCommitAttribution {
            receipt: Some(&receipt),
            window: Some(&window),
        },
    );
    match out {
        MergeStateGateOutcome::Reject(message) => {
            assert!(message.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{message}");
            assert!(message.contains(&receipt), "{message}");
        }
        other => panic!(
            "an unmerged known delivery must not become zero-attributable after restart, got {other:?}"
        ),
    }
}

#[test]
fn attributable_count_is_none_when_git_state_is_unknowable() {
    let dir = tempfile::tempdir().unwrap();
    let window = window_at(1_700_000_000, "test");
    assert!(
        count_task_attributable_unmerged_commits(
            dir.path(),
            "factory/x",
            "main",
            &window,
            None,
        )
        .is_none(),
        "non-git dir must be Unknown (fall back to whole-branch count), not Some(0)"
    );
}

// --- cas-fdc9 (GH #66 / #56): target-ref resolution ---------------------
//
// #66: the guard measured "N commits not on staging" against the LOCAL
// staging ref, which a factory worktree never advances. A worker was told
// 9 commits were unmerged when exactly one was — and the printed
// remediation said to `git fetch`, which updates `origin/staging` and
// never moves the local branch the guard was reading. The advice could
// not fix the measurement, so workers chased merges that had landed.
//
// #56: a receipt naming a commit that does not exist in the repository
// the close is bound to was accepted as evidence.

/// Build a repo with an `origin` remote so the guard can see both a local
/// and a remote-tracking ref for `main`. Returns (worktree, origin).
fn init_repo_with_origin(worker: &str) -> (TempDir, TempDir) {
    let origin = tempfile::tempdir().unwrap();
    git(origin.path(), &["init", "-q", "--bare", "-b", "main"]);
    let dir = init_factory_repo(worker);
    git(
        dir.path(),
        &["remote", "add", "origin", origin.path().to_str().unwrap()],
    );
    git(dir.path(), &["push", "-q", "origin", "main"]);
    git(dir.path(), &["fetch", "-q", "origin"]);
    (dir, origin)
}

/// Advance `origin/main` beyond the local `main` ref, optionally merging
/// the worker's branch into it. The local `main` ref is deliberately left
/// where it was — that staleness is the whole bug.
fn advance_origin_main(
    dir: &std::path::Path,
    extra_commits: usize,
    merge_factory: Option<&str>,
) {
    git(dir, &["checkout", "-q", "-b", "origin-work", "main"]);
    for i in 0..extra_commits {
        let name = format!("other_{i}.rs");
        std::fs::write(dir.join(&name), format!("// other {i}\n")).unwrap();
        git(dir, &["add", &name]);
        git(dir, &["commit", "-q", "-m", &format!("feat: other {i}")]);
    }
    if let Some(branch) = merge_factory {
        git(
            dir,
            &["merge", "-q", "--no-ff", branch, "-m", "merge worker"],
        );
    }
    git(dir, &["push", "-q", "origin", "origin-work:main"]);
    git(dir, &["fetch", "-q", "origin"]);
    git(dir, &["checkout", "-q", branch_of_first_factory(dir)]);
}

/// The factory branch created by `init_factory_repo` — resolved back from
/// the repo so the helper above can return to it.
fn branch_of_first_factory(dir: &std::path::Path) -> &'static str {
    let _ = dir;
    "factory/worker"
}

#[test]
fn merged_work_is_zero_ahead_once_origin_is_consulted_even_with_a_stale_local_ref() {
    let (dir, _origin) = init_repo_with_origin("worker");
    let p = dir.path();
    std::fs::write(p.join("mine.rs"), "// mine\n").unwrap();
    git(p, &["add", "mine.rs"]);
    git(p, &["commit", "-q", "-m", "feat: mine"]);
    // Someone else advanced origin/main 8 times and merged this branch.
    advance_origin_main(p, 8, Some("factory/worker"));

    assert!(
        count_unmerged_factory_commits(p, "factory/worker", "main") > 0,
        "precondition: measured against the stale LOCAL ref the work looks unmerged"
    );
    assert_eq!(
        count_unmerged_against_targets(p, "factory/worker", "main"),
        Some(0),
        "work merged into origin/main must read as zero ahead"
    );
}

#[test]
fn reported_count_excludes_commits_already_on_the_remote_target() {
    // The #66 shape: local ref stale by 8 commits, exactly one commit of
    // this branch genuinely unmerged. The old measurement reported the
    // stale-base arithmetic; the fix must report 1.
    let (dir, _origin) = init_repo_with_origin("worker");
    let p = dir.path();
    advance_origin_main(p, 8, None);
    // The worker syncs onto the advanced remote target (fast-forward, so
    // no extra merge commit), then makes exactly one commit of their own.
    // The LOCAL `main` ref still points at the pre-advance tip.
    git(p, &["merge", "-q", "--ff-only", "origin/main"]);
    std::fs::write(p.join("mine.rs"), "// mine\n").unwrap();
    git(p, &["add", "mine.rs"]);
    git(p, &["commit", "-q", "-m", "feat: mine"]);

    let local = count_unmerged_factory_commits(p, "factory/worker", "main");
    assert!(
        local > 1,
        "precondition: the stale local ref inflates the count (got {local})"
    );
    assert_eq!(
        count_unmerged_against_targets(p, "factory/worker", "main"),
        Some(1),
        "only the genuinely unmerged commit may be counted"
    );
}

#[test]
fn target_count_matches_local_when_no_remote_ref_exists() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: a"]);
    assert_eq!(
        count_unmerged_against_targets(p, "factory/worker", "main"),
        Some(1),
        "a local-only epic branch has no origin ref and must measure locally"
    );
}

#[test]
fn target_count_is_unknown_when_git_cannot_answer() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        count_unmerged_against_targets(dir.path(), "factory/worker", "main"),
        None,
        "unknowable git state must stay Unknown, never a manufactured zero"
    );
}

#[test]
fn merge_required_reports_the_remote_aware_count_and_no_fetch_advice() {
    let (dir, _origin) = init_repo_with_origin("worker");
    let p = dir.path();
    advance_origin_main(p, 8, None);
    git(p, &["merge", "-q", "--ff-only", "origin/main"]);
    std::fs::write(p.join("mine.rs"), "// mine\n").unwrap();
    git(p, &["add", "mine.rs"]);
    git(p, &["commit", "-q", "-m", "feat: mine"]);

    let task = worker_task("worker");
    let req = base_req(&task.id);
    match run_factory_branch_merge_gate(&task, &req, "main", p) {
        MergeStateGateOutcome::Reject(msg) => {
            assert!(
                msg.contains("1 commit(s)"),
                "count must be measured against the remote target, not the stale \
                     local ref: {msg}"
            );
            assert!(
                !msg.contains("git fetch --prune` if it was already merged"),
                "must not tell the worker a fetch fixes a stale LOCAL branch ref — \
                     fetch never moves it, and following that advice manufactures \
                     merge requests for work already landed: {msg}"
            );
            assert!(
                msg.contains("origin/main"),
                "the refusal must name the remote ref it measured against: {msg}"
            );
        }
        other => panic!("genuinely unmerged commit must still reject, got {other:?}"),
    }
}


// --- Lower-level coverage on count_unmerged_factory_commits -------------

#[test]
fn count_returns_zero_for_non_git_dir() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        count_unmerged_factory_commits(dir.path(), "factory/x", "main"),
        0,
        "non-git dir must degrade to 0"
    );
}

#[test]
fn count_matches_committed_delta() {
    let dir = init_factory_repo("worker");
    // 3 commits on factory/worker beyond main.
    for (i, name) in ["x.rs", "y.rs", "z.rs"].iter().enumerate() {
        std::fs::write(dir.path().join(name), format!("// {i}\n")).unwrap();
        git(dir.path(), &["add", name]);
        git(
            dir.path(),
            &["commit", "-q", "-m", &format!("feat: {name}")],
        );
    }
    assert_eq!(
        count_unmerged_factory_commits(dir.path(), "factory/worker", "main"),
        3,
        "count must equal commits on factory/worker beyond main"
    );
}

// --- cas-cf64 (P3): option-injection hardening --------------------------

#[test]
fn is_safe_git_refname_rejects_leading_dash_and_empty() {
    assert!(!is_safe_git_refname("-oProxyCommand=evil"));
    assert!(!is_safe_git_refname("--upload-pack=evil"));
    assert!(!is_safe_git_refname("-"));
    assert!(!is_safe_git_refname(""));
    assert!(is_safe_git_refname("factory/worker"));
    assert!(is_safe_git_refname("epic/some-slug"));
    assert!(is_safe_git_refname("main"));
}

#[test]
fn count_unmerged_factory_commits_fails_closed_on_unsafe_refname() {
    let dir = init_factory_repo("worker");
    // A leading-dash "branch name" must never reach the git shell-out —
    // fails CLOSED (u32::MAX, forcing Reject upstream), the opposite of
    // this function's normal graceful-degrade-to-0 posture, because an
    // invalid ref here signals corrupted data or an injection attempt,
    // not an ordinary unresolvable ref.
    assert_eq!(
        count_unmerged_factory_commits(dir.path(), "-oProxyCommand=evil", "main"),
        u32::MAX,
        "unsafe factory_branch must fail closed, not silently degrade to 0"
    );
    assert_eq!(
        count_unmerged_factory_commits(dir.path(), "factory/worker", "-oProxyCommand=evil"),
        u32::MAX,
        "unsafe parent_branch must fail closed, not silently degrade to 0"
    );
}

#[test]
fn merge_gate_rejects_unsafe_assignee_or_parent_branch_with_clear_message() {
    let dir = init_factory_repo("worker");
    std::fs::write(dir.path().join("a.rs"), "// a\n").unwrap();
    git(dir.path(), &["add", "a.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "feat: a"]);

    // Unsafe parent_branch (as would be produced by a corrupted epic
    // `branch` field or a malformed API call).
    let task = worker_task("worker");
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "-oProxyCommand=evil", dir.path());
    match out {
        MergeStateGateOutcome::Reject(msg) => {
            assert!(
                msg.contains("INVALID BRANCH NAME"),
                "must give a clear, actionable error, not a confusing \
                     huge-stranded-count message: {msg}"
            );
        }
        other => panic!("unsafe parent_branch must Reject, got {other:?}"),
    }

    // Unsafe assignee.
    let mut task = worker_task("-oProxyCommand=evil");
    task.assignee = Some("-oProxyCommand=evil".to_string());
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", dir.path());
    match out {
        MergeStateGateOutcome::Reject(ref msg) if msg.contains("INVALID BRANCH NAME") => {}
        other => panic!("unsafe assignee must Reject with a clear message, got {other:?}"),
    }
}

// --- cas-4b3f (AC b): anchor to the task's own commits, not HEAD -------

/// Reproduces BUG-close-guard-branch-head-not-task-commits.md exactly:
/// worker commits task A's work, the gate rejects (first attempt) and
/// the caller snapshots the branch tip as `factory_branch_anchor`, the
/// supervisor merges that tip into `main` via `--no-ff`, and THEN the
/// worker starts task B serially on the *same* `factory/worker` branch
/// before task A's close is retried. Without the anchor fix, task A's
/// retry recomputes against the CURRENT branch HEAD (which now carries
/// task B's unrelated, still-unmerged commit) and false-rejects even
/// though task A's own commits are demonstrably in `main`.
#[test]
fn serial_second_task_on_same_branch_does_not_restrand_first_tasks_close() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    // Task A's commit.
    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task A"]);
    let task_a_tip = String::from_utf8(
        crate::bounded_process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(p)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();

    // Supervisor merges factory/worker (task A's tip) into main.
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker"]);
    git(p, &["checkout", "-q", "factory/worker"]);

    // Worker starts task B serially on the SAME branch before task A's
    // close is retried.
    std::fs::write(p.join("b.rs"), "// b (task B, unrelated)\n").unwrap();
    git(p, &["add", "b.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task B (unmerged)"]);

    // Sanity: without an anchor, the raw branch-name check DOES
    // (wrongly) see task B's commit as stranding the branch — this
    // pins the bug's precondition so the test can't silently pass
    // for the wrong reason.
    assert_eq!(
        count_unmerged_factory_commits(p, "factory/worker", "main"),
        1,
        "precondition: branch HEAD carries exactly task B's 1 unmerged commit"
    );

    // Task A's close, anchored to the tip captured at its first
    // rejection (simulating what `park_task_awaiting_merge` recorded).
    // Status must be AwaitingMerge too — cas-cf64 only trusts the
    // anchor in that status, matching what park_task_awaiting_merge
    // actually persists (both fields together, in the same update).
    let mut task_a = worker_task("worker");
    task_a.status = TaskStatus::AwaitingMerge;
    task_a.deliverables.factory_branch_anchor = Some(task_a_tip);
    let req = base_req(&task_a.id);
    let out = run_factory_branch_merge_gate(&task_a, &req, "main", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed),
        "task A's close must succeed once its OWN commits are merged, \
             regardless of task B's later unmerged work on the same branch, \
             got {out:?}"
    );
}

/// cas-fe81: sequential batch merges may edit adjacent context in one
/// file without removing any earlier lane's added hunk. Every lane must
/// remain provably delivered after the last merge.
#[test]
fn adjacent_same_file_batch_lanes_preserve_each_delivery_hunk_cas_fe81() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(p.join("shared.rs"), "alpha\nbeta\ngamma\n").unwrap();
    git(p, &["add", "shared.rs"]);
    git(p, &["commit", "-q", "-m", "chore: seed shared file"]);
    git(p, &["branch", "-f", "main", "HEAD"]);
    let base = rev_parse_local(p, "main");

    std::fs::write(p.join("shared.rs"), "alpha\nworker\nbeta\ngamma\n").unwrap();
    git(p, &["add", "shared.rs"]);
    git(p, &["commit", "-q", "-m", "feat: worker lane"]);
    let worker = rev_parse_local(p, "HEAD");

    git(p, &["checkout", "-q", "-b", "factory/second", &base]);
    std::fs::write(p.join("shared.rs"), "alpha\nbeta\nsecond\ngamma\n").unwrap();
    git(p, &["add", "shared.rs"]);
    git(p, &["commit", "-q", "-m", "feat: second lane"]);
    let second = rev_parse_local(p, "HEAD");

    git(p, &["checkout", "-q", "-b", "factory/third", &base]);
    std::fs::write(p.join("shared.rs"), "alpha\nbeta\ngamma\nthird\n").unwrap();
    git(p, &["add", "shared.rs"]);
    git(p, &["commit", "-q", "-m", "feat: third lane"]);
    let third = rev_parse_local(p, "HEAD");

    git(p, &["checkout", "-q", "main"]);
    for lane in ["factory/worker", "factory/second", "factory/third"] {
        git(p, &["merge", "-q", "--no-ff", lane]);
    }

    for delivery in [&worker, &second, &third] {
        assert_eq!(
            delivery_content_presence_on_target(p, delivery, "main"),
            DeliveryContentPresence::Present {
                paths: vec!["shared.rs".to_string()]
            },
            "adjacent sibling context must not erase delivery proof for {delivery}"
        );
    }
}

/// cas-aaf18: a merged worker delivery remains valid close evidence after
/// an administrative `request_changes` starts a fresh lease epoch, even
/// when adjacent sibling-lane changes defeat the normal context-sensitive
/// reverse-patch proof. This composes the GH #82 receipt-window exception
/// with cas-fe81's zero-context hunk-survival proof.
#[test]
fn administrative_restart_accepts_worker_receipt_after_adjacent_batch_merge_cas_aaf18() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(p.join("shared.rs"), "alpha\nbeta\ngamma\n").unwrap();
    git(p, &["add", "shared.rs"]);
    git(p, &["commit", "-q", "-m", "chore: seed shared file"]);
    git(p, &["branch", "-f", "main", "HEAD"]);
    let base = rev_parse_local(p, "main");

    // Worker delivery A, subsequently parked and batch-merged by the
    // supervisor before an administrative request_changes reopens it.
    std::fs::write(p.join("shared.rs"), "alpha\nworker\nbeta\ngamma\n").unwrap();
    git(p, &["add", "shared.rs"]);
    git(
        p,
        &["commit", "-q", "-m", "feat(cas-test1): worker delivery"],
    );
    let receipt = rev_parse_local(p, "HEAD");

    // A sibling lane changes adjacent context in the same file, which
    // makes the old reverse-patch-only proof fail while A's hunk survives.
    git(p, &["checkout", "-q", "-b", "factory/sibling", &base]);
    std::fs::write(p.join("shared.rs"), "alpha\nbeta\nsibling\ngamma\n").unwrap();
    git(p, &["add", "shared.rs"]);
    git(p, &["commit", "-q", "-m", "feat: sibling lane"]);

    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker"]);
    git(p, &["merge", "-q", "--no-ff", "factory/sibling"]);

    // `request_changes` reopens the parked task and the next worker start
    // moves the receipt window after A. The task itself predates A, and A
    // is task-attributable, so the administrative reset must not disown
    // the real merged receipt.
    let window = TaskCommitReceiptWindow {
        supervisor_override_reason: None,
        not_before: chrono::Utc::now() + chrono::Duration::hours(1),
        basis: "latest task lease claim/transfer after administrative request_changes",
        task_floor: chrono::Utc::now() - chrono::Duration::hours(1),
        identity: TaskCommitIdentity {
            superseded_commits: Vec::new(),
            approved_merge_parents: Vec::new(),
            start_base: None,
            task_id: Some("cas-test1".to_string()),
            known_commits: vec![receipt.clone()],
        },
    };
    let note = validate_task_commit_receipt(p, &receipt, "main", &window)
        .expect("worker receipt must close after administrative restart and adjacent merge");
    assert!(note.contains("earlier work cycle of this task"), "{note}");
    assert!(note.contains(&receipt), "{note}");
}

/// cas-0c19: a task may evolve its own delivery in a second commit after
/// the first close attempt records the first commit as the parked anchor.
/// Once the whole branch tip is merged, the close gate must prove that
/// final tip, rather than misclassifying the older implementation's
/// replaced hunks as delivery content dropped by integration.
#[test]
fn same_task_descendant_tip_merged_with_evolved_hunks_proceeds_cas_0c19() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    std::fs::write(p.join("review.rs"), "pub fn delivery() { legacy(); }\n").unwrap();
    git(p, &["add", "review.rs"]);
    git(p, &["commit", "-q", "-m", "feat(cas-0c19): add delivery"]);
    let first_attempt_anchor = rev_parse_local(p, "HEAD");

    // The same task corrects its own implementation before the branch is
    // merged. This replaces the exact hunk from the parked first attempt.
    std::fs::write(p.join("review.rs"), "pub fn delivery() { evolved(); }\n").unwrap();
    git(p, &["add", "review.rs"]);
    git(p, &["commit", "-q", "-m", "fix(cas-0c19): evolve delivery"]);
    let merged_branch_tip = rev_parse_local(p, "HEAD");

    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker"]);

    assert!(git_commit_is_ancestor(p, &first_attempt_anchor, "main"));
    assert!(git_commit_is_ancestor(p, &merged_branch_tip, "main"));
    assert_eq!(
        delivery_content_presence_on_target(p, &first_attempt_anchor, "main"),
        DeliveryContentPresence::Superseded {
            paths: vec!["review.rs".to_string()],
            commits: vec![merged_branch_tip.clone()],
        },
        "precondition: the old anchor's exact hunk was intentionally replaced"
    );
    assert_eq!(
        delivery_content_presence_on_target(p, &merged_branch_tip, "main"),
        DeliveryContentPresence::Present {
            paths: vec!["review.rs".to_string()]
        },
        "precondition: the merged branch tip's final effect is present"
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(first_attempt_anchor);
    let req = base_req(&task.id);
    assert!(
        matches!(
            run_factory_branch_merge_gate(&task, &req, "main", p),
            MergeStateGateOutcome::Proceed
        ),
        "same-task descendant tip merged intact must close rather than claim content loss"
    );
}

/// GH #846: after a supervisor merges a delivery, the worker's local
/// factory ref may be advanced to that supervisor merge commit before the
/// worker retries close. The recorded content commit remains the durable
/// receipt, but the live ref is now a merge whose first-parent history
/// does not contain the delivery commit. The close gate must honor that
/// receipt rather than treating the moved ref as an unprovable delivery.
#[test]
fn recorded_delivery_survives_worker_ref_advanced_to_supervisor_merge_gh_846() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    std::fs::write(p.join("delivered.rs"), "// recorded delivery\n").unwrap();
    git(p, &["add", "delivered.rs"]);
    git(
        p,
        &["commit", "-q", "-m", "feat(cas-test1): recorded delivery"],
    );
    let delivery = rev_parse_local(p, "HEAD");

    // The supervisor merges the worker delivery into the target. The
    // worker's task receipt still names the non-merge content commit.
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "factory/worker",
            "-m",
            "merge recorded worker delivery",
        ],
    );
    let supervisor_merge = rev_parse_local(p, "HEAD");
    assert!(git_commit_is_ancestor(p, &delivery, "main"));

    // Reproduce the mutable worker ref moving to the supervisor's merge
    // tip. `update-ref` is used while `main` is checked out, avoiding a
    // worktree checkout that would alter the fixture's target branch.
    git(
        p,
        &["update-ref", "refs/heads/factory/worker", &supervisor_merge],
    );
    assert_eq!(rev_parse_local(p, "factory/worker"), supervisor_merge);

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(delivery.clone());
    let req = TaskCloseRequest {
        no_delivery: None,
        commit_receipt: Some(delivery.clone()),
        ..base_req(&task.id)
    };
    let window = window_at(0, "recorded delivery receipt");
    let out = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        p,
        TaskCommitAttribution {
            receipt: req.commit_receipt.as_deref(),
            window: Some(&window),
        },
    );
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed),
        "a recorded delivery receipt must survive a worker ref move to the supervisor merge, got {out:?}"
    );
}

/// GH #873: after the supervisor merges the parked factory tip, the lane
/// ref may be fast-forwarded to that merge commit before the worker retries
/// close. The parked anchor remains the task's content boundary even when
/// the live ref is a merge whose first-parent effect is empty.
#[test]
fn parked_delivery_survives_lane_fast_forward_to_supervisor_merge_without_receipt_gh_873() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    for (name, body) in [
        ("first.rs", "// first delivery\n"),
        ("second.rs", "// second delivery\n"),
        ("third.rs", "// third delivery\n"),
    ] {
        std::fs::write(p.join(name), body).unwrap();
        git(p, &["add", name]);
        git(
            p,
            &["commit", "-q", "-m", &format!("feat(cas-test1): {name}")],
        );
    }
    let parked_anchor = rev_parse_local(p, "factory/worker");

    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "factory/worker",
            "-m",
            "merge parked worker delivery",
        ],
    );
    let supervisor_merge = rev_parse_local(p, "main");
    git(
        p,
        &[
            "update-ref",
            "refs/heads/factory/worker",
            &supervisor_merge,
        ],
    );

    assert!(git_commit_is_ancestor(p, &parked_anchor, "main"));
    assert!(git_commit_parent_count(p, &supervisor_merge) >= 2);
    assert_eq!(rev_parse_local(p, "factory/worker"), supervisor_merge);

    let mut advanced = worker_task("worker");
    advanced.status = TaskStatus::AwaitingMerge;
    advanced.deliverables.factory_branch_anchor = Some(parked_anchor.clone());
    assert!(
        CasCore::apply_awaiting_merge_anchor_advance(
            &mut advanced,
            &supervisor_merge,
            chrono::Utc::now(),
            Some(p),
            Some("main"),
        )
        .is_none(),
        "a supervisor merge carrying the parked anchor must not become a new delivery boundary"
    );
    assert_eq!(
        advanced.deliverables.factory_branch_anchor.as_deref(),
        Some(parked_anchor.as_str())
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(parked_anchor.clone());
    let req = base_req(&task.id);
    assert!(
        matches!(
            run_factory_branch_merge_gate(&task, &req, "main", p),
            MergeStateGateOutcome::Proceed
        ),
        "a parked delivery must close from its recorded content commit even when the lane ref is a supervisor merge"
    );

    let req = TaskCloseRequest {
        no_delivery: None,
        commit_receipt: Some(parked_anchor.clone()),
        ..base_req(&task.id)
    };
    let window = window_at(0, "recorded delivery receipt");
    let out = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        p,
        TaskCommitAttribution {
            receipt: req.commit_receipt.as_deref(),
            window: Some(&window),
        },
    );
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed),
        "an original content commit receipt must be accepted when it is an ancestor of the merged target, got {out:?}"
    );

    // cas-189f: content proof can be Unknown for a real target-reachable
    // delivery (here B has no first-parent effect). Its supervisor merge
    // is still a container and must not replace the content boundary B.
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["commit", "-q", "--allow-empty", "-m", "feat(cas-test1): empty delivery boundary"]);
    let unknown_anchor = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker", "-m", "merge unknown-content delivery"]);
    let supervisor_merge = rev_parse_local(p, "main");
    assert!(matches!(
        delivery_content_presence_on_target(p, &unknown_anchor, "main"),
        DeliveryContentPresence::Unknown { .. }
    ));
    let mut advanced = worker_task("worker");
    advanced.status = TaskStatus::AwaitingMerge;
    advanced.deliverables.factory_branch_anchor = Some(unknown_anchor.clone());
    assert!(CasCore::apply_awaiting_merge_anchor_advance(
        &mut advanced, &supervisor_merge, chrono::Utc::now(), Some(p), Some("main"),
    ).is_none(), "a target-reachable merge must retain B even when content proof is Unknown");
    assert_eq!(advanced.deliverables.factory_branch_anchor.as_deref(), Some(unknown_anchor.as_str()));
}

#[test]
fn merged_parked_anchor_does_not_follow_reused_factory_branch() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let base = rev_parse_local(p, "main");
    std::fs::write(p.join("a.rs"), "// task A\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "task A"]);
    let anchor_a = rev_parse_local(p, "factory/worker");
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["reset", "--hard", &base]);
    std::fs::write(p.join("b.rs"), "// unrelated task B\n").unwrap();
    git(p, &["add", "b.rs"]);
    git(p, &["commit", "-q", "-m", "task B"]);
    let tip_b = rev_parse_local(p, "factory/worker");
    assert!(!git_commit_is_ancestor(p, &anchor_a, &tip_b));

    let mut task_a = worker_task("worker");
    task_a.status = TaskStatus::AwaitingMerge;
    task_a.deliverables.factory_branch_anchor = Some(anchor_a.clone());
    assert!(
        CasCore::apply_awaiting_merge_anchor_advance(
            &mut task_a,
            &tip_b,
            chrono::Utc::now(),
            Some(p),
            Some("main"),
        )
        .is_none(),
        "merged task A must not absorb task B's branch tip"
    );
    assert_eq!(
        task_a.deliverables.factory_branch_anchor.as_deref(),
        Some(anchor_a.as_str())
    );
}

#[test]
fn unmerged_parked_task_can_advance_its_own_branch_tip() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(p.join("first.rs"), "// first delivery\n").unwrap();
    git(p, &["add", "first.rs"]);
    git(p, &["commit", "-q", "-m", "first delivery"]);
    let first = rev_parse_local(p, "factory/worker");
    std::fs::write(p.join("second.rs"), "// continuation\n").unwrap();
    git(p, &["add", "second.rs"]);
    git(p, &["commit", "-q", "-m", "same-task continuation"]);
    let second = rev_parse_local(p, "factory/worker");

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(first);
    assert!(
        CasCore::apply_awaiting_merge_anchor_advance(
            &mut task,
            &second,
            chrono::Utc::now(),
            Some(p),
            Some("main"),
        )
        .is_some(),
        "a task must still be able to update its delivery before merge"
    );
    assert_eq!(task.deliverables.factory_branch_anchor, Some(second));
}

fn commit_local(p: &std::path::Path, path: &str, message: &str) -> String {
    std::fs::write(p.join(path), format!("// {message}\n")).unwrap();
    git(p, &["add", path]);
    git(p, &["commit", "-q", "-m", message]);
    rev_parse_local(p, "HEAD")
}

/// cas-ba4a: only this task's own continuation may replace its parked
/// anchor — never a commit naming another task, one made after a sibling
/// task's lease began, or a force-pushed lane that drops the anchor.
#[test]
fn parked_anchor_advance_requires_this_tasks_own_continuation_cas_ba4a() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let base = rev_parse_local(p, "main");
    let parked = commit_local(p, "a.rs", "task A delivery");
    let continuation = commit_local(p, "a2.rs", "fix(cas-a0a0): review follow-up");
    assert!(parked_anchor_advance_is_attributable(
        p,
        &parked,
        &continuation,
        "cas-a0a0",
        None
    ));
    assert!(
        !parked_anchor_advance_is_attributable(p, &parked, &parked, "cas-a0a0", None),
        "the same tip is not an advance"
    );
    assert!(
        !parked_anchor_advance_is_attributable(
            p,
            &parked,
            &continuation,
            "cas-a0a0",
            Some(chrono::Utc::now().timestamp())
        ),
        "a commit made after a sibling task's lease began is that task's"
    );

    let foreign = commit_local(p, "b.rs", "feat(cas-b0b0): next task");
    assert!(!parked_anchor_advance_is_attributable(
        p, &parked, &foreign, "cas-a0a0", None
    ));

    git(p, &["reset", "-q", "--hard", &base]);
    let forced = commit_local(p, "c.rs", "untagged work");
    assert!(
        !parked_anchor_advance_is_attributable(p, &parked, &forced, "cas-a0a0", None),
        "a force-pushed lane no longer carries the parked delivery"
    );
}





/// cas-43d2: a worker that merges its target between RED and GREEN keeps
/// its plain-lane lineage; the target's commits are not its subjects.
#[test]
fn target_merge_between_red_and_green_keeps_own_lane_lineage_cas_43d2() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let red = commit_local(p, "a.rs", "test(cas-a0a0): red");
    git(p, &["checkout", "-q", "main"]);
    commit_local(p, "m.rs", "unrelated target work");
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["merge", "-q", "--no-ff", "-m", "Merge main into factory/worker", "main"]);
    let green = commit_local(p, "b.rs", "fix(cas-a0a0): green");
    let mut task = worker_task("worker");
    task.id = "cas-a0a0".to_string();
    task.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:fixture".into(),
        target_branch: "main".into(),
    });
    let temp = tempfile::tempdir().unwrap();
    let core = CasCore::with_daemon(temp.path().join(".cas"), None, None);
    let store = crate::store::mock::MockTaskStore::with_tasks(vec![task.clone()]);
    assert!(core.tip_is_own_task_lineage(
        &store, &task, p, Some("factory/worker"), &red, Some(&green),
    ));
}


/// cas-43d2: a parked push delivery never advances to a commit origin
/// lacks; once that commit is pushed, the same advance succeeds.
#[test]
fn parked_anchor_never_advances_to_an_unpushed_commit_cas_43d2() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let bare = tempfile::tempdir().unwrap();
    git(bare.path(), &["init", "-q", "--bare"]);
    git(p, &["remote", "add", "origin", bare.path().to_str().unwrap()]);
    let parked_at = commit_local(p, "a.rs", "task A delivery");
    git(p, &["push", "-q", "origin", "main", "factory/worker"]);
    let mut parked = worker_task("worker");
    parked.id = "cas-a0a0".to_string();
    parked.status = TaskStatus::AwaitingMerge;
    parked.deliverables.factory_branch_anchor = Some(parked_at.clone());
    let own = commit_local(p, "a2.rs", "fix(cas-a0a0): review follow-up");
    let temp = tempfile::tempdir().unwrap();
    let core = CasCore::with_daemon(temp.path().join(".cas"), None, None);
    let store = crate::store::mock::MockTaskStore::with_tasks(vec![parked.clone()]);
    let anchor = |store: &crate::store::mock::MockTaskStore| {
        use cas_store::TaskStore;
        store.get(&parked.id).unwrap().deliverables.factory_branch_anchor
    };
    core.advance_awaiting_merge_anchor(&store, &parked, p, "main", Some(&own)).unwrap();
    assert_eq!(anchor(&store), Some(parked_at), "an unpushed commit is not the delivery");
    git(p, &["push", "-q", "origin", "factory/worker"]);
    // cas-16e1: the lane's own origin branch answers before any scan of
    // every remote ref.
    let trace = temp.path().join("git-trace.log");
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("GIT_TRACE", &trace);
    core.advance_awaiting_merge_anchor(&store, &parked, p, "main", Some(&own)).unwrap();
    drop(env);
    assert_eq!(anchor(&store), Some(own), "the pushed continuation advances it");
    let scans = std::fs::read_to_string(&trace).unwrap_or_default().lines()
        .filter(|line| line.contains("for-each-ref") && line.contains("refs/remotes/origin")).count();
    assert_eq!(scans, 0);
}

#[test]
fn parked_delivery_head_uses_the_branch_even_with_a_missing_anchor() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let parked_at = commit_local(p, "a.rs", "task delivery");
    let tip = commit_local(p, "b.rs", "continued delivery");
    let mut task = worker_task("worker");
    task.deliverables.factory_branch_anchor = Some(parked_at);
    assert_eq!(parked_delivery_head(p, &task), Ok(None));
    task.status = TaskStatus::AwaitingMerge;
    assert_eq!(parked_delivery_head(p, &task), Ok(Some(tip.clone())));
    task.deliverables.factory_branch_anchor = Some("d".repeat(40));
    assert_eq!(parked_delivery_head(p, &task), Ok(Some(tip)));
}

/// GH #819: the worker syncs the current target into its factory branch
/// before `worktree_merge`, leaving a merge tip with no first-parent tree
/// effect. The task's earlier first-parent content commits are the
/// delivery proof; the sync merge itself is not.
#[test]
fn merge_tip_uses_task_content_commits_for_delivery_proof_cas_f7c8() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    std::fs::write(p.join("first.rs"), "// first task change\n").unwrap();
    git(p, &["add", "first.rs"]);
    git(
        p,
        &["commit", "-q", "-m", "feat(cas-test1): first delivery"],
    );
    std::fs::write(p.join("second.rs"), "// second task change\n").unwrap();
    git(p, &["add", "second.rs"]);
    git(
        p,
        &["commit", "-q", "-m", "fix(cas-test1): second delivery"],
    );

    // Advance main independently, then reproduce the worker's sync
    // commit with the same tree content. The following merge is real
    // history but has an empty first-parent tree effect.
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("target.rs"), "// current target\n").unwrap();
    git(p, &["add", "target.rs"]);
    git(p, &["commit", "-q", "-m", "advance integration target"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    std::fs::write(p.join("target.rs"), "// current target\n").unwrap();
    git(p, &["add", "target.rs"]);
    git(p, &["commit", "-q", "-m", "sync integration target"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "main",
            "-m",
            "sync current integration target",
        ],
    );
    let merge_tip = rev_parse_local(p, "HEAD");
    assert!(
        git_command(
            p,
            &["diff", "--quiet", &format!("{merge_tip}^1"), &merge_tip],
        )
        .status()
        .expect("git diff")
        .success(),
        "precondition: the target-sync merge tip has no first-parent tree effect"
    );

    // Mirrors worktree_merge: the target branch now contains the worker
    // merge tip, but its first-parent tree effect remains empty.
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "factory/worker",
            "-m",
            "merge worker delivery",
        ],
    );
    assert!(git_commit_is_ancestor(p, &merge_tip, "main"));
    assert!(matches!(delivery_content_presence_on_target(p, &merge_tip, "main"), DeliveryContentPresence::Unknown { .. }));

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(merge_tip);
    let req = base_req(&task.id);
    assert!(
        matches!(
            run_factory_branch_merge_gate(&task, &req, "main", p),
            MergeStateGateOutcome::Proceed
        ),
        "a target-sync merge tip must be proven from task content commits"
    );
}

#[test]
fn reverted_executable_bit_is_dropped_cas_afbc_improvements() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    git(p, &["config", "core.filemode", "false"]);
    git(p, &["checkout", "-q", "main"]);
    let path = "release.sh";
    std::fs::write(p.join(path), "echo release\n").unwrap();
    git(p, &["add", path]);
    git(p, &["update-index", "--chmod=-x", path]);
    git(p, &["commit", "-qm", "seed release script"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["merge", "--ff-only", "main"]);
    git(p, &["update-index", "--chmod=+x", path]);
    git(p, &["commit", "-qm", "cas-test1: make release executable"]);
    let delivery = head_sha(p);
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "--no-ff", "factory/worker", "-m", "merge executable delivery"]);
    assert_eq!(delivery_content_presence_on_target(p, &delivery, "main"),
        DeliveryContentPresence::Present { paths: vec![path.into()] });
    for changed_text in [false, true] {
        if changed_text {
            std::fs::write(p.join(path), "echo later release\n").unwrap();
            git(p, &["add", path]);
        }
        git(p, &["update-index", "--chmod=-x", path]);
        git(p, &["commit", "-qm", "revert executable mode"]);
        assert_eq!(delivery_content_presence_on_target(p, &delivery, "main"),
            DeliveryContentPresence::Dropped { paths: vec![path.into()] });
        git(p, &["update-index", "--chmod=+x", path]);
        git(p, &["commit", "-qm", "restore executable mode"]);
        assert_eq!(delivery_content_presence_on_target(p, &delivery, "main"),
            DeliveryContentPresence::Present { paths: vec![path.into()] });
    }
    git(p, &["checkout", "-qb", "factory/added"]);
    let added_base = head_sha(p);
    let added = "added.sh";
    std::fs::write(p.join(added), "echo added\n").unwrap();
    git(p, &["add", added]);
    git(p, &["update-index", "--chmod=-x", added]);
    git(p, &["commit", "-qm", "add a non-executable script"]);
    let added_delivery = head_sha(p);
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "--no-ff", "factory/added", "-m", "merge added script"]);
    git(p, &["update-index", "--chmod=+x", added]);
    git(p, &["commit", "-qm", "make the added script executable on main"]);
    assert_eq!(delivery_content_presence_on_target(p, &added_delivery, "main"),
        DeliveryContentPresence::Present { paths: vec![added.into()] });
    assert!(crate::delivery_identity::effect_stands(p, &added_base, &added_delivery, "main", added).unwrap());
    git(p, &["update-index", "--chmod=-x", added]);
    git(p, &["commit", "-qm", "seed non-executable rename script"]);
    let rename_base = head_sha(p);
    git(p, &["checkout", "-qb", "factory/renamed"]);
    std::fs::write(p.join(added), "echo added\necho delivered\n").unwrap();
    git(p, &["add", added]);
    git(p, &["update-index", "--chmod=+x", added]);
    git(p, &["commit", "-qm", "cas-test1: change script text and executable mode"]);
    let renamed_delivery = head_sha(p);
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "--no-ff", "factory/renamed", "-m", "merge rename delivery"]);
    let renamed = "renamed.sh";
    git(p, &["mv", added, renamed]);
    git(p, &["update-index", "--chmod=-x", renamed]);
    git(p, &["commit", "-qm", "rename script and drop executable mode"]);
    for shared in [false, true] {
        delivery_evolution::forget_walks();
        if shared {
            delivery_evolution::prewalk_line_content_presence(p, "main", &[delivery_evolution::LineRequest {
                parent: rename_base.clone(), delivery: renamed_delivery.clone(), path: added.into(),
            }]);
        }
        assert_eq!(delivery_content_presence_on_target(p, &renamed_delivery, "main"),
            DeliveryContentPresence::Dropped { paths: vec![added.into()] });
        // The ordinary-anchor fallback re-walks dropped paths and must not
        // turn a reverted mode into Superseded by line ownership alone.
        assert_eq!(
            task_attribution::ordinary_anchor_content_presence(p, "main", &renamed_delivery, &TaskCommitIdentity::default()),
            DeliveryContentPresence::Dropped { paths: vec![added.into()] });
    }
    assert!(!crate::delivery_identity::mode_effect_stands(
        p, &rename_base, &renamed_delivery, "main", added, added,
    ).unwrap());
    git(p, &["update-index", "--chmod=+x", renamed]);
    git(p, &["commit", "-qm", "restore renamed script executable mode"]);
    for shared in [false, true] {
        delivery_evolution::forget_walks();
        if shared {
            delivery_evolution::prewalk_line_content_presence(p, "main", &[delivery_evolution::LineRequest {
                parent: rename_base.clone(), delivery: renamed_delivery.clone(), path: added.into(),
            }]);
        }
        assert_eq!(delivery_content_presence_on_target(p, &renamed_delivery, "main"),
            DeliveryContentPresence::Present { paths: vec![added.into()] });
    }
}

/// GH #895: GitHub updates a worker branch by merging the target into it,
/// then the target accepts the PR and an unrelated commit. The receipt
/// names the worker's last content commit, not the target-sync merge tip.
#[test]
fn receipt_survives_target_sync_merge_and_later_unrelated_target_commit_gh895() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let upload = "apps/frontend/app/src/composables/useUpload.ts";
    std::fs::create_dir_all(p.join("apps/frontend/app/src/composables")).unwrap();
    std::fs::write(p.join(upload), "export const upload = 1;\n").unwrap();
    git(p, &["add", upload]);
    git(p, &["commit", "-q", "-m", "feat(cas-test1): add upload"]);
    std::fs::write(p.join(upload), "export const upload = 2;\n").unwrap();
    git(p, &["add", upload]);
    git(p, &["commit", "-q", "-m", "fix(cas-test1): finish upload"]);
    let receipt = rev_parse_local(p, "HEAD");

    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("en.json"), "{}\n").unwrap();
    git(p, &["add", "en.json"]);
    git(p, &["commit", "-q", "-m", "advance target for CI"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["merge", "-q", "--no-ff", "main", "-m", "update worker branch"]);
    let merge_tip = rev_parse_local(p, "HEAD");
    assert!(
        git_command(p, &["diff", "--quiet", &format!("{merge_tip}^1"), &merge_tip, "--", upload])
            .status()
            .unwrap()
            .success(),
        "target-sync merge must not itself change the delivery path"
    );

    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker", "-m", "accept delivery"]);
    std::fs::write(p.join("en.json"), "{\"later\":true}\n").unwrap();
    git(p, &["add", "en.json"]);
    git(p, &["commit", "-q", "-m", "unrelated locale edit"]);

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(merge_tip.clone());
    let mut req = base_req(&task.id);
    req.commit_receipt = Some(receipt.clone());
    let window = window_at(0, "GH #895 receipt regression");
    assert!(validate_task_commit_receipt(p, &receipt, "main", &window).is_ok());
    assert_eq!(
        delivery_content_anchor_at_close(p, &merge_tip, "factory/worker", "main", Some(&receipt)),
        receipt
    );
    assert!(matches!(
        run_factory_branch_merge_gate_with_attribution(
            &task,
            &req,
            "main",
            p,
            TaskCommitAttribution {
                receipt: Some(&receipt),
                window: Some(&window),
            },
        ),
        MergeStateGateOutcome::Proceed
    ));
}

/// GH #840: a worker's own conflict-resolution merge can intentionally
/// replace the hunks from an earlier task commit before the final worker
/// tip is merged. That merge resolution is task content, not a dropped
/// delivery, even though the original non-merge commit's exact patch no
/// longer applies to the target tree.
#[test]
fn worker_merge_resolution_supersedes_earlier_content_without_drop_gh_840() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    std::fs::write(
        p.join("conversation-history.ts"),
        "export type MessageReceipt = { id: string };\n",
    )
    .unwrap();
    git(p, &["add", "conversation-history.ts"]);
    git(
        p,
        &[
            "commit",
            "-q",
            "-m",
            "feat(cas-test1): add conversation history",
        ],
    );

    // The integration target independently adds the same path, forcing
    // the worker's target-sync merge to carry an explicit resolution.
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(
        p.join("conversation-history.ts"),
        "export type MessageReceipt = { source: string };\n",
    )
    .unwrap();
    git(p, &["add", "conversation-history.ts"]);
    git(
        p,
        &["commit", "-q", "-m", "feat: advance integration history"],
    );
    git(p, &["checkout", "-q", "factory/worker"]);
    let merge = git_command(
        p,
        &[
            "merge",
            "--no-ff",
            "main",
            "-m",
            "Merge branch 'main' into factory/worker",
        ],
    )
    .status()
    .expect("start worker target-sync merge");
    assert!(!merge.success(), "fixture must produce a merge conflict");
    std::fs::write(
        p.join("conversation-history.ts"),
        "export type MessageQueued = { id: string };\n",
    )
    .unwrap();
    git(p, &["add", "conversation-history.ts"]);
    git(
        p,
        &[
            "commit",
            "-q",
            "-m",
            "Merge branch 'main' into factory/worker",
        ],
    );

    // Keep a later ordinary task commit in the same worker branch, then
    // merge another target-only change to make the recorded anchor a
    // merge tip, matching the delivery shape from GH #840.
    std::fs::write(p.join("follow-up.rs"), "pub fn follow_up() {}\n").unwrap();
    git(p, &["add", "follow-up.rs"]);
    git(
        p,
        &["commit", "-q", "-m", "fix(cas-test1): add follow-up"],
    );
    let later_content = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("target-only.rs"), "// target-only\n").unwrap();
    git(p, &["add", "target-only.rs"]);
    git(p, &["commit", "-q", "-m", "chore: advance target again"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "main",
            "-m",
            "Merge branch 'main' into factory/worker",
        ],
    );
    let worker_tip = rev_parse_local(p, "HEAD");

    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "factory/worker",
            "-m",
            "merge worker delivery",
        ],
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(worker_tip);
    let req = base_req(&task.id);
    assert!(
        matches!(
            run_factory_branch_merge_gate(&task, &req, "main", p),
            MergeStateGateOutcome::Proceed
        ),
        "a worker-owned merge resolution must count as delivered task content"
    );

    // A validated receipt may name that later content commit directly;
    // the merge-tip proof must honor it as the delivery boundary too.
    let receipt_window = window_at(0, "GH #840 receipt regression");
    let mut receipt_req = base_req(&task.id);
    receipt_req.commit_receipt = Some(later_content.clone());
    assert!(matches!(
        run_factory_branch_merge_gate_with_attribution(
            &task,
            &receipt_req,
            "main",
            p,
            TaskCommitAttribution {
                receipt: Some(&later_content),
                window: Some(&receipt_window),
            },
        ),
        MergeStateGateOutcome::Proceed
    ));
}

/// cas-3f8c, the cas-bf07 shape: an earlier task commit added
/// `headerLatencyLabel`, and the same task's later commit replaced it with
/// `headerConnectionChip`. The worker then synced the target, the
/// delivery merged, and a later target commit extended the import line.
/// The earlier commit's hunk was rewritten by the task itself, so it is
/// not dropped delivery content.
#[test]
fn a_hunk_the_same_task_later_rewrote_is_not_dropped_content_cas_3f8c() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let commit_main_ts = |body: &str, message: &str| {
        std::fs::write(p.join("main.ts"), body).unwrap();
        git(p, &["add", "main.ts"]);
        git(p, &["commit", "-q", "-m", message]);
    };
    commit_main_ts(
        "import { attach, headerLatencyLabel } from \"./connection-state\";\nexport const latency = headerLatencyLabel();\n",
        "fix(cas-test1): say Checking until the first latency sample",
    );
    commit_main_ts(
        "import { attach, headerConnectionChip } from \"./connection-state\";\nexport const latency = headerConnectionChip();\n",
        "fix(cas-test1): header chip reads the machine's state",
    );
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("target-only.rs"), "// target-only\n").unwrap();
    git(p, &["add", "target-only.rs"]);
    git(p, &["commit", "-q", "-m", "chore: advance target"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "main",
            "-m",
            "Merge branch 'main' into factory/worker",
        ],
    );
    let worker_tip = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "factory/worker",
            "-m",
            "merge worker delivery",
        ],
    );
    // A later target change extends the delivered import line, so the
    // merge tip no longer matches the target for this path.
    commit_main_ts(
        "import { attach, headerConnectionChip, type AttachSnapshot } from \"./connection-state\";\nexport const latency = headerConnectionChip();\n",
        "feat: extend the connection-state import",
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(worker_tip);
    let req = base_req(&task.id);
    let outcome = run_factory_branch_merge_gate(&task, &req, "main", p);
    assert!(
        matches!(outcome, MergeStateGateOutcome::Proceed),
        "a hunk the task rewrote itself must not read as dropped: {outcome:?}"
    );
}

#[test]
fn stale_merge_cannot_resurrect_lost_line_ownership_cas_0930() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(p.join("work.rs"), "legacy();\nkeep();\n").unwrap();
    git(p, &["add", "work.rs"]);
    git(p, &["commit", "-qm", "cas-test1: delivery"]);
    let delivery = head_sha(p);
    git(p, &["checkout", "main"]);
    git(p, &["merge", "--no-ff", "-s", "ours", "factory/worker", "-m", "stale integration"]);
    // A stale side copies identical text without owning delivery.
    // A later edit of that copy must not resurrect the dropped line.
    git(p, &["checkout", "-b", "stale", &format!("{delivery}^1")]);
    std::fs::write(p.join("work.rs"), "legacy();\nkeep();\nunrelated();\n").unwrap();
    git(p, &["add", "work.rs"]);
    git(p, &["commit", "-qm", "stale side"]);
    git(p, &["checkout", "main"]);
    git(p, &["merge", "--no-ff", "stale", "-m", "merge stale side"]);
    std::fs::write(p.join("work.rs"), "modern();\nkeep();\nunrelated();\n").unwrap();
    git(p, &["add", "work.rs"]);
    git(p, &["commit", "-qm", "replace delivered line"]);
    assert_eq!(delivery_content_presence_on_target(p, &delivery, "main"),
        DeliveryContentPresence::Dropped { paths: vec!["work.rs".into()] });
}

#[test]
fn release_view_requires_transformation_proof_cas_9c84f() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::create_dir_all(p.join(".claude")).unwrap();
    std::fs::write(p.join(".claude/CODEMAP.md"), "delivered module\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "cas-test1: delivery"]);
    let delivery = head_sha(p);
    git(p, &["checkout", "main"]);
    git(p, &["merge", "--no-ff", "-s", "ours", "factory/worker", "-m", "drop view"]);
    assert_eq!(delivery_content_presence_on_target_for_task(p, &delivery, "main", "cas-test1"),
        DeliveryContentPresence::Dropped { paths: vec![".claude/CODEMAP.md".into()] });
}

#[test]
fn unrelated_edit_cannot_explain_a_missing_line_cas_0930() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(p.join("work.rs"), "delivered();\n").unwrap();
    git(p, &["add", "work.rs"]);
    git(p, &["commit", "-qm", "cas-test1: delivery"]);
    let delivery = head_sha(p);
    git(p, &["checkout", "main"]);
    git(p, &["merge", "--no-ff", "-s", "ours", "factory/worker", "-m", "drop delivery"]);
    std::fs::write(p.join("work.rs"), "unrelated();\n").unwrap();
    git(p, &["add", "work.rs"]);
    git(p, &["commit", "-qm", "unrelated later path edit"]);
    assert_eq!(delivery_content_presence_on_target(p, &delivery, "main"),
        DeliveryContentPresence::Dropped { paths: vec!["work.rs".into()] });
}

/// cas-90d8 (cas-07c9 shape): the delivered release-notes draft lands in
/// a merge, then `release: vX` renames it to the cut date and rewrites
/// only its date line. The delivered lines survive at the new path, so a
/// receipt naming the merge must not read as DELIVERY CONTENT DROPPED.
#[test]
fn renamed_delivery_file_keeps_its_content_cas_90d8() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let draft = "docs/release-notes/2026-10-16-v9.99.0-slack.md";
    let published = "docs/release-notes/2026-10-17-v9.99.0-slack.md";
    let body = |date: &str| {
        format!(
            "# Cassy v9.99.0\n\nRelease date: {date}\n\n- Close gate measures merge tips.\n- Worker checks reuse seeded targets.\n- Slack threads post in order.\n- Commander shows supervisor updates.\n"
        )
    };
    std::fs::create_dir_all(p.join("docs/release-notes")).unwrap();
    std::fs::write(p.join(draft), body("2026-10-16")).unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "cas-test1: draft v9.99.0 release notes"]);
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "--no-ff", "factory/worker", "-m", "Merge branch 'factory/worker'"]);
    let anchor = head_sha(p);
    git(p, &["mv", draft, published]);
    std::fs::write(p.join(published), body("2026-10-17")).unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "release: v9.99.0"]);

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor.clone());
    let mut req = base_req(&task.id);
    req.commit_receipt = Some(anchor.clone());
    let outcome = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        p,
        TaskCommitAttribution {
            receipt: Some(&anchor),
            window: None,
        },
    );
    assert!(
        !matches!(outcome, MergeStateGateOutcome::Reject(_)),
        "a renamed delivery whose lines survive must not read as dropped: {outcome:?}"
    );
}

/// GH #1404: the worker renames its migration while merging the target,
/// so the rename belongs to the delivery anchor itself. cas-68d2: its
/// migration ID changes too; the final tree, not the old blob, is delivery.
#[test]
fn migration_renamed_inside_own_anchor_merge_is_delivered_gh1404() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let old = "migrations/20261027200000_watched_creators.sql";
    let new = "migrations/20261027210000_watched_creators.sql";
    std::fs::create_dir_all(p.join("migrations")).unwrap();
    let body = |id| format!("-- migration {id}\nCREATE TABLE watched_creators (\n  id INT PRIMARY KEY,\n  name TEXT NOT NULL\n);\n");
    std::fs::write(p.join(old), body(289)).unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "cas-test1: add watched creators migration"]);
    git(p, &["checkout", "main"]);
    std::fs::write(p.join("sibling.sql"), "CREATE TABLE sibling (id INT);\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "cas-beef: sibling migration"]);
    git(p, &["checkout", "factory/worker"]);
    git(p, &["merge", "--no-ff", "--no-commit", "main"]);
    git(p, &["mv", old, new]);
    std::fs::write(p.join(new), body(290)).unwrap();
    git(p, &["add", new]);
    git(p, &["commit", "-qm", "cas-test1: sync target and rename migration"]);
    let anchor = head_sha(p);
    git(p, &["checkout", "main"]);
    git(p, &["merge", "--no-ff", "factory/worker", "-m", "integrate delivery"]);

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor);
    let req = base_req(&task.id);
    let mut window = window_at(0, "anchor rename");
    window.identity.task_id = Some(task.id.clone());
    let outcome = || run_factory_branch_merge_gate_with_attribution(
        &task, &req, "main", p,
        TaskCommitAttribution { receipt: None, window: Some(&window) },
    );
    let delivered = outcome();
    assert!(
        matches!(delivered, MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_)),
        "the renumbered migration inside its own anchor must be delivered: {delivered:?}"
    );

    // Reachability and the old path's absence cannot excuse losing the
    // renamed file after integration.
    git(p, &["rm", new]);
    git(p, &["commit", "-qm", "drop renamed migration"]);
    let dropped = outcome();
    assert!(matches!(&dropped, MergeStateGateOutcome::Reject(_)), "{dropped:?}");
    // Matching bytes after lost ownership are still not delivery.
    std::fs::create_dir_all(p.join("migrations")).unwrap();
    std::fs::write(p.join(new), body(290)).unwrap();
    git(p, &["add", new]);
    git(p, &["commit", "-qm", "unrelated recreation of migration"]);
    let recreated = outcome();
    assert!(matches!(&recreated, MergeStateGateOutcome::Reject(_)), "{recreated:?}");
}

/// GH #1160: the final sync anchor comes after two migration renames and
/// an intentional revert. The old paths are absent at that anchor, but
/// attribution still measures their earlier task commits as dropped.
#[test]
fn reviewed_drop_before_delivery_anchor_closes_cas_f091() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let loose = "migrations/receipt.sql";
    let intermediate = "migrations/early/migration.sql";
    let final_path = "migrations/final/migration.sql";
    std::fs::create_dir_all(p.join("migrations")).unwrap();
    std::fs::write(p.join(loose), "CREATE TABLE receipt (id INT);\n").unwrap();
    std::fs::write(p.join("analytics.vue"), "delivered();\n").unwrap();
    git(p, &["add", "."]);
    git(
        p,
        &[
            "commit",
            "-qm",
            "cas-test1: deliver migration and analytics",
        ],
    );
    let introduction = head_sha(p);
    std::fs::create_dir_all(p.join("migrations/early")).unwrap();
    git(p, &["mv", loose, intermediate]);
    git(
        p,
        &[
            "commit",
            "-qm",
            "cas-test1: move migration into Prisma directory",
        ],
    );
    let moved = head_sha(p);
    git(p, &["mv", "migrations/early", "migrations/final"]);
    git(
        p,
        &["commit", "-qm", "cas-test1: rename migration directory"],
    );
    let renamed = head_sha(p);
    git(p, &["rm", "analytics.vue"]);
    git(
        p,
        &[
            "commit",
            "-qm",
            "revert: deliberately retire cas-test1 analytics",
        ],
    );
    let reverted = head_sha(p);
    git(p, &["checkout", "main"]);
    std::fs::write(p.join("sibling.txt"), "sibling\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "cas-sibling: documentation"]);
    git(p, &["checkout", "factory/worker"]);
    git(
        p,
        &[
            "merge",
            "--no-ff",
            "main",
            "-m",
            "cas-test1: sync target before parking",
        ],
    );
    let anchor = head_sha(p);
    git(p, &["checkout", "main"]);
    git(p, &["merge", "--ff-only", "factory/worker"]);
    assert!(!p.join(loose).exists() && !p.join(intermediate).exists());
    assert!(p.join(final_path).exists());
    for receipt in [&moved, &renamed, &reverted] {
        assert!(git_commit_is_ancestor(p, receipt, &anchor));
        assert_ne!(receipt, &anchor);
    }
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor.clone());
    let req = base_req(&task.id);
    let mut window = window_at(0, "pre-anchor supersession");
    window.identity.task_id = Some(task.id.clone());
    let outcome = |window: &TaskCommitReceiptWindow| {
        run_factory_branch_merge_gate_with_attribution(
            &task,
            &req,
            "main",
            p,
            TaskCommitAttribution {
                receipt: None,
                window: Some(window),
            },
        )
    };
    assert!(
        matches!(outcome(&window), MergeStateGateOutcome::Reject(_)),
        "unreviewed drops must still refuse"
    );
    window.supervisor_override_reason = Some(format!(
        "reviewed-drop: {introduction} -- original delivery is not a replacement"
    ));
    assert!(
        matches!(outcome(&window), MergeStateGateOutcome::Reject(_)),
        "an old path touch without final-state coverage must refuse"
    );
    window.supervisor_override_reason = Some(format!(
        "reviewed-drop: {moved},{renamed} -- analytics is not covered"
    ));
    assert!(
        matches!(outcome(&window), MergeStateGateOutcome::Reject(_)),
        "every dropped path needs a covering commit"
    );
    // cas-90d8: the migration's lines survive both renames, so only the
    // retired analytics file is dropped and needs the reviewed commit.
    window.supervisor_override_reason = Some(format!(
        "reviewed-drop: {reverted} -- reviewed analytics retirement"
    ));
    let result = outcome(&window);
    assert!(
        matches!(&result, MergeStateGateOutcome::ProceedWithNote(note)
        if note.contains("reviewed delivery content supersession accepted")
            && note.contains(&reverted)),
        "pre-anchor reviewed supersession must close: {result:?}"
    );
    let MergeStateGateOutcome::ProceedWithNote(accepted) = result else {
        unreachable!()
    };
    // GH #1401: a closed child's epic row must consume the accepted
    // decision, including when a prior read cached the unreviewed loss.
    task.status = TaskStatus::Closed;
    let report = |task: &Task| {
        let rows = collect_epic_branch_statuses(std::slice::from_ref(task), "main", p);
        let rendered = render_epic_status_report("cas-epic", "main", &rows);
        (rows.into_iter().next().unwrap(), rendered)
    };
    for notes in [
        String::new(),
        window.supervisor_override_reason.clone().unwrap(),
        accepted.replace(&format!("anchor={anchor};"), &format!("anchor={introduction};")),
        accepted.replace(&format!("superseding commits: {reverted};"),
            &format!("superseding commits: {introduction};")),
    ] {
        task.notes = notes;
        let (row, rendered) = report(&task);
        assert!(row.dropped_paths.contains(&"analytics.vue".to_string()), "{rendered}");
        assert!(row.blocks_epic_close(), "{rendered}");
        assert!(rendered.contains("reachable anchor content is absent"), "{rendered}");
    }
    task.notes = format!("[2026-10-28 15:00] {accepted}");
    let (row, rendered) = report(&task);
    assert!(row.dropped_paths.is_empty(), "{rendered}");
    assert!(!row.blocks_epic_close(), "{rendered}");
    let note = row.content_evolution_note.expect("accepted review remains visible");
    assert!(note.contains(&anchor) && note.contains(&reverted), "{note}");
    assert!(!rendered.contains("reachable anchor content is absent"), "{rendered}");
    task.notes.clear();
    assert!(report(&task).0.blocks_epic_close(), "removing acceptance must invalidate the cached verdict");
}

#[test]
fn reviewed_drop_requires_final_target_state_cas_f091() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(p.join("work.rs"), "delivered();\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "cas-test1: delivery"]);
    let anchor = head_sha(p);
    git(p, &["checkout", "main"]);
    std::fs::write(p.join("work.rs"), "replacement();\n").unwrap();
    git(p, &["add", "."]);
    git(
        p,
        &["commit", "-qm", "reviewed replacement on sibling branch"],
    );
    let replacement = head_sha(p);
    assert!(!git_commit_is_ancestor(p, &anchor, &replacement));
    assert!(!git_commit_is_ancestor(p, &replacement, &anchor));
    git(
        p,
        &[
            "merge",
            "--no-ff",
            "-s",
            "ours",
            "factory/worker",
            "-m",
            "integrate reviewed replacement",
        ],
    );
    let paths = vec!["work.rs".to_string()];
    let review = format!("reviewed-drop: {replacement} -- reviewed sibling replacement");
    assert!(
        validated_delivery_drop_review(p, &anchor, "main", &paths, None)
            .unwrap()
            .is_none()
    );
    assert!(
        validated_delivery_drop_review(p, &anchor, "main", &paths, Some(&review))
            .unwrap()
            .unwrap()
            .contains(&replacement)
    );
    // The same reachable commit still touches the dropped path, but its
    // state no longer covers the target. It cannot authorize a later loss.
    std::fs::write(p.join("work.rs"), "unreviewed();\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "unreviewed later change"]);
    let error =
        validated_delivery_drop_review(p, &anchor, "main", &paths, Some(&review)).unwrap_err();
}

#[test]
fn delivery_drop_review_requires_reachable_path_receipts_cas_0930() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    for path in ["work.rs", "other.rs"] {
        std::fs::write(p.join(path), "delivered();\n").unwrap();
    }
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "cas-test1: delivery"]);
    let delivery = head_sha(p);
    git(p, &["checkout", "main"]);
    git(p, &["merge", "--no-ff", "-s", "ours", "factory/worker", "-m", "reviewed resolution"]);
    let dropping = head_sha(p);
    for path in ["work.rs", "other.rs"] {
        std::fs::write(p.join(path), "reviewed_replacement();\n").unwrap();
    }
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "replace both dropped paths"]);
    let resolution = head_sha(p);
    let paths = vec!["work.rs".into(), "other.rs".into()];
    assert!(validated_delivery_drop_review(p, &delivery, "main", &paths,
        Some(&format!("reviewed-drop: {dropping} -- invalid dropping merge"))).is_err());
    let review = format!("reviewed-drop: {} -- reviewed replacement", &resolution[..10]);
    let accepted = validated_delivery_drop_review(p, &delivery, "main", &paths, Some(&review))
        .unwrap().unwrap();
    assert!(accepted.contains(&resolution) && accepted.contains(&delivery) && accepted.contains("other.rs"));
    for named in [&delivery, "--all", "deadbeef"] {
        assert!(validated_delivery_drop_review(p, &delivery, "main", &paths,
            Some(&format!("reviewed-drop: {named} -- rejected"))).is_err());
    }
    assert!(validated_delivery_drop_review(p, &delivery, "main", &paths,
        Some("reviewed-drop: narrative without commits")).is_err());
    std::fs::write(p.join("work.rs"), "only one path();\n").unwrap();
    git(p, &["add", "work.rs"]);
    git(p, &["commit", "-qm", "edit one dropped path"]);
    let partial = head_sha(p);
    assert!(validated_delivery_drop_review(p, &delivery, "main", &paths,
        Some(&format!("reviewed-drop: {partial} -- incomplete coverage"))).unwrap_err().contains("other.rs"));
    std::fs::write(p.join("unrelated.rs"), "unrelated();\n").unwrap();
    git(p, &["add", "unrelated.rs"]);
    git(p, &["commit", "-qm", "unrelated"]);
    let unrelated = head_sha(p);
    let _ = validated_delivery_drop_review(p, &delivery, "main", &paths,
        Some(&format!("reviewed-drop: {unrelated} -- wrong path"))).unwrap_err();
    git(p, &["checkout", "-b", "unmerged"]);
    std::fs::write(p.join("work.rs"), "not merged();\n").unwrap();
    git(p, &["add", "work.rs"]);
    git(p, &["commit", "-qm", "unmerged replacement"]);
    let unmerged = head_sha(p);
    assert!(validated_delivery_drop_review(p, &delivery, "main", &paths,
        Some(&format!("reviewed-drop: {unmerged} -- not landed"))).is_err());
}

#[test]
fn editing_an_inserted_neighbor_is_not_line_evolution_cas_0930() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    git(p, &["checkout", "main"]);
    std::fs::write(p.join("work.rs"), "base();\n").unwrap();
    git(p, &["add", "work.rs"]);
    git(p, &["commit", "-qm", "baseline"]);
    git(p, &["checkout", "-B", "factory/worker", "main"]);
    std::fs::write(p.join("work.rs"), "delivered();\n").unwrap();
    git(p, &["add", "work.rs"]);
    git(p, &["commit", "-qm", "cas-test1: delivery"]);
    let delivery = head_sha(p);
    git(p, &["checkout", "main"]);
    git(p, &["merge", "--no-ff", "-s", "ours", "factory/worker", "-m", "drop delivery"]);
    for content in ["base();\nneighbor();\n", "base();\nnew_neighbor();\n"] {
        std::fs::write(p.join("work.rs"), content).unwrap();
        git(p, &["add", "work.rs"]);
        git(p, &["commit", "-qm", "edit neighbor"]);
    }
    assert_eq!(delivery_content_presence_on_target(p, &delivery, "main"),
        DeliveryContentPresence::Dropped { paths: vec!["work.rs".into()] });
}

#[test]
fn deleting_a_delivered_line_still_rejects_cas_0930() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(p.join("work.rs"), "delivered();\nkeep();\n").unwrap();
    git(p, &["add", "work.rs"]);
    git(p, &["commit", "-qm", "cas-test1: delivery"]);
    let delivery = head_sha(p);
    git(p, &["checkout", "main"]);
    git(p, &["merge", "--no-ff", "factory/worker", "-m", "accept delivery"]);
    std::fs::write(p.join("work.rs"), "keep();\n").unwrap();
    git(p, &["add", "work.rs"]);
    git(p, &["commit", "-qm", "delete delivered line"]);
    assert_eq!(delivery_content_presence_on_target(p, &delivery, "main"),
        DeliveryContentPresence::Dropped { paths: vec!["work.rs".into()] });
}

/// cas-24d8: a content gate that runs out of its budget refuses with a
/// typed, retryable message. A probe that expired surfaces as an error,
/// which some callers read as dropped content, so no verdict measured past
/// the deadline may be reported.
#[test]
fn content_gate_past_its_budget_refuses_instead_of_guessing_cas_24d8() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(p.join("work.rs"), "delivered();\n").unwrap();
    git(p, &["add", "work.rs"]);
    git(p, &["commit", "-qm", "cas-test1: delivery"]);
    let delivery = head_sha(p);
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(delivery.clone());
    let window = window_at(0, "expired budget");
    let _outer = crate::git_evidence::measurement::Scope::new(std::time::Duration::ZERO);
    let outcome = anchored_delivery_content_gate(
        &task,
        p,
        &delivery,
        "main",
        Some(&window),
        &window.identity,
        None,
        None,
    );
    assert!(
        matches!(&outcome, Some(MergeStateGateOutcome::Unresolved(message))
            if crate::gates::codes_in(message).contains(&"G-56")),
        "{outcome:?}"
    );
}

/// cas-24d8: the cas-cee5 shape. A delivered line followed by a long
/// ancestry of commits that never touch its file (built with one
/// fast-import) is proven present well inside a tight measurement budget.
/// Before the fix every edge spawned `git show` and `git diff`, about 2k
/// processes here, which exhausts the budget.
#[test]
fn long_unrelated_ancestry_is_measured_inside_a_tight_budget_cas_24d8() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(p.join("work.rs"), "delivered();\n").unwrap();
    git(p, &["add", "work.rs"]);
    git(p, &["commit", "-qm", "cas-test1: delivery"]);
    let delivery = head_sha(p);
    let parent = {
        let out = crate::bounded_process::Command::new("git")
            .args(["rev-parse", &format!("{delivery}^")])
            .current_dir(p)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let mut stream = String::new();
    for index in 0..1000 {
        let message = format!("unrelated {index}\n");
        let content = format!("{index}\n");
        stream.push_str("commit refs/heads/long-target\n");
        stream.push_str("committer fixture <fixture@example.test> 1767225600 +0000\n");
        stream.push_str(&format!("data {}\n{message}", message.len()));
        if index == 0 {
            stream.push_str(&format!("from {delivery}\n"));
        }
        stream.push_str(&format!(
            "M 100644 inline other.txt\ndata {}\n{content}\n",
            content.len()
        ));
    }
    let mut import = crate::bounded_process::Command::new("git")
        .args(["fast-import", "--quiet"])
        .current_dir(p)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        import
            .stdin
            .take()
            .unwrap()
            .write_all(stream.as_bytes())
            .unwrap();
    }
    assert!(import.wait().unwrap().success(), "fast-import failed");
    let _budget =
        crate::git_evidence::measurement::Scope::new(std::time::Duration::from_secs(5));
    let presence = super::delivery_evolution::line_content_presence(
        p,
        &parent,
        &delivery,
        "long-target",
        "work.rs",
    );
    assert!(
        !crate::git_evidence::measurement::expired(),
        "the walk exhausted its budget"
    );
    assert_eq!(
        presence.unwrap(),
        Some(DeliveryContentPresence::Present {
            paths: vec!["work.rs".into()]
        })
    );
}

/// cas-bdd2: the cas-cee5 cost shape. A four-path delivery is followed by
/// a long merge-heavy history: every merge rewrites a line beside each
/// delivered line, so each path's ownership walk takes `merge-base --all`
/// and two union diffs at every merge. Count real merge-base commands
/// across paths instead of asserting elapsed time on a loaded runner.
#[test]
fn multi_path_delivery_across_a_merge_heavy_history_fits_a_tight_budget_cas_bdd2() {
    const TRACE: &str = "CAS_TEST_BDD2_GIT_TRACE";
    const MERGES: usize = 150;
    let Some(trace) = std::env::var_os(TRACE) else {
        // Git tracing is confined to this child, not the parallel suite's
        // process environment. Reuse this case rather than add a helper test.
        let capture = tempfile::tempdir().unwrap();
        let trace = capture.path().join("git-trace.jsonl");
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "mcp::tools::core::task::lifecycle::close_ops::merge_state_gate_tests::multi_path_delivery_across_a_merge_heavy_history_fits_a_tight_budget_cas_bdd2",
                "--nocapture",
            ])
            .env(TRACE, &trace)
            .env("GIT_TRACE2_EVENT", &trace)
            .output().unwrap();
        assert!(child.status.success(), "{}\n{}",
            String::from_utf8_lossy(&child.stdout), String::from_utf8_lossy(&child.stderr));
        assert!(String::from_utf8_lossy(&child.stdout).contains("1 passed; 0 failed"),
            "child must execute the regression");
        return;
    };
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let files = ["a.rs", "b.rs", "c.rs", "d.rs"];
    // The counter line predates the delivery; the delivery owns only the
    // line it adds, which every later merge leaves in place.
    for file in files {
        std::fs::write(p.join(file), "counter = 0;\n").unwrap();
    }
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "baseline counters"]);
    for file in files {
        std::fs::write(p.join(file), format!("delivered_{file}();\ncounter = 0;\n")).unwrap();
    }
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "cas-test1: four-path delivery"]);
    let delivery = head_sha(p);
    let mut stream = String::new();
    let mut mark = 1;
    let mut mainline = delivery.clone();
    let blob = |file: &str, counter: usize| format!("delivered_{file}();\ncounter = {counter};\n");
    for index in 0..MERGES {
        let side = mark;
        stream.push_str(&format!("commit refs/heads/side\nmark :{side}\n"));
        stream.push_str("committer fixture <fixture@example.test> 1767225600 +0000\n");
        let message = format!("side {index}\n");
        stream.push_str(&format!("data {}\n{message}from {mainline}\n", message.len()));
        for file in files {
            let content = blob(file, index + 1);
            stream.push_str(&format!("M 100644 inline {file}\ndata {}\n{content}\n", content.len()));
        }
        let merge = mark + 1;
        stream.push_str(&format!("commit refs/heads/merge-heavy\nmark :{merge}\n"));
        stream.push_str("committer fixture <fixture@example.test> 1767225600 +0000\n");
        let message = format!("merge side {index}\n");
        stream.push_str(&format!("data {}\n{message}from {mainline}\nmerge :{side}\n", message.len()));
        for file in files {
            let content = blob(file, index + 1);
            stream.push_str(&format!("M 100644 inline {file}\ndata {}\n{content}\n", content.len()));
        }
        mainline = format!(":{merge}");
        mark += 2;
    }
    let mut import = crate::bounded_process::Command::new("git")
        .args(["fast-import", "--quiet"])
        .current_dir(p)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        import.stdin.take().unwrap().write_all(stream.as_bytes()).unwrap();
    }
    assert!(import.wait().unwrap().success(), "fast-import failed");
    // Exclude fixture setup. Seed one path so concurrent cache misses in
    // the subsequent four-path call cannot change the operation count.
    // Without the cas-bdd2 memo, each remaining path repeats every merge.
    std::fs::write(&trace, "").unwrap();
    let first_path = vec![files[0].to_string()];
    assert_eq!(
        delivery_content_presence_on_target_for_paths(p, &delivery, "merge-heavy", Some(&first_path), false, &[], ContentBoundary::Delivery),
        DeliveryContentPresence::Present { paths: first_path },
    );
    let presence = delivery_content_presence_on_target(p, &delivery, "merge-heavy");
    assert_eq!(
        presence,
        DeliveryContentPresence::Present {
            paths: files.iter().map(|file| file.to_string()).collect()
        }
    );
    let events = std::fs::read_to_string(trace).unwrap();
    let merge_bases = events.lines().map(|line| {
        serde_json::from_str::<serde_json::Value>(line).expect("Git Trace2 JSON")
    }).filter(|event| {
        event["event"] == "start"
            && event["argv"][1] == "merge-base" && event["argv"][2] == "--all"
    }).count();
    assert!((1..=MERGES).contains(&merge_bases),
        "{merge_bases} merge-base calls for {MERGES} merges across {} paths; expected shared memoization",
        files.len());
}

/// cas-bdd2: a merge tip whose resolution rebuilt a regenerable bundle and
/// carries source leaves the bundle to cas-baf7's rule instead of walking
/// it: the bundle is reported dropped, and the source is still measured.
#[test]
fn a_merge_tip_resolution_leaves_its_rebuilt_bundle_to_the_regeneration_rule_cas_bdd2() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::create_dir_all(p.join("hub-web/dist")).unwrap();
    std::fs::create_dir_all(p.join("hub-web/src")).unwrap();
    git(p, &["checkout", "main"]);
    std::fs::write(p.join("hub-web/dist/app.js"), "bundle(0);\n").unwrap();
    std::fs::write(p.join("hub-web/src/main.ts"), "base();\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "baseline"]);
    git(p, &["checkout", "-B", "factory/worker", "main"]);
    std::fs::write(p.join("hub-web/src/main.ts"), "base();\ndelivered();\n").unwrap();
    std::fs::write(p.join("hub-web/dist/app.js"), "bundle(1);\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "cas-test1: source and bundle"]);
    git(p, &["checkout", "main"]);
    std::fs::write(p.join("hub-web/dist/app.js"), "bundle(2);\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "unrelated rebuild on the target"]);
    git(p, &["checkout", "factory/worker"]);
    let merged = git_command(p, &["merge", "--no-ff", "-q", "main", "-m", "cas-test1: sync target"])
        .output()
        .unwrap();
    if !merged.status.success() {
        std::fs::write(p.join("hub-web/dist/app.js"), "bundle(3);\n").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-qm", "cas-test1: sync target"]);
    }
    let tip = head_sha(p);
    git(p, &["checkout", "main"]);
    git(p, &["merge", "--no-ff", "-q", "factory/worker", "-m", "land worker"]);
    std::fs::write(p.join("hub-web/dist/app.js"), "bundle(4);\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "rebuild dist from merged source"]);
    let window = window_at(0, "bundle rebuilt on target");
    let presence = super::task_attribution::merge_tip_content_presence(
        p,
        "main",
        &tip,
        Some(&window),
        &window.identity,
        None,
    );
    let Some(DeliveryContentPresence::Dropped { paths }) = presence else {
        panic!("the rebuilt bundle is left to the regeneration rule: {presence:?}");
    };
    assert_eq!(paths, vec!["hub-web/dist/app.js".to_string()]);
    assert!(
        regenerated_artifact_drop_note(p, &tip, &paths).is_some(),
        "cas-baf7 accepts a bundle-only drop when the delivery carries source"
    );
}

/// cas-af3b: a failed optional blob probe must leave the ordinary line
/// proof available. Both the batched lookup and a later blob read can
/// fail while Git diffs remain readable.
#[test]
fn unreadable_reference_history_blobs_fall_back_to_line_proof_cas_af3b() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let path = p.join(REFERENCE_HISTORY_LEDGER);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let history = |hashes: &[&str]| {
        serde_json::to_string_pretty(&serde_json::json!({
            "version": 1,
            "files": {"skills/demo/references/guide.md": hashes},
        }))
        .unwrap()
    };
    std::fs::write(&path, history(&["base"])).unwrap();
    git(p, &["add", REFERENCE_HISTORY_LEDGER]);
    git(p, &["commit", "-qm", "baseline ledger"]);
    let parent = rev_parse_local(p, "HEAD");
    std::fs::write(&path, history(&["base", "delivered"])).unwrap();
    git(p, &["commit", "-qam", "cas-test1: add reference hash"]);
    let delivery = rev_parse_local(p, "HEAD");
    std::fs::write(p.join("unrelated-one.txt"), "one\n").unwrap();
    git(p, &["add", "unrelated-one.txt"]);
    git(p, &["commit", "-qm", "later unrelated edit one"]);
    let targets = [rev_parse_local(p, "HEAD"), {
        std::fs::write(p.join("unrelated-two.txt"), "two\n").unwrap();
        git(p, &["add", "unrelated-two.txt"]);
        git(p, &["commit", "-qm", "later unrelated edit two"]);
        rev_parse_local(p, "HEAD")
    }];

    let original_path = std::env::var_os("PATH").expect("PATH");
    let real_git = std::env::split_paths(&original_path)
        .map(|dir| dir.join("git"))
        .find(|candidate| candidate.is_file())
        .expect("real git on PATH");
    let shim_dir = p.join("git-shim");
    std::fs::create_dir(&shim_dir).unwrap();
    let shim = shim_dir.join("git");
    std::fs::write(
        &shim,
        r#"#!/bin/sh
if [ "$1" = cat-file ]; then
  case "$CAS_AF3B_FAIL" in
    batch) [ "$2" = '--batch-check=%(objectname) %(objecttype)' ] && exit 87 ;;
    blob) [ "$2" = blob ] && exit 87 ;;
  esac
fi
exec "$CAS_AF3B_REAL_GIT" "$@"
"#,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AF3B_REAL_GIT", &real_git);
    env.set(
        "PATH",
        std::env::join_paths(
            std::iter::once(shim_dir.clone()).chain(std::env::split_paths(&original_path)),
        )
        .unwrap(),
    );
    for (mode, target) in ["batch", "blob"].into_iter().zip(targets) {
        env.set("CAS_AF3B_FAIL", mode);
        let presence = super::delivery_evolution::line_content_presence(
            p,
            &parent,
            &delivery,
            &target,
            REFERENCE_HISTORY_LEDGER,
        );
        assert_eq!(
            presence,
            Ok(Some(DeliveryContentPresence::Present {
                paths: vec![REFERENCE_HISTORY_LEDGER.to_string()],
            })),
            "{mode} failure must use the ordinary line proof"
        );
    }
}

/// cas-2ea6: the cas-9dee shape. A lane's reference-history ledger records
/// the hash of a draft it later rewrote away, so that version never ships.
/// The integration regenerates the ledger from the merged history inside
/// the merge, and the lane-only line is gone. The target's ledger equals a
/// fresh generator run for the dropped key, so the delivery is not
/// dropped. A target ledger that differs from a fresh run still refuses,
/// and a target generator without `--only` is never run.
#[test]
fn regenerated_reference_history_is_not_a_dropped_delivery_cas_2ea6() {
    const GENERATOR: &str = include_str!("../../../../../../../../scripts/gen-builtin-reference-history.sh");
    const LEDGER: &str = "cas-cli/src/builtins/reference-history.json";
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let write = |relative: &str, body: &str| {
        let path = p.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    };
    let generate = || {
        let run = crate::bounded_process::Command::new("bash")
            .arg("scripts/gen-builtin-reference-history.sh")
            .current_dir(p)
            .output()
            .unwrap();
        assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
        serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(p.join(LEDGER)).unwrap()).unwrap()
    };
    git(p, &["checkout", "-q", "main"]);
    write("scripts/gen-builtin-reference-history.sh", GENERATOR);
    write("cas-cli/src/builtins/agents/task-verifier.body.md", "Verify the task.\n");
    write("cas-cli/src/builtins/skills/demo/SKILL.md", "# Demo\n");
    git(p, &["add", "-A"]);
    git(p, &["commit", "-q", "-m", "builtins"]);
    generate();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-q", "-m", "ledger"]);

    // The lane drafts a reference and records it, then rewrites the draft;
    // its ledger keeps the draft's hash beside the shipped version's.
    git(p, &["checkout", "-q", "-B", "factory/worker", "main"]);
    write("cas-cli/src/builtins/skills/demo/references/guide.md", "# Guide draft\n");
    git(p, &["add", "-A"]);
    git(p, &["commit", "-q", "-m", "cas-test1: draft the guide"]);
    let draft = generate();
    git(p, &["checkout", "-q", "--", LEDGER]);
    git(p, &["reset", "-q", "--hard", "HEAD~1"]);
    write("cas-cli/src/builtins/skills/demo/references/guide.md", "# Guide\n");
    git(p, &["add", "-A"]);
    git(p, &["commit", "-q", "-m", "cas-test1: add the guide"]);
    let mut lane = generate();
    let key = "skills/demo/references/guide.md";
    let mut hashes: Vec<serde_json::Value> = lane["files"][key].as_array().unwrap().clone();
    hashes.extend(draft["files"][key].as_array().unwrap().iter().cloned());
    hashes.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    hashes.dedup();
    lane["files"][key] = serde_json::Value::Array(hashes);
    write(LEDGER, &(serde_json::to_string_pretty(&lane).unwrap() + "\n"));
    git(p, &["commit", "-q", "-am", "cas-test1: record the guide in the ledger"]);
    let anchor = head_sha(p);

    // The integration regenerates the ledger from the merged history.
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "--no-ff", "-q", "factory/worker", "-m", "merge factory/worker cas-test1"]);
    generate();
    git(p, &["commit", "-q", "-a", "--amend", "--no-edit"]);
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor.clone());
    match run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p) {
        MergeStateGateOutcome::ProceedWithNote(note) => assert!(note.contains("cas-2ea6"), "{note}"),
        other => panic!("a ledger equal to a fresh run is delivered: {other:?}"),
    }

    // A target ledger that is not a fresh run (a hand edit drops the
    // shipped version's hash) still refuses.
    let mut stale = generate();
    stale["files"][key] = serde_json::json!([]);
    write(LEDGER, &(serde_json::to_string_pretty(&stale).unwrap() + "\n"));
    git(p, &["commit", "-q", "-am", "hand-edit the ledger"]);
    match run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p) {
        MergeStateGateOutcome::Reject(message) => {
            assert!(message.contains("DELIVERY CONTENT DROPPED") && message.contains(LEDGER), "{message}")
        }
        other => panic!("a ledger that differs from a fresh run still refuses: {other:?}"),
    }

    // A target generator without `--only` ignores the arguments and
    // rewrites the caller's checkout: it is never run, and the drop stands.
    write(
        "scripts/gen-builtin-reference-history.sh",
        &format!("#!/usr/bin/env bash\necho rewritten > {LEDGER}\n"),
    );
    git(p, &["commit", "-q", "-am", "an older generator"]);
    assert!(matches!(
        run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p),
        MergeStateGateOutcome::Reject(_)
    ));
    let status = git_command(p, &["status", "--porcelain"]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&status.stdout), "", "the gate must not rewrite the checkout");
}

/// cas-7f95: the cas-db9d shape. A delivery's changelog.d fragment lands,
/// then the release commit promotes it into CHANGELOG.md with the real
/// scripts/release_changelog.py and deletes the file. Closing afterwards
/// is no drop. It still is when the target later loses the entry, when a
/// non-release commit deleted the fragment, when the release commit did
/// not add the fragment's lines (they only sit in an older section), and
/// when the fragment names another task. An epic close also accepts its
/// children's fragments (supervisor decision).
#[test]
fn a_release_promoted_changelog_fragment_is_not_a_dropped_delivery_cas_7f95() {
    const PROMOTER: &str = include_str!("../../../../../../../../scripts/release_changelog.py");
    const ENTRY: &str = "- **Kept entry** — Was: lost at release. Now: kept.";
    // (fragment owner, how the target removes the fragment)
    let build = |owner: &str, removal: &str, evolved: bool| {
        let dir = init_factory_repo("worker");
        let p = dir.path().to_path_buf();
        let fragment = format!("changelog.d/{owner}.md");
        let write = |relative: &str, body: &str| {
            let path = p.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        };
        let older = if removal == "older section" { format!("{ENTRY}\n") } else { String::new() };
        git(&p, &["checkout", "-q", "main"]);
        write("CHANGELOG.md", &format!("# Changelog\n\n## [Unreleased]\n\n## [1.0.0] - 2026-11-01\n\n- The base release.\n{older}"));
        write("scripts/release_changelog.py", PROMOTER);
        // cas-799e5: the cas-af35 shape also ships overview and bug-family
        // fragments plus rebuilt dist, which the release consolidates.
        write("docs/PRODUCT_OVERVIEW.md", "# Product overview\n\n## Factory\n\n- Existing capability.\n");
        write("docs/qa/journeys.yaml", "bug_families: {}\n");
        write("hub-web/dist/app.js", "bundle(1);\n");
        git(&p, &["add", "-A"]);
        git(&p, &["commit", "-q", "-m", "changelog"]);
        git(&p, &["checkout", "-q", "-B", "factory/worker", "main"]);
        if evolved {
            write(&fragment, "### Fixed — Factory\n\n- **Draft entry** — Was: first. Now: first.\n");
            write(&format!("docs/product-overview.d/{owner}.md"), "## Factory\n\n- A first draft.\n");
            git(&p, &["add", "-A"]);
            git(&p, &["commit", "-q", "-m", "cas-test1: draft fragments"]);
        }
        write(&fragment, &format!("### Fixed — Factory\n\n{ENTRY}\n"));
        write(&format!("docs/product-overview.d/{owner}.md"), "## Factory\n\n- Fresh activity shows without a phase.\n");
        write(&format!("docs/qa/bug-families/{owner}-activity.yaml"), &format!("tasks:\n  - {owner}\nsummary: activity without a phase\n"));
        write("hub-web/dist/app.js", "bundle(2);\n");
        write("src/feature.rs", "pub fn feature() {}\n");
        git(&p, &["add", "-A"]);
        git(&p, &["commit", "-q", "-m", "cas-test1: feature and changelog fragment"]);
        if evolved {
            git(&p, &["checkout", "-q", "main"]);
            write("unrelated.txt", "main moved on\n");
            git(&p, &["add", "-A"]);
            git(&p, &["commit", "-q", "-m", "unrelated main work"]);
            git(&p, &["checkout", "-q", "factory/worker"]);
            git(&p, &["merge", "--no-ff", "-q", "main", "-m", "Merge main into the delivery"]);
        }
        let anchor = head_sha(&p);
        // The release happens on the train before main ever has the fragment.
        git(&p, &["checkout", "-q", "-b", "epic/release", "main"]);
        git(&p, &["merge", "--no-ff", "-q", "factory/worker", "-m", "merge factory/worker cas-test1"]);
        match removal {
            "release" | "source drop" => {
                let promoted = crate::bounded_process::Command::new("python3")
                    .args(["scripts/release_changelog.py", "promote", "CHANGELOG.md", "1.0.1", "2026-11-04", "1.0.0"])
                    .current_dir(&p)
                    .output()
                    .unwrap();
                assert!(promoted.status.success(), "{}", String::from_utf8_lossy(&promoted.stderr));
                assert!(!p.join(&fragment).exists(), "the release promotion deletes the fragment");
                write("docs/qa/journeys.yaml", &format!("bug_families:\n  {owner}-activity:\n    tasks:\n      - {owner}\n    summary: activity without a phase\n"));
                git(&p, &["rm", "-q", &format!("docs/product-overview.d/{owner}.md"), &format!("docs/qa/bug-families/{owner}-activity.yaml")]);
                write("hub-web/dist/app.js", "bundle(3);\n");
                git(&p, &["add", "-A"]);
                git(&p, &["commit", "-q", "-m", "release: v1.0.1"]);
            }
            "chore" => {
                let changelog = std::fs::read_to_string(p.join("CHANGELOG.md")).unwrap();
                write("CHANGELOG.md", &changelog.replace("## [Unreleased]\n", &format!("## [Unreleased]\n\n{ENTRY}\n")));
                git(&p, &["rm", "-q", &fragment]);
                git(&p, &["commit", "-q", "-am", "chore: tidy changelog"]);
            }
            _ => {
                let changelog = std::fs::read_to_string(p.join("CHANGELOG.md")).unwrap();
                write("CHANGELOG.md", &changelog.replace("## [Unreleased]\n", "## [Unreleased]\n\n## [1.0.1] - 2026-11-04\n\n- Something else shipped.\n"));
                git(&p, &["rm", "-q", &fragment]);
                git(&p, &["commit", "-q", "-am", "release: v1.0.1"]);
            }
        }
        let release = head_sha(&p);
        git(&p, &["checkout", "-q", "main"]);
        git(&p, &["merge", "--no-ff", "--no-commit", "-q", "epic/release"]);
        if removal == "source drop" {
            write("src/feature.rs", "// lost feature\n");
        }
        git(&p, &["add", "-A"]);
        git(&p, &["commit", "-q", "-m", "merge released train"]);
        let mut task = worker_task("worker");
        task.status = TaskStatus::AwaitingMerge;
        task.deliverables.factory_branch_anchor = Some(anchor.clone());
        (dir, task, anchor, fragment, release)
    };
    let refused = |dir: &TempDir, task: &Task, fragment: &str, case: &str| {
        match run_factory_branch_merge_gate(task, &base_req(&task.id), "main", dir.path()) {
            MergeStateGateOutcome::Reject(_) => assert!(matches!(
                delivery_content_presence_on_target_for_task(dir.path(), task.deliverables.factory_branch_anchor.as_deref().unwrap(), "main", &task.id),
                DeliveryContentPresence::Dropped { paths } if paths.iter().any(|path| path == fragment)
            ), "{case}"),
            other => panic!("{case} must still refuse: {other:?}"),
        }
    };

    let (dir, task, _, fragment, release) = build("cas-test1", "release", false);
    match run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", dir.path()) {
        MergeStateGateOutcome::ProceedWithNote(note) => {
            assert!(note.contains(&task.id) && note.contains(&fragment) && note.contains(&release[..12]), "{note}")
        }
        other => panic!("a release-promoted fragment is delivered: {other:?}"),
    }
    assert!(
        matches!(
            check_zero_commit_close(
                dir.path(), "main", &task.id, &task.task_type, None, false,
                task.deliverables.factory_branch_anchor.as_deref(), None, None,
            ),
            ZeroCommitCloseOutcome::Proceed,
        ),
        "the parked close path accepts the released tree"
    );
    let p = dir.path();
    let changelog = std::fs::read_to_string(p.join("CHANGELOG.md")).unwrap();
    std::fs::write(p.join("CHANGELOG.md"), changelog.replace(&format!("{ENTRY}\n"), "")).unwrap();
    git(p, &["commit", "-q", "-am", "lose the promoted entry"]);
    refused(&dir, &task, &fragment, "a target that later loses the promoted entry");

    let (dir, task, _, _, _) = build("cas-test1", "source drop", false);
    refused(&dir, &task, "src/feature.rs", "a real source drop beside promoted metadata");
    let (dir, task, _, fragment, _) = build("cas-test1", "chore", false);
    refused(&dir, &task, &fragment, "a non-release commit that deletes the fragment");
    let (dir, task, _, fragment, _) = build("cas-test1", "older section", false);
    refused(&dir, &task, &fragment, "a release that did not add the fragment's lines");
    assert!(
        matches!(
            check_zero_commit_close(
                dir.path(), "main", &task.id, &task.task_type, None, false,
                task.deliverables.factory_branch_anchor.as_deref(), None, None,
            ),
            ZeroCommitCloseOutcome::AmbiguousCodeTask(_),
        ),
        "a release tag without the fragment's changelog lines stays dropped"
    );

    let (dir, task, anchor, fragment, release) = build("cas-other", "release", false);
    refused(&dir, &task, &fragment, "another task's fragment");
    let sibling = Task { id: "cas-other".into(), ..task.clone() };
    let (presence, note) = epic_anchor_content_presence(&task, &[task.clone(), sibling], dir.path(), &anchor, "main");
    assert!(
        matches!(presence, DeliveryContentPresence::Present { .. })
            && note.as_deref().is_some_and(|note| note.contains("cas-other") && note.contains(&fragment) && note.contains(&release[..12])),
        "an epic close accepts its child's promoted fragment: {presence:?} {note:?}"
    );

    let (dir, task, anchor, _, _) = build("cas-test1", "release", true);
    let (presence, note) = epic_anchor_content_presence(&task, std::slice::from_ref(&task), dir.path(), &anchor, "main");
    let accepted = match &presence {
        DeliveryContentPresence::Present { .. } | DeliveryContentPresence::Superseded { .. } => true,
        DeliveryContentPresence::Dropped { paths } => regenerated_artifact_drop_note(dir.path(), &anchor, paths).is_some(),
        DeliveryContentPresence::Unknown { .. } => false,
    };
    assert!(accepted, "an epic close accepts a fragment the task rewrote before the release folded it: {presence:?} {note:?}");
}

/// cas-18aa: the cas-da9a shape, minimized. Round one of the task lands a
/// draft block in guarded.txt. Changes are requested, so round two starts
/// from the newer target and moves that block (the task's own later
/// commit); the target meanwhile evolves the same file elsewhere, before
/// and after the worker's last sync, and then lands round two. Every line
/// the task finally delivered is present and its round-one draft is gone
/// from the task's own final tree as well, so this is no drop. Losing the
/// moved block on the target still is. cas-e594: so is losing a draft
/// line the delivery kept that diffs as `+++i;`, and reintroducing a
/// draft-removed `-- note`, which diffs as `--- note`. Neither is a header.
#[test]
fn a_task_draft_it_later_replaced_is_not_dropped_by_target_evolution_cas_18aa() {
    // "": the clean replacement; "drop": the target loses the moved block;
    // "kept-plus": the target loses `++i;`, a draft line the delivery kept;
    // "reintroduced-dash": the target restores `-- note`, which the draft removed.
    let build = |variant: &str| {
        let dir = init_factory_repo("worker");
        let p = dir.path().to_path_buf();
        let lines = |edit: &dyn Fn(&mut Vec<String>)| {
            let mut file: Vec<String> = std::fs::read_to_string(p.join("guarded.txt"))
                .map(|text| text.lines().map(str::to_owned).collect())
                .unwrap_or_else(|_| (1..=40).map(|n| format!("line {n}")).collect());
            edit(&mut file);
            std::fs::write(p.join("guarded.txt"), file.join("\n") + "\n").unwrap();
        };
        let commit = |message: &str| {
            git(&p, &["add", "."]);
            git(&p, &["commit", "-qm", message]);
        };
        let on = |branch: &str| git(&p, &["checkout", "-q", branch]);
        on("main");
        lines(&|file| file[5] = "-- note".to_string());
        commit("baseline");
        // Round one: the draft lands.
        git(&p, &["checkout", "-q", "-B", "factory/worker", "main"]);
        lines(&|file| {
            file.splice(10..10, ["draft guard".to_string(), "draft check one".to_string(), "draft check two".to_string()]).for_each(drop);
            if variant == "kept-plus" {
                file.insert(13, "++i;".to_string());
            }
            if variant == "reintroduced-dash" {
                file.remove(5);
            }
        });
        commit("cas-test1: draft the guard");
        on("main");
        git(&p, &["merge", "--no-ff", "-q", "factory/worker", "-m", "Merge branch 'factory/worker' cas-test1 round one"]);
        lines(&|file| file[30] = "line 31 evolved by another lane".to_string());
        commit("cas-test2: another lane edits guarded.txt");
        // Round two: from the newer target, the task moves its draft.
        git(&p, &["checkout", "-q", "-B", "factory/worker", "main"]);
        lines(&|file| {
            file.retain(|line| !line.starts_with("draft "));
            file.splice(20..20, ["moved guard".to_string(), "guard resolves its operands".to_string()]).for_each(drop);
        });
        commit("cas-test1: move the guard to its resolver");
        on("main");
        lines(&|file| file[33] = "line 34 evolved before the sync".to_string());
        commit("cas-test3: edit guarded.txt before the sync");
        on("factory/worker");
        git(&p, &["merge", "--no-ff", "-q", "main", "-m", "Merge main into factory/worker cas-test1"]);
        let anchor = head_sha(&p);
        on("main");
        lines(&|file| {
            file[36] = "line 37 evolved after the sync".to_string();
            file[3] = "line 4 evolved after the sync".to_string();
        });
        commit("merge(sync): target syncs guarded.txt after the worker's last sync");
        git(&p, &["merge", "--no-ff", "-q", "factory/worker", "-m", "Merge branch 'factory/worker' cas-test1 round two"]);
        match variant {
            "drop" => lines(&|file| file.retain(|line| !line.contains("guard"))),
            "kept-plus" => lines(&|file| file.retain(|line| line != "++i;")),
            "reintroduced-dash" => lines(&|file| file.insert(5, "-- note".to_string())),
            _ => {}
        }
        if !variant.is_empty() {
            commit("cas-test4: the target changes what the task delivered");
        }
        (dir, anchor)
    };
    let window = window_at(0, "cas-18aa repro");
    let identity = TaskCommitIdentity { superseded_commits: Vec::new(), approved_merge_parents: Vec::new(), start_base: None, task_id: Some("cas-test1".into()), known_commits: Vec::new() };

    let (dir, anchor) = build("");
    let presence =
        super::task_attribution::merge_tip_content_presence(dir.path(), "main", &anchor, Some(&window), &identity, None);
    assert!(
        matches!(presence, Some(DeliveryContentPresence::Present { .. } | DeliveryContentPresence::Superseded { .. })),
        "the task's own replaced draft is not a drop: {presence:?}"
    );

    let not_refused: Vec<_> = ["drop", "kept-plus", "reintroduced-dash"]
        .into_iter()
        .filter_map(|variant| {
            let (dir, anchor) = build(variant);
            let presence =
                super::task_attribution::merge_tip_content_presence(dir.path(), "main", &anchor, Some(&window), &identity, None);
            (!matches!(&presence, Some(DeliveryContentPresence::Dropped { paths }) if paths == &vec!["guarded.txt".to_string()]))
                .then(|| format!("{variant}: {presence:?}"))
        })
        .collect();
    assert!(not_refused.is_empty(), "changing what the task delivered must still refuse: {not_refused:#?}");
}

/// Replays immutable production delivery anchors. Run explicitly in a
/// checkout retaining the v34 history; normal shallow CI uses the fixtures.
#[test]
#[ignore = "requires the full v34 repository history"]
fn historical_delivery_replay_cas_0930() {
    let root = crate::test_paths::workspace_root();
    let repo = root.as_path();
    let target = "c2f3b0fa736a3a462f5f917642623cdf26607558";
    let mut failures = Vec::new();
    for (id, anchor) in [("cas-3400", "df25d701"), ("cas-bf07", "3d004014"),
        ("cas-d636", "92554045"), ("cas-598e", "04ba55c1")] {
        let anchor = resolve_task_commit_receipt_sha(repo, anchor).expect("historical anchor");
        let mut task = worker_task("historical");
        task.id = id.into();
        task.status = TaskStatus::AwaitingMerge;
        task.deliverables.factory_branch_anchor = Some(anchor.clone());
        let mut window = window_at(0, "historical delivery replay");
        window.identity = TaskCommitIdentity { superseded_commits: Vec::new(), approved_merge_parents: Vec::new(), start_base: None, task_id: Some(id.into()), known_commits: vec![anchor.clone()] };
        let outcome = anchored_delivery_content_gate(&task, repo, &anchor, target,
            Some(&window), &window.identity, None, None);
        eprintln!("historical replay {id} anchor={anchor} target={target}: {outcome:?}");
        if id == "cas-d636" {
            let reviewed = anchored_delivery_content_gate(&task, repo, &anchor, target,
                Some(&window), &window.identity, None,
                Some("reviewed-drop: d18d4a824e -- cas-a355's audited timeout resolution intentionally supersedes the delivered journey"));
            eprintln!("historical replay {id} reviewed-drop=d18d4a824e: {reviewed:?}");
            let only_journey = matches!(&outcome, Some(MergeStateGateOutcome::Reject(message))
                if message.lines().any(|line| line == "Dropped path(s): hub-web/e2e/journeys/network-switch.journey.ts"));
            if !only_journey || !matches!(reviewed, Some(MergeStateGateOutcome::ProceedWithNote(_))) {
                failures.push(format!("{id}: without receipt={outcome:?}; reviewed={reviewed:?}"));
            }
        } else if outcome.is_some() {
            failures.push(format!("{id}: {outcome:?}"));
        }
    }
    assert!(failures.is_empty(), "historical delivery failures:\n{}", failures.join("\n"));
}

/// cas-baf7 (cas-06e9 shape): two Commander tasks each commit source plus
/// a rebuilt `hub-web/dist` bundle. The second integration resolves the
/// bundle conflict by rebuilding dist from the merged source, so neither
/// branch's minified line survives verbatim. Both deliveries close on their
/// present source. A delivery whose source the integration dropped, or one
/// that delivered only bundle output, is still refused.
#[test]
fn rebuilt_dist_bundle_does_not_drop_source_deliveries_cas_baf7() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    std::fs::create_dir_all(p.join("hub-web/src")).unwrap();
    std::fs::create_dir_all(p.join("hub-web/dist")).unwrap();
    std::fs::write(p.join("hub-web/src/a.ts"), "export const a = 0;\n").unwrap();
    std::fs::write(p.join("hub-web/src/b.ts"), "export const b = 0;\n").unwrap();
    std::fs::write(p.join("hub-web/dist/app.js"), "var bundle=\"a0b0\";\n").unwrap();
    git(p, &["add", "hub-web"]);
    git(p, &["commit", "-q", "-m", "build: seed Commander"]);
    let delivery = |branch: &str, source: &str, line: &str, bundle: &str| {
        git(p, &["checkout", "-q", "-B", branch, "main"]);
        std::fs::write(p.join(source), line).unwrap();
        std::fs::write(p.join("hub-web/dist/app.js"), bundle).unwrap();
        git(p, &["add", "hub-web"]);
        git(p, &["commit", "-q", "-m", &format!("feat: {source} with rebuilt bundle")]);
        rev_parse_local(p, "HEAD")
    };
    let worker = delivery(
        "factory/worker",
        "hub-web/src/a.ts",
        "export const a = 1;\n",
        "var bundle=\"a1b0\";\n",
    );
    let other = delivery(
        "factory/other",
        "hub-web/src/b.ts",
        "export const b = 1;\n",
        "var bundle=\"a0b1\";\n",
    );
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/other", "-m", "merge other"]);
    // The bundle conflicts; the supervisor rebuilds dist from merged source.
    let _ = git_command(p, &["merge", "--no-ff", "--no-commit", "factory/worker"]).status();
    std::fs::write(p.join("hub-web/dist/app.js"), "var bundle=\"a1b1\";\n").unwrap();
    git(p, &["add", "hub-web/dist/app.js"]);
    git(p, &["commit", "-q", "--no-edit", "-m", "merge worker; rebuild Commander bundle"]);

    for (assignee, anchor) in [("worker", &worker), ("other", &other)] {
        let mut task = worker_task(assignee);
        task.status = TaskStatus::AwaitingMerge;
        task.deliverables.factory_branch_anchor = Some(anchor.clone());
        let outcome = run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p);
        match outcome {
            MergeStateGateOutcome::ProceedWithNote(note) => assert!(
                note.contains("regenerated build artifact path(s) hub-web/dist/app.js")
                    && note.contains("hub-web/src/")
                    || assignee == "other",
                "{note}"
            ),
            // The first integration's bundle was evolved by a later
            // first-parent commit, which the gate already accepts.
            MergeStateGateOutcome::Proceed if assignee == "other" => {}
            other => panic!("{assignee}: a rebuilt bundle must not drop source delivery: {other:?}"),
        }
    }

    // The integration also discarded this delivery's source: still dropped.
    let lost = delivery(
        "factory/lost",
        "hub-web/src/a.ts",
        "export const a = 2;\n",
        "var bundle=\"a2b1\";\n",
    );
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "-s", "ours", "factory/lost", "-m", "merge lost (dropped)"]);
    let mut task = worker_task("lost");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(lost);
    match run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p) {
        MergeStateGateOutcome::Reject(message) => {
            assert!(message.contains("DELIVERY CONTENT DROPPED"), "{message}");
            assert!(message.contains("hub-web/src/a.ts"), "{message}");
        }
        other => panic!("dropped source must still be refused: {other:?}"),
    }

    // A bundle-only delivery has no source to prove: still dropped.
    git(p, &["checkout", "-q", "-B", "factory/bundle", "main"]);
    std::fs::write(p.join("hub-web/dist/app.js"), "var bundle=\"hand-edited\";\n").unwrap();
    git(p, &["add", "hub-web/dist/app.js"]);
    git(p, &["commit", "-q", "-m", "build: hand-edited bundle"]);
    let bundle = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "-s", "ours", "factory/bundle", "-m", "merge bundle (dropped)"]);
    let mut task = worker_task("bundle");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(bundle);
    match run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p) {
        MergeStateGateOutcome::Reject(message) => {
            assert!(message.contains("DELIVERY CONTENT DROPPED"), "{message}")
        }
        other => panic!("a bundle-only drop has no source proof: {other:?}"),
    }
}

#[test]
fn reviewed_drop_ignores_regenerated_chunks_beside_dropped_source_cas_47c2c() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    std::fs::create_dir_all(p.join("hub-web/src")).unwrap();
    std::fs::create_dir_all(p.join("hub-web/dist")).unwrap();
    std::fs::write(p.join("hub-web/src/a.ts"), "export const a = 0;\n").unwrap();
    git(p, &["add", "hub-web"]);
    git(p, &["commit", "-q", "-m", "build: seed Commander"]);
    git(p, &["checkout", "-q", "-B", "factory/worker", "main"]);
    std::fs::write(p.join("hub-web/src/a.ts"), "export const a = 1;\n").unwrap();
    std::fs::write(p.join("hub-web/dist/chunk-OLD.js"), "var a=1;\n").unwrap();
    std::fs::create_dir_all(p.join(".codex/agents")).unwrap();
    std::fs::write(p.join(".codex/agents/task-verifier.toml"), "name = \"projection\"\n").unwrap();
    git(p, &["add", "hub-web", ".codex"]);
    git(p, &["commit", "-q", "-m", "cas-test1: a with its bundle chunk and generated projection"]);
    let anchor = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "-s", "ours", "factory/worker", "-m", "merge (dropped)"]);
    std::fs::write(p.join("hub-web/src/a.ts"), "export const a = 2;\n").unwrap();
    git(p, &["add", "hub-web"]);
    git(p, &["commit", "-q", "-m", "feat: a moves past the delivery"]);
    let superseding = rev_parse_local(p, "HEAD");

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor);
    let req = base_req(&task.id);
    let judge = |reason: Option<String>| {
        let mut window = window_at(0, "cas-47c2c");
        window.identity.task_id = Some(task.id.clone());
        window.supervisor_override_reason = reason;
        run_factory_branch_merge_gate_with_attribution(
            &task, &req, "main", p,
            TaskCommitAttribution { receipt: None, window: Some(&window) },
        )
    };

    match judge(None) {
        MergeStateGateOutcome::Reject(message) => {
            assert!(message.lines().any(|line| line == "Dropped path(s): hub-web/src/a.ts"), "{message}");
            assert!(!message.contains("chunk-OLD") && !message.contains("task-verifier.toml"), "{message}");
        }
        other => panic!("dropped source must be refused without a review: {other:?}"),
    }
    match judge(Some(format!("reviewed-drop: {superseding} -- a.ts moved on"))) {
        MergeStateGateOutcome::ProceedWithNote(note) => {
            assert!(note.contains(&superseding) && note.contains("2 regenerated build artifact path(s)"), "{note}");
        }
        other => panic!("a review of the source alone must cover the delivery: {other:?}"),
    }
}

/// The final delivery may be only the bundle, or a source-only sync
/// merge. worktree_merge keeps target dist, then regenerates it separately.
#[test]
fn delivery_evolution_accepts_worktree_merge_regenerated_dist_cas_c765() {
    for (sync_tip, dropped_source, provenance) in [
        (false, false, true),
        (true, false, true),
        (false, true, true),
        (false, false, false),
    ] {
        let dir = init_factory_repo("worker");
        let p = dir.path();
        let source = "hub-web/src/main.ts";
        let dist = "hub-web/dist/app.js";
        std::fs::create_dir_all(p.join("hub-web/src")).unwrap();
        std::fs::create_dir_all(p.join("hub-web/dist")).unwrap();
        git(p, &["checkout", "main"]);
        f2eb_commit(p, source, "base();\n", "seed source");
        f2eb_commit(p, dist, "bundle(0);\n", "seed dist");
        git(p, &["checkout", "-B", "factory/worker", "main"]);
        f2eb_commit(
            p,
            source,
            "base();\ndelivered();\n",
            "feat(cas-test1): source",
        );
        let mut anchor = f2eb_commit(p, dist, "bundle(1);\n", "build(cas-test1): dist");
        git(p, &["checkout", "main"]);
        f2eb_commit(p, "sibling.txt", "sibling\n", "sibling delivery");
        if sync_tip {
            git(p, &["checkout", "factory/worker"]);
            git(
                p,
                &["merge", "--no-ff", "main", "-m", "sync sources (cas-test1)"],
            );
            anchor = head_sha(p);
            git(p, &["checkout", "main"]);
        }
        // Model merge=cas-generated keeping the target bundle, while
        // all task source is integrated in the merge's tree.
        git(
            p,
            &[
                "merge",
                "--no-ff",
                "--no-commit",
                "-s",
                "ours",
                "factory/worker",
            ],
        );
        std::fs::write(
            p.join(source),
            if dropped_source {
                "base();\n"
            } else {
                "base();\ndelivered();\n"
            },
        )
        .unwrap();
        git(p, &["add", source]);
        git(p, &["commit", "-qm", "merge worker sources"]);
        let merge = head_sha(p);
        let mut task = worker_task("worker");
        task.status = TaskStatus::AwaitingMerge;
        task.deliverables.factory_branch_anchor = Some(anchor.clone());
        let req = base_req(&task.id);
        // A source-only integration without the rebuild still refuses.
        if !sync_tip {
            assert!(matches!(
                run_factory_branch_merge_gate(&task, &req, "main", p),
                MergeStateGateOutcome::Reject(_)
            ));
        }
        let subject = "build(hub-web): regenerate dist from merged sources";
        let message = if provenance {
            format!(
                "{subject}\n\nRebuilt by scripts/regenerate-generated-artifacts.sh after merging {} (cas-0c988).",
                &merge[..9]
            )
        } else {
            subject.to_string()
        };
        let regeneration = f2eb_commit(p, dist, "bundle(merged);\n", &message);
        let outcome = run_factory_branch_merge_gate(&task, &req, "main", p);
        if dropped_source || !provenance {
            assert!(
                matches!(outcome, MergeStateGateOutcome::Reject(_)),
                "{outcome:?}"
            );
            continue;
        }
        // pin: close audit must name the actual regeneration commit and proven source path.
        assert!(
            matches!(&outcome, MergeStateGateOutcome::ProceedWithNote(note)
                if note.contains(&regeneration) && note.contains(source)),
            "{outcome:?}"
        );
        let row = collect_epic_branch_statuses(&[task.clone()], "main", p).remove(0);
        assert!(!row.blocks_epic_close(), "{row:?}");
        let receipt =
            validate_task_commit_receipt(p, &anchor, "main", &window_at(0, "regenerated delivery"))
                .unwrap();
        if !sync_tip {
            assert!(receipt.contains(&regeneration), "{receipt}");
        }
        // A later sibling rebuild must still credit the earlier delivery.
        git(p, &["checkout", "-b", "sibling"]);
        f2eb_commit(p, "sibling.txt", "updated sibling\n", "sibling update");
        git(p, &["checkout", "main"]);
        git(
            p,
            &["merge", "--no-ff", "sibling", "-m", "merge later sibling"],
        );
        let later_merge = head_sha(p);
        let later = f2eb_commit(
            p,
            dist,
            "bundle(later);\n",
            &format!(
                "{subject}\n\nRebuilt by scripts/regenerate-generated-artifacts.sh after merging {} (cas-0c988).",
                &later_merge[..9]
            ),
        );
        let outcome = run_factory_branch_merge_gate(&task, &req, "main", p);
        assert!(
            matches!(&outcome, MergeStateGateOutcome::ProceedWithNote(note) if note.contains(&later)),
            "{outcome:?}"
        );
        // A dist-only handoff cannot borrow an older rebuild's authority
        // for a subsequent manual deletion.
        if !sync_tip {
            git(p, &["rm", dist]);
            git(p, &["commit", "-qm", "remove dist"]);
            assert!(matches!(
                run_factory_branch_merge_gate(&task, &req, "main", p),
                MergeStateGateOutcome::Reject(_)
            ));
        }
    }
}

fn f2eb_commit(p: &std::path::Path, path: &str, content: &str, message: &str) -> String {
    std::fs::write(p.join(path), content).unwrap();
    git(p, &["add", path]);
    git(p, &["commit", "-q", "-m", message]);
    rev_parse_local(p, "HEAD")
}

fn f2eb_stat(p: &std::path::Path, receipt: &str) -> String {
    let mut window = window_at(0, "cas-f2eb fixture");
    window.identity = TaskCommitIdentity {
        superseded_commits: Vec::new(),
        approved_merge_parents: Vec::new(),
        start_base: None,
        task_id: Some("cas-test1".into()),
        known_commits: vec![receipt.to_string()],
    };
    render_close_diff_stat(p, "main", Some(&window), Some(receipt))
}

/// cas-f2eb (landing-merge shape): the lane merges an epic tip carrying
/// another task's work the measured target does not hold yet. The close
/// diff stat attributes only the task's own commits, not the merged-in
/// epic content.
#[test]
fn close_diff_stat_excludes_epic_content_merged_into_the_lane_cas_f2eb() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    f2eb_commit(p, "worker.ts", "export const a = 1;\n", "fix(hub): first change (cas-test1)");
    git(p, &["checkout", "-q", "-b", "epic/newer", "main"]);
    f2eb_commit(p, "other.rs", "fn other() {}\n", "fix(task): another lane's work (cas-6fb6)");
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["merge", "-q", "--no-ff", "epic/newer", "-m", "Merge epic tip into cas-test1 lane"]);
    let receipt =
        f2eb_commit(p, "worker2.ts", "export const b = 2;\n", "fix(hub): QA follow-up (cas-test1)");
    let stat = f2eb_stat(p, &receipt);
    assert!(stat.contains("worker.ts") && stat.contains("worker2.ts"), "{stat}");
    assert!(!stat.contains("other.rs"), "merged-in epic content is not task content: {stat}");
}

/// cas-f2eb (cas-a7e0 shape): a supervisor commit on the target whose
/// subject claims another task, and whose body only tells this task's
/// worker to base on it, is not this task's delivery.
#[test]
fn close_diff_stat_ignores_a_target_commit_claimed_by_another_task_cas_f2eb() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    f2eb_commit(
        p,
        "draft.md",
        "draft\n",
        "chore(epic): stage drafts (cas-6fb6)\n\nWorkers on cas-test1 base on this.",
    );
    git(p, &["checkout", "-q", "-B", "factory/worker", "main"]);
    let receipt =
        f2eb_commit(p, "worker.ts", "export const a = 1;\n", "feat(hub): add one file (cas-test1)");
    let stat = f2eb_stat(p, &receipt);
    assert!(stat.contains("worker.ts"), "{stat}");
    assert!(!stat.contains("draft.md"), "another task's target commit is not task content: {stat}");
}

/// cas-f38ca fixture (the cas-940f shape): the worker's lane branches
/// off an older epic, the epic then lands another task's work on
/// `update.rs` (a commit whose subject claims cas-6fb6 but whose body
/// mentions this task as context, then a follow-up that deletes one of
/// its lines), and the worker merges that newer epic before handing off.
/// Returns the repo, the worker's handoff merge and the task commit.
fn epic_merge_lane_fixture(other_body: &str) -> (TempDir, String) {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let commit = |path: &str, content: &str, message: &str| {
        std::fs::write(p.join(path), content).unwrap();
        git(p, &["add", path]);
        git(p, &["commit", "-q", "-m", message]);
    };
    git(p, &["checkout", "-q", "main"]);
    commit("update.rs", "fn update() {\n    old();\n}\n", "seed update.rs");
    git(p, &["checkout", "-q", "-B", "factory/worker", "main"]);
    commit("worker.ts", "export const kept = 1;\n", "fix(hub): keep recorded times (cas-test1)");
    git(p, &["checkout", "-q", "-b", "factory/other", "main"]);
    commit(
        "update.rs",
        "fn update() {\n    moved();\n    refused();\n}\n",
        &format!("fix(task): re-parenting moves a target (cas-6fb6)\n\n{other_body}"),
    );
    commit(
        "update.rs",
        "fn update() {\n    moved();\n}\n",
        "test(task): parked re-parent refusals per path (cas-6fb6)",
    );
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/other", "-m", "Merge branch 'factory/other-cas-6fb6'"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["merge", "-q", "--no-ff", "main", "-m", "merge: retain reviewed fix and sync epic (cas-test1)"]);
    let handoff = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);
    (dir, handoff)
}

/// cas-f38ca: content the lane received from the epic through a merge is
/// not this task's delivery. `update.rs` is byte-identical on the anchor
/// and the target, the task never changed it, and a foreign commit's
/// contextual mention of the task does not make its lines the task's.
#[test]
fn epic_content_merged_into_the_lane_is_not_dropped_delivery_cas_f38ca() {
    let (dir, handoff) = epic_merge_lane_fixture("Context: dep_add no longer strands cas-test1.");
    let p = dir.path();
    git(p, &["merge", "-q", "--no-ff", "factory/worker", "-m", "Merge branch 'factory/worker'"]);
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(handoff);
    match run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p) {
        MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_) => {}
        other => panic!("epic content merged into the lane is not a dropped delivery: {other:?}"),
    }
}

/// cas-f38ca: the same shape still refuses an integration that discarded
/// the task's own delivery, and names only the task's path.
#[test]
fn epic_merge_lane_still_rejects_a_discarded_delivery_cas_f38ca() {
    let (dir, handoff) = epic_merge_lane_fixture("Context: dep_add no longer strands cas-test1.");
    let p = dir.path();
    git(p, &["merge", "-q", "--no-ff", "-s", "ours", "factory/worker", "-m", "Merge branch 'factory/worker' (dropped)"]);
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(handoff);
    match run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p) {
        MergeStateGateOutcome::Reject(message) => {
            assert!(message.contains("DELIVERY CONTENT DROPPED"), "{message}");
            assert!(message.contains("worker.ts"), "{message}");
            assert!(!message.contains("update.rs"), "{message}");
        }
        other => panic!("a discarded delivery must still be refused: {other:?}"),
    }
}

/// cas-f38ca: a path still attributed to the task (a commit with no task
/// claim of its own in the subject, mentioning only this task) whose
/// delivered blob is byte-identical on the target is present, not dropped.
#[test]
fn byte_identical_delivered_path_is_present_on_target_cas_f38ca() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(p.join("update.rs"), "keep();\n").unwrap();
    git(p, &["add", "update.rs"]);
    git(p, &["commit", "-q", "-m", "seed update.rs"]);
    git(p, &["branch", "-f", "main", "HEAD"]);
    std::fs::write(p.join("worker.ts"), "export const kept = 1;\n").unwrap();
    git(p, &["add", "worker.ts"]);
    git(p, &["commit", "-q", "-m", "fix(hub): worker change (cas-test1)"]);
    git(p, &["checkout", "-q", "-b", "factory/other", "main"]);
    std::fs::write(p.join("update.rs"), "keep();\nadded();\nremoved();\n").unwrap();
    git(p, &["add", "update.rs"]);
    git(p, &["commit", "-q", "-m", "chore: shared helper\n\nUnblocks cas-test1."]);
    std::fs::write(p.join("update.rs"), "keep();\nadded();\n").unwrap();
    git(p, &["add", "update.rs"]);
    git(p, &["commit", "-q", "-m", "chore: trim helper"]);
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/other", "-m", "Merge branch 'factory/other'"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["merge", "-q", "--no-ff", "main", "-m", "merge: sync epic (cas-test1)"]);
    let handoff = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker", "-m", "Merge branch 'factory/worker'"]);
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(handoff);
    match run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p) {
        MergeStateGateOutcome::Proceed => {}
        MergeStateGateOutcome::ProceedWithNote(note) => {
            assert!(!note.contains("regenerated build artifact"), "{note}")
        }
        other => panic!("a byte-identical delivered path is not dropped: {other:?}"),
    }
}

/// GH #1989: path history cannot report a loss when the authored final
/// snapshot is byte-identical on the target, even after a dropping merge.
#[test]
fn byte_identical_target_restoration_is_present_gh1989() {
    let dir = init_factory_repo("worker");
    let repo = dir.path();
    std::fs::write(repo.join("own.ts"), "export const delivered = 1;\n").unwrap();
    git(repo, &["add", "own.ts"]);
    git(repo, &["commit", "-qm", "fix(cas-test1): delivered snapshot"]);
    let anchor = rev_parse_local(repo, "HEAD");
    git(repo, &["checkout", "-q", "main"]);
    git(repo, &["merge", "-q", "--no-ff", "-s", "ours", "factory/worker", "-m", "integrate without content"]);
    std::fs::write(repo.join("own.ts"), "export const delivered = 1;\n").unwrap();
    git(repo, &["add", "own.ts"]);
    git(repo, &["commit", "-qm", "chore: restore final snapshot"]);
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor.clone());
    assert_eq!(tree_path_blob(repo, &anchor, "own.ts"), tree_path_blob(repo, "main", "own.ts"));
    assert!(matches!(run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", repo),
        MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_)));
}

/// cas-f38ca: byte identity alone never clears a delivery the task itself
/// reverted; the anchor and target both lack the file, exactly as the
/// task's base did, so the delivery is still refused (cas-0930).
#[test]
fn reverted_delivery_identical_to_base_still_rejects_cas_f38ca() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(p.join("copy.txt"), "delivery\n").unwrap();
    git(p, &["add", "copy.txt"]);
    git(p, &["commit", "-q", "-m", "feat: delivery (cas-test1)"]);
    let delivery = rev_parse_local(p, "HEAD");
    git(p, &["revert", "--no-edit", &delivery]);
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("target.rs"), "target();\n").unwrap();
    git(p, &["add", "target.rs"]);
    git(p, &["commit", "-q", "-m", "advance target"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["merge", "-q", "--no-ff", "main", "-m", "sync target (cas-test1)"]);
    let handoff = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker", "-m", "integrate"]);
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(handoff);
    match run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p) {
        MergeStateGateOutcome::Reject(message) => {
            assert!(message.contains("copy.txt"), "{message}")
        }
        other => panic!("a reverted delivery must still be refused: {other:?}"),
    }
}

/// cas-3f8c: a real drop still rejects, and the refusal now names the
/// delivered lines the target lacks. The earlier hunk survives the same
/// task's later commit, but the integration discarded the delivery.
#[test]
fn a_real_drop_still_rejects_and_names_the_missing_lines_cas_3f8c() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(p.join("main.ts"), "export const keep = 1;\n").unwrap();
    git(p, &["add", "main.ts"]);
    git(p, &["commit", "-q", "-m", "feat(cas-test1): keep"]);
    std::fs::write(
        p.join("main.ts"),
        "export const keep = 1;\nexport const other = 2;\n",
    )
    .unwrap();
    git(p, &["add", "main.ts"]);
    git(p, &["commit", "-q", "-m", "feat(cas-test1): other"]);
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("target-only.rs"), "// target-only\n").unwrap();
    git(p, &["add", "target-only.rs"]);
    git(p, &["commit", "-q", "-m", "chore: advance target"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "main",
            "-m",
            "Merge branch 'main' into factory/worker",
        ],
    );
    let worker_tip = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);
    // The integration keeps the target's tree: the delivery is lost.
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-s",
            "ours",
            "factory/worker",
            "-m",
            "merge worker delivery (resolution dropped it)",
        ],
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(worker_tip);
    let req = base_req(&task.id);
    let MergeStateGateOutcome::Reject(message) =
        run_factory_branch_merge_gate(&task, &req, "main", p)
    else {
        panic!("a delivery the integration discarded must still be rejected");
    };
    assert!(message.contains("DELIVERY CONTENT DROPPED"), "{message}");
    assert!(message.contains("main.ts"), "{message}");
    assert!(message.contains("`export const keep = 1;`"), "{message}");
}

/// cas-0424 fixture, the cas-5459 shape: a lane rewrites `merge.txt` in two
/// task commits (the second takes the first's replaced line back to its
/// base text), then syncs `main`, whose own commit also touched the file,
/// so a sync merge changed the path. Returns the repo on `main` and the
/// lane's tip.
fn lane_rewrote_file_then_synced_main() -> (TempDir, String) {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let edit = |changes: &[(&str, &str)], message: &str| {
        let mut text = std::fs::read_to_string(p.join("merge.txt")).unwrap();
        for (from, to) in changes {
            assert!(text.contains(from), "{from:?} missing from merge.txt");
            text = text.replacen(from, to, 1);
        }
        std::fs::write(p.join("merge.txt"), text).unwrap();
        git(p, &["commit", "-q", "-a", "-m", message]);
    };
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(
        p.join("merge.txt"),
        "struct Receipt {\n    kind: Kind,\n}\n\nfn finish() {\n    if interrupted {\n        result = interrupted();\n    } else if let Some(q) = &queued\n        && record(root, q)\n    {\n        result = Ok(answer(q));\n    }\n    done();\n}\n\nfn tail() {\n    end();\n}\n",
    )
    .unwrap();
    git(p, &["add", "merge.txt"]);
    git(p, &["commit", "-q", "-m", "seed merge.txt"]);
    git(p, &["checkout", "-q", "-B", "factory/worker", "main"]);
    edit(
        &[
            ("    kind: Kind,\n}", "    kind: Kind,\n    allow: bool,\n}"),
            ("&& record(root, q)", "&& record(root, q, allow)"),
        ],
        "feat(cas-test1): carry allow through the receipt",
    );
    edit(
        &[
            ("&& record(root, q, allow)", "&& record(root, q)"),
            ("    if interrupted {", "    let held = queued.is_some();\n    if interrupted {"),
        ],
        "fix(cas-test1): hold on the verdict instead",
    );
    git(p, &["checkout", "-q", "main"]);
    edit(&[("    end();\n", "    end();\n    flush();\n")], "fix(cas-other): flush at the end");
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["merge", "-q", "--no-ff", "main", "-m", "sync main (cas-test1)"]);
    let anchor = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);
    (dir, anchor)
}

/// cas-0424: a commit that landed on `main` after the lane's last sync,
/// and only added a line beside the delivered hunks, left every delivered
/// line in place. The anchor's own patch still reverse-applies on the
/// target, so G-56 must not call the file dropped (cas-5459, cas-30c2).
#[test]
fn a_later_merge_that_only_extended_a_delivered_file_is_not_a_drop_cas_0424() {
    let (dir, anchor) = lane_rewrote_file_then_synced_main();
    let p = dir.path();
    std::fs::write(
        p.join("merge.txt"),
        std::fs::read_to_string(p.join("merge.txt"))
            .unwrap()
            .replacen("        result = Ok(answer(q));\n", "        result = Ok(answer(q));\n        notify(q);\n", 1),
    )
    .unwrap();
    git(p, &["commit", "-q", "-a", "-m", "fix(cas-later): notify once queued"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker", "-m", "Merge branch 'factory/worker'"]);
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor);
    match run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p) {
        MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_) => {}
        other => panic!("a delivered file a later merge only extended is not dropped: {other:?}"),
    }
}

/// cas-0424: the same delivery whose hunk the target then really reverted
/// no longer reverse-applies, so G-56 still names the file.
#[test]
fn a_delivered_hunk_the_target_reverted_still_rejects_cas_0424() {
    let (dir, anchor) = lane_rewrote_file_then_synced_main();
    let p = dir.path();
    git(p, &["merge", "-q", "--no-ff", "factory/worker", "-m", "Merge branch 'factory/worker'"]);
    std::fs::write(
        p.join("merge.txt"),
        std::fs::read_to_string(p.join("merge.txt"))
            .unwrap()
            .replacen("    let held = queued.is_some();\n", "", 1),
    )
    .unwrap();
    git(p, &["commit", "-q", "-a", "-m", "chore: drop the held flag"]);
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor);
    let MergeStateGateOutcome::Reject(message) =
        run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p)
    else {
        panic!("a delivered hunk the target reverted must still be rejected");
    };
    assert!(message.contains("DELIVERY CONTENT DROPPED"), "{message}");
    assert!(message.contains("merge.txt"), "{message}");
}

/// A target-sync merge with no task-attributed content must remain
/// fail-closed; the presence of a merge commit alone is not delivery.
#[test]
fn merge_tip_without_task_content_still_rejects_delivery_cas_f7c8() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("target.rs"), "// current target\n").unwrap();
    git(p, &["add", "target.rs"]);
    git(p, &["commit", "-q", "-m", "advance integration target"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    std::fs::write(p.join("target.rs"), "// current target\n").unwrap();
    git(p, &["add", "target.rs"]);
    git(p, &["commit", "-q", "-m", "sync integration target"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "main",
            "-m",
            "sync current integration target",
        ],
    );
    let merge_tip = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "factory/worker",
            "-m",
            "merge worker delivery",
        ],
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(merge_tip);
    let req = base_req(&task.id);
    match run_factory_branch_merge_gate(&task, &req, "main", p) {
        MergeStateGateOutcome::Reject(message) => {
            assert!(
                message.contains("DELIVERY CONTENT UNVERIFIABLE"),
                "{message}"
            );
        }
        other => panic!("an empty target-sync delivery must reject, got {other:?}"),
    }
    let window = window_at(0, "task work cycle");
    assert!(matches!(
        run_factory_branch_merge_gate_with_attribution(
            &task,
            &req,
            "main",
            p,
            TaskCommitAttribution {
                receipt: None,
                window: Some(&window),
            },
        ),
        MergeStateGateOutcome::Reject(_)
    ));
}

/// cas-f0a6 fixture: `epic` carries a merged worker anchor that touched
/// only `hub.ts`; `main` then changed `view.snap`, and the epic synced
/// main afterwards. The supervisor checkout sits on `main`. Returns
/// (dir, anchor).
fn merged_anchor_with_foreign_snapshot_change() -> (TempDir, String) {
    let dir = init_factory_repo_with_parent("worker", "main");
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("view.snap"), "v1\n").unwrap();
    git(p, &["add", "view.snap"]);
    git(p, &["commit", "-q", "-m", "seed snapshot"]);
    git(p, &["checkout", "-q", "-b", "epic"]);
    git(p, &["checkout", "-q", "-B", "factory/worker", "epic"]);
    std::fs::write(p.join("hub.ts"), "export const hub = 1;\n").unwrap();
    git(p, &["add", "hub.ts"]);
    git(p, &["commit", "-q", "-m", "feat: hub (cas-test1)"]);
    let anchor = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "epic"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker", "-m", "merge worker"]);
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("view.snap"), "v2\n").unwrap();
    git(p, &["add", "view.snap"]);
    git(p, &["commit", "-q", "-m", "unrelated snapshot update on main"]);
    git(p, &["checkout", "-q", "epic"]);
    git(p, &["merge", "-q", "--no-ff", "main", "-m", "sync main"]);
    git(p, &["checkout", "-q", "main"]);
    (dir, anchor)
}

/// cas-f0a6: closing a merged anchor without commit_receipt used to pair
/// the anchor with `merge-base(checkout HEAD, target)` and, with no
/// attributed paths, demand approval for main's unrelated snapshot change.
#[test]
fn merged_anchor_close_ignores_foreign_snapshot_change_cas_f0a6() {
    let (dir, anchor) = merged_anchor_with_foreign_snapshot_change();
    let p = dir.path();

    // The old range really did sweep in the foreign snapshot, backwards.
    let old_base = git_merge_base(p, "HEAD", "epic").expect("merge base");
    assert!(
        snapshot_approval::rejection(p, Some(&old_base), Some(&anchor), &[], "", "cas-test1", "mcp__cas__")
            .is_some_and(|error| error.contains("view.snap")),
        "fixture must reproduce the false SNAPSHOT APPROVAL REQUIRED"
    );

    // Attribution now walks the merged anchor, not the checkout HEAD.
    let mut window = window_at(0, "task work cycle");
    window.supervisor_override_reason = Some("supervisor close of merged anchor".into());
    let paths = task_attribution::paths(p, "epic", &window, Some(&anchor))
        .expect("anchor attribution");
    assert_eq!(paths, vec!["hub.ts".to_string()]);
    let base = task_attribution::delivery_base(p, "epic", &window, Some(&anchor));
    let range = snapshot_gate_range(p, "epic", base.as_deref(), Some(&anchor), false, true)
        .expect("code delivery is gated");
    assert_eq!(
        snapshot_approval::rejection(p, range.base.as_deref(), range.tip.as_deref(), &paths, "", "cas-test1", "mcp__cas__"),
        None
    );

    // Even with no attribution at all, a merged tip adds nothing beyond
    // its target, so there is nothing unattributed to approve.
    let range = snapshot_gate_range(p, "epic", None, Some(&anchor), false, true)
        .expect("code delivery is gated");
    assert_eq!(range.base.as_deref(), Some(anchor.as_str()));
    assert_eq!(
        snapshot_approval::rejection(p, range.base.as_deref(), range.tip.as_deref(), &[], "", "cas-test1", "mcp__cas__"),
        None
    );
}

/// cas-f0a6: the fix must not hide a snapshot the delivery really changed,
/// whether attributed or measured from an unmerged tip; a no-code task
/// with no attributed paths is not gated at all.
#[test]
fn snapshot_change_in_delivery_still_requires_approval_cas_f0a6() {
    let (dir, _) = merged_anchor_with_foreign_snapshot_change();
    let p = dir.path();
    git(p, &["checkout", "-q", "-B", "factory/snapper", "epic"]);
    std::fs::write(p.join("view.snap"), "v3\n").unwrap();
    git(p, &["add", "view.snap"]);
    git(p, &["commit", "-q", "-m", "feat: regenerate view (cas-test1)"]);
    let tip = rev_parse_local(p, "HEAD");

    // Unmerged tip, no attribution: its own range carries the snapshot.
    let range = snapshot_gate_range(p, "epic", None, Some(&tip), false, true).unwrap();
    let error = snapshot_approval::rejection(p, range.base.as_deref(), range.tip.as_deref(), &[], "", "cas-test1", "mcp__cas__")
        .expect("an unapproved snapshot change must be refused");
    assert!(error.contains("view.snap"), "{error}");

    // Merged anchor attributed through the anchor receipt: still gated.
    git(p, &["checkout", "-q", "epic"]);
    git(p, &["merge", "-q", "--no-ff", "factory/snapper", "-m", "merge snapper"]);
    let mut window = window_at(0, "task work cycle");
    window.supervisor_override_reason = Some("supervisor close of merged anchor".into());
    let paths = task_attribution::paths(p, "epic", &window, Some(&tip)).unwrap();
    assert_eq!(paths, vec!["view.snap".to_string()]);
    let base = task_attribution::delivery_base(p, "epic", &window, Some(&tip));
    let range = snapshot_gate_range(p, "epic", base.as_deref(), Some(&tip), false, true).unwrap();
    let error = snapshot_approval::rejection(p, range.base.as_deref(), range.tip.as_deref(), &paths, "", "cas-test1", "mcp__cas__")
        .expect("a merged anchor that changed a snapshot still needs approval");
    assert!(error.contains("view.snap"), "{error}");

}

/// cas-f0a6 (cas-5c7a repro): a no-code close, or a close with no
/// receipt, no merged anchor and no worker checkout, attributes no diff.
/// The supervisor checkout here sits on `epic`, whose snapshot differs
/// from the task's `main` target; the old fallback demanded approval.
#[test]
fn no_code_or_anchorless_close_attributes_no_snapshot_diff_cas_f0a6() {
    let (dir, _) = merged_anchor_with_foreign_snapshot_change();
    let p = dir.path();
    git(p, &["checkout", "-q", "epic"]);
    std::fs::write(p.join("view.snap"), "epic-only\n").unwrap();
    git(p, &["add", "view.snap"]);
    git(p, &["commit", "-q", "-m", "epic snapshot change by another task"]);
    let head = rev_parse_local(p, "HEAD");

    // The old fallback measured the supervisor HEAD against `main`.
    let old_base = git_merge_base(p, "HEAD", "main").expect("merge base");
    assert!(
        snapshot_approval::rejection(p, Some(&old_base), Some(&head), &[], "", "cas-5c7a", "mcp__cas__")
            .is_some_and(|error| error.contains("view.snap")),
        "fixture must reproduce the cas-5c7a false SNAPSHOT APPROVAL REQUIRED"
    );

    // No-code: never gated, even with an attributable-looking base.
    assert_eq!(snapshot_gate_range(p, "main", None, Some(&head), true, true), None);
    assert_eq!(snapshot_gate_range(p, "main", Some(&old_base), Some(&head), true, true), None);
    // Code task closed with no receipt, anchor or worker checkout: the
    // HEAD is not this task's delivery, so nothing is attributed.
    assert_eq!(snapshot_gate_range(p, "main", None, Some(&head), false, false), None);
    assert_eq!(snapshot_gate_range(p, "main", Some(&old_base), Some(&head), false, false), None);
    // The same HEAD as a real task delivery is still gated.
    let range = snapshot_gate_range(p, "main", None, Some(&head), false, true).unwrap();
    assert!(
        snapshot_approval::rejection(p, range.base.as_deref(), range.tip.as_deref(), &[], "", "cas-5c7a", "mcp__cas__")
            .is_some()
    );
}

/// cas-b412 / cas-f2eb: a fix committed inside a merge resolution has no
/// task-attributed non-merge commit, so content proof cannot decide and
/// the close fails closed. A live supervisor's `reviewed-content:` review
/// naming the delivery commit settles it with an audited decision; a
/// review naming an unrelated commit or no commit is refused.
#[test]
fn reviewed_content_settles_undecidable_merge_resolution_delivery_cas_b412() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("target.rs"), "// target\n").unwrap();
    git(p, &["add", "target.rs"]);
    git(p, &["commit", "-q", "-m", "advance integration target"]);
    let unrelated = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["merge", "-q", "--no-ff", "--no-commit", "main"]);
    std::fs::write(p.join("fix.rs"), "// round-2 fix\n").unwrap();
    git(p, &["add", "fix.rs"]);
    git(p, &["commit", "-q", "-m", "merge main; round-2 fix in the resolution"]);
    let merge_tip = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker", "-m", "ship delivery"]);

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(merge_tip.clone());
    let req = base_req(&task.id);
    let gate = |reason: Option<String>| {
        let mut window = window_at(0, "task work cycle");
        window.supervisor_override_reason = reason;
        run_factory_branch_merge_gate_with_attribution(
            &task,
            &req,
            "main",
            p,
            TaskCommitAttribution {
                receipt: None,
                window: Some(&window),
            },
        )
    };

    match gate(None) {
        MergeStateGateOutcome::Reject(message) => {
            assert!(message.contains("DELIVERY CONTENT UNVERIFIABLE"), "{message}");
            assert!(message.contains("reviewed-content:"), "{message}");
        }
        other => panic!("an undecidable delivery must fail closed, got {other:?}"),
    }
    match gate(Some(format!(
        "reviewed-content: {} -- fix.rs is in the merge resolution and on main",
        &merge_tip[..12]
    ))) {
        MergeStateGateOutcome::ProceedWithNote(note) => {
            assert!(note.contains("reviewed delivery content accepted"), "{note}");
            assert!(note.contains(&merge_tip), "{note}");
            assert!(note.contains("fix.rs is in the merge resolution"), "{note}");
        }
        other => panic!("a reviewed merge-resolution delivery must close, got {other:?}"),
    }
    match gate(Some(format!("reviewed-content: {unrelated} -- wrong commit"))) {
        MergeStateGateOutcome::Reject(message) => {
            assert!(message.contains("DELIVERY REVIEW REJECTED"), "{message}");
        }
        other => panic!("a commit outside the delivery must be refused, got {other:?}"),
    }
    match gate(Some("reviewed-content: looked at it, fine".to_string())) {
        MergeStateGateOutcome::Reject(message) => {
            assert!(message.contains("DELIVERY REVIEW REJECTED"), "{message}");
        }
        other => panic!("a narrative without commits must be refused, got {other:?}"),
    }
}

/// GH #1018: the task's unnamed content commit becomes target-reachable
/// after the worker's target-sync merge ships. The recorded merge tip and
/// current work window must still prove its non-merge content.
#[test]
fn shipped_unnamed_content_under_merge_tip_closes_gh_1018() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    commit_file_at(p, "delivered.rs", "// shipped\n", "2026-08-04T12:00:00Z");
    git(p, &["checkout", "-q", "main"]);
    commit_file_at(p, "target.rs", "// target\n", "2026-08-04T12:01:00Z");
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["merge", "-q", "--no-ff", "main", "-m", "sync target"]);
    let merge_tip = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker", "-m", "ship delivery"]);

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(merge_tip);
    let mut window = window_at(1_700_000_000, "task work cycle");
    window.not_before = chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    let req = base_req(&task.id);
    assert!(matches!(
        run_factory_branch_merge_gate_with_attribution(
            &task,
            &req,
            "main",
            p,
            TaskCommitAttribution {
                receipt: None,
                window: Some(&window),
            },
        ),
        MergeStateGateOutcome::Proceed
    ));
}

/// cas-2598: review can require deleting content that was present when a
/// task first parked. Once that descendant lane tip is merged, content
/// proof must evaluate the final tip (whose effect is the deletion), not
/// the historical parked anchor (whose addition is now intentionally
/// absent from both the lane and target trees).
#[test]
fn post_park_review_fix_deletion_closes_cas_2598() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    std::fs::write(
        p.join("generated.pyc"),
        b"review must remove this artifact\n",
    )
    .unwrap();
    git(p, &["add", "generated.pyc"]);
    git(
        p,
        &[
            "commit",
            "-q",
            "-m",
            "feat(cas-2598): accidentally add generated artifact",
        ],
    );
    let parked_anchor = rev_parse_local(p, "HEAD");

    std::fs::remove_file(p.join("generated.pyc")).unwrap();
    git(p, &["add", "generated.pyc"]);
    git(
        p,
        &["commit", "-q", "-m", "fix(cas-2598): apply review deletion"],
    );
    let reviewed_tip = rev_parse_local(p, "HEAD");

    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker"]);

    assert_eq!(
        delivery_content_presence_on_target(p, &parked_anchor, "main"),
        DeliveryContentPresence::Dropped {
            paths: vec!["generated.pyc".to_string()]
        },
        "precondition: the stale park-time anchor misreads the reviewed deletion as dropped"
    );
    assert_eq!(
        delivery_content_presence_on_target(p, &reviewed_tip, "main"),
        DeliveryContentPresence::Present {
            paths: vec!["generated.pyc".to_string()]
        },
        "precondition: the merged lane tip proves the intentional deletion"
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(parked_anchor);
    let req = base_req(&task.id);
    assert!(
        matches!(
            run_factory_branch_merge_gate(&task, &req, "main", p),
            MergeStateGateOutcome::Proceed
        ),
        "an integrated post-park review deletion must not be reported as dropped delivery"
    );
}

/// cas-b278 / GH #324: ancestry survives a later conflicting merge even
/// when that merge's resolution removes the delivery. Both the task close
/// gate and epic_status must inspect the current target tree, refuse the
/// false all-clear, and name the dropped path.
#[test]
// pin: Inspect actual Git-merged fixture content to distinguish a dropped delivery from a legitimate later source refactor.
fn reachable_anchor_with_dropped_content_blocks_close_and_epic_status_cas_b278() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let base = rev_parse_local(p, "main");

    std::fs::write(
        p.join("credits.rs"),
        "pub struct CreditsService;\n\nimpl CreditsService {\n    pub fn restore_cancellation_wiped_promo_grant() {}\n}\n",
    )
    .unwrap();
    git(p, &["add", "credits.rs"]);
    git(
        p,
        &["commit", "-q", "-m", "feat: restore wiped promo grant"],
    );
    let delivery = rev_parse_local(p, "HEAD");

    // A competing branch edits the same base file without the delivery.
    git(p, &["checkout", "-q", "-b", "factory/other", &base]);
    std::fs::write(
        p.join("credits.rs"),
        "pub struct CreditsService;\n\n// competing credits refactor\n",
    )
    .unwrap();
    git(p, &["add", "credits.rs"]);
    git(
        p,
        &["commit", "-q", "-m", "refactor: competing credits work"],
    );

    // Land the delivery first, then merge the competing branch and resolve
    // its conflict by dropping the delivery method — the exact #324 shape.
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker"]);
    let conflict = git_command(p, &["merge", "--no-ff", "factory/other"])
        .status()
        .expect("start conflicting merge");
    assert!(
        !conflict.success(),
        "fixture must produce a real merge conflict"
    );
    std::fs::write(
        p.join("credits.rs"),
        "pub struct CreditsService;\n\n// competing credits refactor\n",
    )
    .unwrap();
    git(p, &["add", "credits.rs"]);
    git(
        p,
        &[
            "commit",
            "-q",
            "-m",
            "merge: resolve credits without restore",
        ],
    );

    assert!(
        git_commit_is_ancestor(p, &delivery, "main"),
        "precondition: reachability remains true forever"
    );
    assert!(
        !std::fs::read_to_string(p.join("credits.rs"))
            .unwrap()
            .contains("restore_cancellation_wiped_promo_grant"),
        "precondition: delivery content is absent from the target tree"
    );
    assert_eq!(
        delivery_content_presence_on_target(p, &delivery, "main"),
        DeliveryContentPresence::Dropped {
            paths: vec!["credits.rs".to_string()]
        }
    );
    assert!(
        commit_is_merged_into_parent(p, &delivery, "main"),
        "topology predicate must remain ancestry-only for established callers"
    );
    assert!(
        !delivery_is_proven_on_parent(p, &delivery, "main", None),
        "delivery authorization must add content proof to topology"
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(delivery);
    let req = base_req(&task.id);
    let close = run_factory_branch_merge_gate(&task, &req, "main", p);
    match close {
        MergeStateGateOutcome::Reject(message) => {
            assert!(message.contains("DELIVERY CONTENT DROPPED"), "{message}");
            assert!(message.contains("credits.rs"), "{message}");
        }
        other => panic!("reachable-but-dropped delivery must reject close, got {other:?}"),
    }

    let rows = collect_epic_branch_statuses(&[task], "main", p);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].dropped_paths, vec!["credits.rs".to_string()]);
    assert_eq!(
        rows[0].unmerged_count, 0,
        "content failure must not fabricate an unmerged commit count"
    );
    let report = render_epic_status_report("cas-epic", "main", &rows);
    assert!(report.contains("content dropped"), "{report}");
    assert!(report.contains("credits.rs"), "{report}");
    assert!(
        !report.contains("All child factory branches are merged"),
        "{report}"
    );
}

/// GH #495: generated shared-schema lanes can resolve a real conflict by
/// regenerating a strict superset at the integration tip. The delivery's
/// blocks remain byte-for-byte present, but another generated block may
/// split the original zero-context hunk. That is evolved delivery, not a
/// conflict resolution that dropped the worker's content.
#[test]
fn superset_conflict_resolution_preserves_delivery_content_gh_495() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(
        p.join("schema.prisma"),
        "generator client {\n  provider = \"prisma-client-js\"\n}\n",
    )
    .unwrap();
    git(p, &["add", "schema.prisma"]);
    git(p, &["commit", "-q", "-m", "chore: seed schema"]);
    git(p, &["branch", "-f", "main", "HEAD"]);
    let base = rev_parse_local(p, "main");

    std::fs::write(
        p.join("schema.prisma"),
        "generator client {\n  provider = \"prisma-client-js\"\n}\n\nmodel DeliveryOne {\n  id Int @id\n}\n\nmodel DeliveryTwo {\n  id Int @id\n}\n",
    )
    .unwrap();
    git(p, &["add", "schema.prisma"]);
    git(p, &["commit", "-q", "-m", "feat: add delivery models"]);
    let delivery = rev_parse_local(p, "HEAD");

    git(p, &["checkout", "-q", "-b", "factory/other", &base]);
    std::fs::write(
        p.join("schema.prisma"),
        "generator client {\n  provider = \"prisma-client-js\"\n}\n\nmodel OtherLane {\n  id Int @id\n}\n",
    )
    .unwrap();
    git(p, &["add", "schema.prisma"]);
    git(p, &["commit", "-q", "-m", "feat: add other model"]);

    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker"]);
    let conflict = git_command(p, &["merge", "--no-ff", "factory/other"])
        .status()
        .expect("start conflicting schema merge");
    assert!(
        !conflict.success(),
        "fixture must produce a real merge conflict"
    );
    std::fs::write(
        p.join("schema.prisma"),
        "generator client {\n  provider = \"prisma-client-js\"\n}\n\nmodel DeliveryOne {\n  id Int @id\n}\n\nmodel RegeneratedSuperset {\n  id Int @id\n}\n\nmodel DeliveryTwo {\n  id Int @id\n}\n\nmodel OtherLane {\n  id Int @id\n}\n",
    )
    .unwrap();
    git(p, &["add", "schema.prisma"]);
    git(
        p,
        &["commit", "-q", "-m", "merge: regenerate schema superset"],
    );

    assert!(git_commit_is_ancestor(p, &delivery, "main"));
    assert_eq!(
        delivery_content_presence_on_target(p, &delivery, "main"),
        DeliveryContentPresence::Present {
            paths: vec!["schema.prisma".to_string()]
        },
        "the generated superset retains both delivery models"
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(delivery);
    let req = base_req(&task.id);
    assert!(matches!(
        run_factory_branch_merge_gate(&task, &req, "main", p),
        MergeStateGateOutcome::Proceed
    ));
}

/// GH #597: reproduce the historical union merge without depending on the
/// cassy repository's own history. The worker delivery is the non-first
/// parent of a manual conflict resolution, and the supervisor follows the
/// merge with a fixup that removes a duplicate import while retaining the
/// delivery's tree effect.
#[test]
fn historical_union_merge_keeps_delivery_content_gh_597() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(
        p.join("exports.rs"),
        "pub use routing::{\n    Alpha, Beta,\n};\n",
    )
    .unwrap();
    std::fs::write(p.join("doctor.rs"), "use crate::factory::Doctor;\n").unwrap();
    git(p, &["add", "exports.rs", "doctor.rs"]);
    git(p, &["commit", "-q", "-m", "chore: seed shared files"]);
    git(p, &["checkout", "-q", "-B", "factory/worker", "main"]);

    std::fs::write(
        p.join("capability.rs"),
        "pub struct CapabilitySnapshot;\npub struct DeliveryProbe;\n",
    )
    .unwrap();
    std::fs::write(
        p.join("exports.rs"),
        "pub use routing::{\n    CapabilitySnapshot,\n    Alpha, DeliveryProbe, Beta,\n};\n",
    )
    .unwrap();
    std::fs::write(
        p.join("doctor.rs"),
        "use crate::capability::{CapabilitySnapshot, DeliveryProbe};\nuse crate::factory::Doctor;\n",
    )
    .unwrap();
    git(p, &["add", "capability.rs", "exports.rs", "doctor.rs"]);
    git(p, &["commit", "-q", "-m", "feat: add capability delivery"]);
    let delivery = rev_parse_local(p, "HEAD");

    git(p, &["checkout", "-q", "-b", "factory/sibling", "main"]);
    std::fs::write(
        p.join("exports.rs"),
        "pub use routing::{\n    Alpha, SiblingProbe, Beta,\n};\n",
    )
    .unwrap();
    std::fs::write(
        p.join("doctor.rs"),
        "use crate::capability::CapabilitySnapshot;\nuse crate::factory::Doctor;\n",
    )
    .unwrap();
    git(p, &["add", "exports.rs", "doctor.rs"]);
    git(p, &["commit", "-q", "-m", "feat: add parallel delivery"]);

    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/sibling"]);
    let conflict = git_command(p, &["merge", "--no-ff", "factory/worker"])
        .status()
        .expect("start supervisor union merge");
    assert!(!conflict.success(), "fixture must produce a merge conflict");
    std::fs::write(
        p.join("exports.rs"),
        "pub use routing::{\n    CapabilitySnapshot,\n    Alpha, DeliveryProbe, SiblingProbe, Beta,\n};\n",
    )
    .unwrap();
    std::fs::write(
        p.join("doctor.rs"),
        "use crate::capability::CapabilitySnapshot;\nuse crate::capability::{CapabilitySnapshot, DeliveryProbe};\nuse crate::factory::Doctor;\n",
    )
    .unwrap();
    git(p, &["add", "exports.rs", "doctor.rs"]);
    git(
        p,
        &["commit", "-q", "-m", "merge: union parallel deliveries"],
    );

    std::fs::write(
        p.join("doctor.rs"),
        "use crate::capability::{CapabilitySnapshot, DeliveryProbe};\nuse crate::factory::Doctor;\n",
    )
    .unwrap();
    git(p, &["add", "doctor.rs"]);
    git(
        p,
        &[
            "commit",
            "-q",
            "-m",
            "fix: remove duplicate capability import",
        ],
    );
    let supervisor_fixup = rev_parse_local(p, "HEAD");

    assert!(git_commit_is_ancestor(p, &delivery, &supervisor_fixup));
    assert_eq!(
        delivery_content_presence_on_target(p, &delivery, &supervisor_fixup),
        DeliveryContentPresence::Present {
            paths: vec![
                "capability.rs".to_string(),
                "doctor.rs".to_string(),
                "exports.rs".to_string(),
            ]
        }
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(delivery);
    let req = base_req(&task.id);
    assert!(matches!(
        run_factory_branch_merge_gate(&task, &req, "main", p),
        MergeStateGateOutcome::Proceed
    ));
}

/// GH #597: two parallel lanes edit the same export-list line. The
/// supervisor resolves the merge by retaining both markers, which makes
/// the delivery line non-contiguous without dropping its symbols. The
/// close gate must accept the resulting union without an override.
#[test]
fn union_merged_parallel_delivery_proceeds_without_override_gh_597() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let base =
        "pub use routing::{\n    Alpha, Beta,\n    Gamma, Delta,\n    Epsilon, Zeta,\n};\n";
    let delivery = "pub use routing::{\n    CAPABILITY_A, CAPABILITY_B,\n    Alpha, DeliveryMarker, Beta,\n    Gamma, Delta,\n    Epsilon, Zeta,\n};\n";
    let sibling = "pub use routing::{\n    Alpha, OtherMarker, Beta,\n    Gamma, Delta,\n    Epsilon, Zeta,\n};\n";
    let union = "pub use routing::{\n    CAPABILITY_A, CAPABILITY_B,\n    Alpha, DeliveryMarker, OtherMarker, Beta,\n    Gamma, Delta,\n    Epsilon, Zeta,\n};\n";

    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("exports.rs"), base).unwrap();
    git(p, &["add", "exports.rs"]);
    git(p, &["commit", "-q", "-m", "chore: seed export list"]);
    git(p, &["checkout", "-q", "-B", "factory/worker", "main"]);

    std::fs::write(p.join("exports.rs"), delivery).unwrap();
    git(p, &["add", "exports.rs"]);
    git(p, &["commit", "-q", "-m", "feat: add delivery export"]);
    let delivery_commit = rev_parse_local(p, "HEAD");

    git(p, &["checkout", "-q", "-b", "factory/sibling", "main"]);
    std::fs::write(p.join("exports.rs"), sibling).unwrap();
    git(p, &["add", "exports.rs"]);
    git(p, &["commit", "-q", "-m", "feat: add sibling export"]);

    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/sibling"]);
    let conflict = git_command(p, &["merge", "--no-ff", "factory/worker"])
        .status()
        .expect("start union merge");
    assert!(!conflict.success(), "fixture must produce a merge conflict");
    std::fs::write(p.join("exports.rs"), union).unwrap();
    git(p, &["add", "exports.rs"]);
    git(p, &["commit", "-q", "-m", "merge: union parallel exports"]);

    assert_eq!(
        delivery_content_presence_on_target(p, &delivery_commit, "main"),
        DeliveryContentPresence::Present {
            paths: vec!["exports.rs".to_string()]
        }
    );
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(delivery_commit);
    let req = base_req(&task.id);
    assert!(matches!(
        run_factory_branch_merge_gate(&task, &req, "main", p),
        MergeStateGateOutcome::Proceed
    ));
}

/// cas-b278 review amendment: reverse-apply failure after an ordinary
/// first-parent commit is intentional evolution, not evidence that a
/// merge resolution discarded the delivery. The close gate must proceed
/// and epic_status must name the superseding commit without asking a
/// worker to resurrect the older implementation.
#[test]
// pin: Inspect actual Git-merged fixture content to distinguish a dropped delivery from a legitimate later source refactor.
fn reachable_anchor_with_later_refactor_proceeds_cas_b278() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    std::fs::write(
        p.join("credits.rs"),
        "pub fn restore_grant() { legacy(); }\n",
    )
    .unwrap();
    git(p, &["add", "credits.rs"]);
    git(p, &["commit", "-q", "-m", "feat: restore grant"]);
    let delivery = rev_parse_local(p, "HEAD");

    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker"]);
    std::fs::write(
        p.join("credits.rs"),
        "pub fn restore_grant() { modern(); }\n",
    )
    .unwrap();
    git(p, &["add", "credits.rs"]);
    git(p, &["commit", "-q", "-m", "refactor: modernize restore"]);
    let refactor = rev_parse_local(p, "HEAD");

    assert!(git_commit_is_ancestor(p, &delivery, "main"));
    assert!(
        std::fs::read_to_string(p.join("credits.rs"))
            .unwrap()
            .contains("restore_grant"),
        "precondition: the delivery remains present in evolved form"
    );
    assert_eq!(
        delivery_content_presence_on_target(p, &delivery, "main"),
        DeliveryContentPresence::Superseded {
            paths: vec!["credits.rs".to_string()],
            commits: vec![refactor.clone()],
        }
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(delivery);
    let req = base_req(&task.id);
    assert!(
        matches!(
            run_factory_branch_merge_gate(&task, &req, "main", p),
            MergeStateGateOutcome::Proceed
        ),
        "an explicitly evolved delivery must not hard-reject close"
    );

    let rows = collect_epic_branch_statuses(&[task], "main", p);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].unmerged_count, 0);
    assert!(rows[0].dropped_paths.is_empty());
    let evolution = rows[0]
        .content_evolution_note
        .as_deref()
        .expect("epic audit row should name intentional evolution");
    assert!(evolution.contains(&refactor), "{evolution}");
    let report = render_epic_status_report("cas-epic", "main", &rows);
    assert!(report.contains("merged (content evolved)"), "{report}");
    assert!(report.contains(&refactor), "{report}");
    assert!(!report.contains("content dropped"), "{report}");
}

/// A normal follow-up PR is commonly represented by a merge commit too.
/// Its side already descends from the delivery, which distinguishes it
/// from the stale competing side in the #324 loss fixture.
#[test]
fn reachable_anchor_with_descendant_refactor_merge_proceeds_cas_b278() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    std::fs::write(
        p.join("credits.rs"),
        "pub fn restore_grant() { legacy(); }\n",
    )
    .unwrap();
    git(p, &["add", "credits.rs"]);
    git(p, &["commit", "-q", "-m", "feat: restore grant"]);
    let delivery = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker"]);

    git(p, &["checkout", "-q", "-b", "factory/refactor"]);
    std::fs::write(
        p.join("credits.rs"),
        "pub fn restore_grant() { modern(); }\n",
    )
    .unwrap();
    git(p, &["add", "credits.rs"]);
    git(p, &["commit", "-q", "-m", "refactor: modernize restore"]);
    let refactor = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/refactor"]);

    assert_eq!(
        delivery_content_presence_on_target(p, &delivery, "main"),
        DeliveryContentPresence::Superseded {
            paths: vec!["credits.rs".to_string()],
            commits: vec![refactor],
        }
    );
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(delivery);
    let req = base_req(&task.id);
    assert!(matches!(
        run_factory_branch_merge_gate(&task, &req, "main", p),
        MergeStateGateOutcome::Proceed
    ));
}

#[test]
fn stale_anchor_that_no_longer_resolves_falls_back_to_branch_head() {
    // If the recorded anchor sha is garbage (e.g. from a rewritten
    // history), the gate must gracefully fall back to the live branch
    // name rather than erroring or silently Proceeding.
    let dir = init_factory_repo("worker");
    std::fs::write(dir.path().join("a.rs"), "// a\n").unwrap();
    git(dir.path(), &["add", "a.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "feat: a"]);

    let mut task = worker_task("worker");
    task.deliverables.factory_branch_anchor =
        Some("0000000000000000000000000000000000dead".to_string());
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", dir.path());
    match out {
        MergeStateGateOutcome::Reject(msg) => {
            assert!(
                msg.contains("1 commit"),
                "must fall back to counting the live branch's 1 stranded commit: {msg}"
            );
        }
        other => panic!("expected Reject via branch-name fallback, got {other:?}"),
    }
}

#[test]
fn no_anchor_recorded_uses_branch_head_unchanged() {
    // First-attempt behavior (no anchor recorded yet) must be byte-for-
    // byte identical to before cas-4b3f: use the live branch HEAD.
    let dir = init_factory_repo("worker");
    std::fs::write(dir.path().join("a.rs"), "// a\n").unwrap();
    git(dir.path(), &["add", "a.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "feat: a"]);

    let task = worker_task("worker"); // deliverables.factory_branch_anchor == None
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", dir.path());
    assert!(
        matches!(out, MergeStateGateOutcome::Reject(_)),
        "no-anchor first attempt must still reject on the real stranded commit, got {out:?}"
    );
}

/// cas-cf64 (P2, anchor freshness): an anchor present on a task whose
/// `status` is NOT `AwaitingMerge` must be ignored — this is a defense-
/// in-depth guard against legacy/corrupt data bypassing the task-store
/// transition invariant. The gate must fall back to the live branch name
/// (first-attempt behavior) rather than trusting a sha that no longer
/// corresponds to "this task is genuinely parked awaiting merge."
#[test]
fn anchor_present_but_status_not_awaiting_merge_is_ignored() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    // Commit + merge into main (this WOULD make the anchor-based check
    // Proceed if the anchor were trusted).
    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: a"]);
    let merged_tip = String::from_utf8(
        crate::bounded_process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(p)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker"]);
    git(p, &["checkout", "-q", "factory/worker"]);

    // Now add a NEW, genuinely unmerged commit — simulating reworked
    // code after some state transition that left a stale anchor
    // pointing at the OLD (already-merged) tip.
    std::fs::write(p.join("b.rs"), "// b, reworked, unmerged\n").unwrap();
    git(p, &["add", "b.rs"]);
    git(p, &["commit", "-q", "-m", "feat: b (reworked, unmerged)"]);

    let mut task = worker_task("worker");
    task.status = TaskStatus::InProgress; // NOT AwaitingMerge
    task.deliverables.factory_branch_anchor = Some(merged_tip);
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Reject(_)),
        "a stale anchor on a non-AwaitingMerge task must be ignored, \
             falling back to the live branch (which has 1 genuinely \
             unmerged commit), got {out:?}"
    );
}

// --- cas-2938: squash-equivalent live-ref convergence -------------------

fn rev_parse_local(dir: &std::path::Path, refname: &str) -> String {
    let out = crate::bounded_process::Command::new("git")
        .args(["rev-parse", refname])
        .current_dir(dir)
        .output()
        .expect("git rev-parse");
    assert!(out.status.success(), "rev-parse {refname} failed");
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    // cas-84b3: callers compare receipts against this independently
    // measured id; a short id would let a truncated receipt pass.
    assert_eq!(sha.len(), 40, "rev-parse {refname} must yield a full commit id: {sha}");
    sha
}

/// Reproduces BUG-awaitingmerge-anchor-squash-merge-2026-07-09.md:
/// park with tip A, squash-merge into parent as B (A is not an ancestor
/// of B), force-align factory tip to B. Historical anchor A still looks
/// stranded; live factory has 0 commits ahead → must Proceed.
#[test]
fn squash_merged_awaiting_merge_with_live_ref_aligned_to_integration_proceeds() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    // Task work as commit A on factory/worker.
    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task A"]);
    let anchor_a = rev_parse_local(p, "HEAD");

    // GitHub-style squash: apply factory tip as a NEW commit B on main
    // that does not have A as an ancestor.
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--squash", "factory/worker"]);
    git(p, &["commit", "-q", "-m", "feat: task A (#683)"]);
    let integration_b = rev_parse_local(p, "HEAD");
    assert_ne!(
        anchor_a, integration_b,
        "precondition: squash must rewrite SHA (A ≠ B)"
    );
    // A is not an ancestor of B after squash.
    let is_ancestor = crate::bounded_process::Command::new("git")
        .args(["merge-base", "--is-ancestor", &anchor_a, &integration_b])
        .current_dir(p)
        .status()
        .expect("merge-base --is-ancestor");
    assert!(
        !is_ancestor.success(),
        "precondition: A must NOT be an ancestor of squash tip B"
    );

    // Worker force-aligns factory/<name> to the integration tip B.
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["reset", "-q", "--hard", &integration_b]);
    assert_eq!(
        rev_parse_local(p, "factory/worker"),
        integration_b,
        "precondition: live factory ref must equal integration tip B"
    );
    assert_eq!(
        count_unmerged_factory_commits(p, "factory/worker", "main"),
        0,
        "precondition: live factory must have 0 commits ahead of main"
    );
    assert_eq!(
        count_unmerged_factory_commits(p, &anchor_a, "main"),
        1,
        "precondition: historical anchor A still looks stranded vs main"
    );

    // Task still AwaitingMerge with park-time anchor A.
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor_a);
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed),
        "squash-integrated + live-ref-aligned AwaitingMerge close must \
             Proceed (cas-2938), got {out:?}"
    );
}

/// Clean squash preserves tip tree: even without force-aligning the
/// factory ref to B, content reachability of A's tree on main must
/// clear the gate (better UX than requiring a manual reset).
#[test]
fn squash_merged_content_equivalent_without_live_ref_align_proceeds() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task A"]);
    let anchor_a = rev_parse_local(p, "HEAD");

    // Squash onto main as B, leave factory/worker at A.
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--squash", "factory/worker"]);
    git(p, &["commit", "-q", "-m", "feat: task A (#683)"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    assert_eq!(
        rev_parse_local(p, "factory/worker"),
        anchor_a,
        "precondition: factory tip still at historical A"
    );
    assert_eq!(
        count_unmerged_factory_commits(p, &anchor_a, "main"),
        1,
        "precondition: ancestry still counts A as stranded"
    );
    assert!(
        commit_tip_tree_reachable_from(p, &anchor_a, "main"),
        "precondition: tip tree of A must be on main after clean squash"
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor_a);
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed),
        "clean squash must clear via tip-tree reachability even without \
             live-ref alignment, got {out:?}"
    );
}

/// cas-2938 + cas-4b3f: after squash of A, a later unmerged task B on the
/// same factory branch must NOT re-strand task A's close — content of A
/// is on main even though live HEAD is ahead with B.
#[test]
fn squash_then_serial_second_task_does_not_restrand_first_close() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    // Task A tip.
    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task A"]);
    let anchor_a = rev_parse_local(p, "HEAD");

    // Squash A onto main as B (A not ancestor of main).
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--squash", "factory/worker"]);
    git(p, &["commit", "-q", "-m", "feat: task A (#683)"]);

    // Align factory to B, then start task B with a new unmerged commit.
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["reset", "-q", "--hard", "main"]);
    std::fs::write(p.join("b.rs"), "// b (task B, unmerged)\n").unwrap();
    git(p, &["add", "b.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task B (unmerged)"]);

    assert_eq!(
        count_unmerged_factory_commits(p, "factory/worker", "main"),
        1,
        "precondition: live factory carries task B's unmerged commit"
    );

    let mut task_a = worker_task("worker");
    task_a.status = TaskStatus::AwaitingMerge;
    task_a.deliverables.factory_branch_anchor = Some(anchor_a);
    let req = base_req(&task_a.id);
    let out = run_factory_branch_merge_gate(&task_a, &req, "main", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed),
        "task A's squash-integrated content must clear close even while \
             task B's later unmerged commits ride on the live factory HEAD, \
             got {out:?}"
    );
}

/// Genuinely unmerged parked work still rejects: anchor A not on main
/// by ancestry or tip tree, live factory still carries A.
#[test]
fn genuinely_unmerged_awaiting_merge_anchor_still_rejects() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    std::fs::write(p.join("a.rs"), "// a unmerged\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(
        p,
        &["commit", "-q", "-m", "feat: task A (never integrated)"],
    );
    let anchor_a = rev_parse_local(p, "HEAD");

    assert_eq!(
        count_unmerged_factory_commits(p, &anchor_a, "main"),
        1,
        "precondition: A is stranded vs main"
    );
    assert!(
        !commit_tip_tree_reachable_from(p, &anchor_a, "main"),
        "precondition: A's tree must not be on main"
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor_a);
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Reject(_)),
        "genuinely unmerged parked work must still Reject, got {out:?}"
    );
}

/// cas-2938 P0 integrity: missing live factory ref must not authorize
/// close. Legacy `count_unmerged_factory_commits` returns 0 for a missing
/// factory ref; the live-ref path must use KnownZero-only and Reject.
#[test]
fn live_ref_fallback_rejects_when_live_factory_ref_missing() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    std::fs::write(p.join("a.rs"), "// a unmerged\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(
        p,
        &["commit", "-q", "-m", "feat: task A (never integrated)"],
    );
    let anchor_a = rev_parse_local(p, "HEAD");

    // Drop the live factory branch while keeping the parked anchor sha
    // resolvable as a dangling commit object.
    git(p, &["checkout", "-q", "main"]);
    git(p, &["branch", "-D", "factory/worker"]);

    assert!(
        git_ref_exists(p, &anchor_a),
        "precondition: parked anchor commit object still resolves"
    );
    assert!(
        !git_ref_exists(p, "factory/worker"),
        "precondition: live factory ref is gone"
    );
    // Legacy helper fail-opens to 0 — pins the bug class under test.
    assert_eq!(
        count_unmerged_factory_commits(p, "factory/worker", "main"),
        0,
        "precondition: legacy count treats missing factory ref as 0"
    );
    assert!(
        matches!(
            known_unmerged_factory_commits(p, "factory/worker", "main"),
            KnownUnmergedCount::Unknown
        ),
        "success-bearing helper must report Unknown for missing factory ref"
    );
    assert!(
        !commit_tip_tree_reachable_from(p, &anchor_a, "main"),
        "precondition: content path must not clear (A never integrated)"
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor_a);
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Unresolved(_)),
        "missing live factory ref must not authorize close via live-ref \
             fallback (unknown Git state ≠ KnownZero), got {out:?}"
    );
}

/// cas-2938 P0 integrity: when live factory merge-base cannot be computed
/// (unrelated histories), live-ref must not treat fail-open count==0 as
/// convergence. Primary path still uses the historical anchor (known
/// stranded); live-ref must not clear on Unknown.
#[test]
fn live_ref_fallback_rejects_when_merge_base_unknowable() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    // Parked anchor A: related history, genuinely unmerged (KnownPositive).
    std::fs::write(p.join("a.rs"), "// a unmerged\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(
        p,
        &["commit", "-q", "-m", "feat: task A (never integrated)"],
    );
    let anchor_a = rev_parse_local(p, "HEAD");
    assert_eq!(
        count_unmerged_factory_commits(p, &anchor_a, "main"),
        1,
        "precondition: primary anchor ancestry must still see 1 stranded"
    );

    // Rewrite live factory/worker onto an orphan history so merge-base
    // with main fails — legacy count fail-opens to 0; Known* is Unknown.
    git(p, &["checkout", "-q", "--orphan", "factory-orphan"]);
    let _ = crate::bounded_process::Command::new("git")
        .args(["rm", "-rf", "--cached", "."])
        .current_dir(p)
        .output();
    std::fs::write(p.join("orphan.txt"), "orphan\n").unwrap();
    git(p, &["add", "orphan.txt"]);
    git(p, &["commit", "-q", "-m", "orphan factory tip"]);
    git(p, &["branch", "-f", "factory/worker", "HEAD"]);
    git(p, &["checkout", "-q", "factory/worker"]);

    let mb = crate::bounded_process::Command::new("git")
        .args(["merge-base", "main", "factory/worker"])
        .current_dir(p)
        .status()
        .expect("merge-base");
    assert!(
        !mb.success(),
        "precondition: live factory must have no merge-base with main"
    );
    assert_eq!(
        count_unmerged_factory_commits(p, "factory/worker", "main"),
        0,
        "precondition: legacy count fail-opens to 0 on merge-base failure"
    );
    assert!(
        matches!(
            known_unmerged_factory_commits(p, "factory/worker", "main"),
            KnownUnmergedCount::Unknown
        ),
        "success-bearing helper must report Unknown when merge-base fails"
    );
    assert!(
        !commit_tip_tree_reachable_from(p, &anchor_a, "main"),
        "precondition: content path must not clear"
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor_a);
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Unresolved(_)),
        "unknowable live merge-base must not authorize close via live-ref \
             fallback, got {out:?}"
    );
}

/// Unit coverage: known_unmerged_factory_commits is KnownZero only for a
/// real zero-ahead tip, not for missing refs.
#[test]
fn known_unmerged_count_distinguishes_known_zero_from_unknown() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    // factory tip == main tip after init (no extra commits) → KnownZero.
    assert!(
        matches!(
            known_unmerged_factory_commits(p, "factory/worker", "main"),
            KnownUnmergedCount::KnownZero
        ),
        "fully-merged live factory must be KnownZero"
    );

    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: a"]);
    assert!(
        matches!(
            known_unmerged_factory_commits(p, "factory/worker", "main"),
            KnownUnmergedCount::KnownPositive(1)
        ),
        "one stranded commit must be KnownPositive(1)"
    );

    assert!(
        matches!(
            known_unmerged_factory_commits(p, "factory/ghost", "main"),
            KnownUnmergedCount::Unknown
        ),
        "missing factory ref must be Unknown, not KnownZero"
    );
}

// --- cas-5485: stale pre-rebase factory SHA ----------------------------

/// Reproduces BUG-factory-close-stale-pre-rebase-sha.md:
/// park with tip A, parent advances, rebase A→A', integrate A'.
/// Historical anchor A is no longer an ancestor of parent; close must
/// still Proceed when the post-rebase tip is integrated.
#[test]
fn rebased_awaiting_merge_anchor_proceeds_after_post_rebase_tip_integrated() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    // Task work as commit A on factory/worker.
    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task A"]);
    let anchor_a = rev_parse_local(p, "HEAD");

    // Parent advances with an unrelated commit (other workers).
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("other.rs"), "// other\n").unwrap();
    git(p, &["add", "other.rs"]);
    git(p, &["commit", "-q", "-m", "feat: other worker"]);

    // Rebase factory/worker onto advanced main → A' (new SHA).
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["rebase", "-q", "main"]);
    let tip_a_prime = rev_parse_local(p, "HEAD");
    assert_ne!(
        anchor_a, tip_a_prime,
        "precondition: rebase must rewrite SHA (A ≠ A')"
    );
    let a_still_ancestor = crate::bounded_process::Command::new("git")
        .args(["merge-base", "--is-ancestor", &anchor_a, "main"])
        .current_dir(p)
        .status()
        .expect("is-ancestor A main");
    assert!(
        !a_still_ancestor.success(),
        "precondition: pre-rebase A must not be an ancestor of main yet"
    );

    // Integrate post-rebase tip A' into main.
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &["merge", "-q", "--no-ff", "factory/worker", "-m", "merge A'"],
    );
    git(p, &["checkout", "-q", "factory/worker"]);

    assert_eq!(
        count_unmerged_factory_commits(p, &anchor_a, "main"),
        1,
        "precondition: stale pre-rebase A still looks stranded by ancestry"
    );
    assert!(
        matches!(
            known_unmerged_factory_commits(p, "factory/worker", "main"),
            KnownUnmergedCount::KnownZero
        ),
        "precondition: live post-rebase tip is fully integrated (KnownZero)"
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor_a);
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed),
        "integrated post-rebase tip must clear close despite stale \
             pre-rebase anchor A (cas-5485), got {out:?}"
    );
}

#[test]
fn awaiting_merge_repark_advances_to_pushed_merge_that_restores_recorded_anchor() {
    use cas_store::TaskStore;

    let dir = init_factory_repo("worker");
    let p = dir.path();
    let branch = "factory/worker-cas-a0a0";
    git(p, &["branch", "-m", branch]);
    std::fs::write(p.join("delivery.rs"), "// task delivery\n").unwrap();
    git(p, &["add", "delivery.rs"]);
    git(p, &["commit", "-q", "-m", "feat(cas-a0a0): original delivery"]);
    let recorded = rev_parse_local(p, "HEAD");

    let remote_dir = tempfile::tempdir().unwrap();
    let remote = remote_dir.path().join("origin.git");
    git_command(remote_dir.path(), &["init", "--bare", "-q", remote.to_str().unwrap()])
        .status()
        .expect("initialize bare origin");
    git(p, &["remote", "add", "origin", remote.to_str().unwrap()]);
    git(p, &["push", "-q", "-u", "origin", "main"]);
    git(p, &["push", "-q", "-u", "origin", branch]);

    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("target.rs"), "// target update\n").unwrap();
    git(p, &["add", "target.rs"]);
    git(p, &["commit", "-q", "-m", "feat(cas-b0b0): target update"]);
    git(p, &["push", "-q", "origin", "main"]);

    git(p, &["checkout", "-q", branch]);
    git(p, &["rebase", "-q", "main"]);
    let rewritten = rev_parse_local(p, "HEAD");
    assert_ne!(recorded, rewritten, "rebasing must rewrite the original delivery SHA");
    git(p, &["merge", "-q", "--no-ff", &recorded, "-m", "restore cas-a0a0 parked anchor"]);
    let restored_tip = rev_parse_local(p, "HEAD");
    assert_ne!(recorded, restored_tip);
    git(p, &["push", "-q", "origin", branch]);
    git(p, &["fetch", "-q", "origin"]);

    let mut parked = worker_task("worker");
    parked.id = "cas-a0a0".to_string();
    parked.status = TaskStatus::AwaitingMerge;
    parked.delivery_mode = cas_types::DeliveryMode::PushBranch;
    parked.deliverables.parked_branch = Some(branch.to_string());
    parked.deliverables.factory_branch_anchor = Some(recorded.clone());
    let store = crate::store::mock::MockTaskStore::with_tasks(vec![parked.clone()]);
    let temp = tempfile::tempdir().unwrap();
    let core = CasCore::with_daemon(temp.path().join(".cas"), None, None);

    core.advance_awaiting_merge_anchor(&store, &parked, p, "main", Some(&restored_tip))
        .unwrap();

    assert_eq!(
        store.get(&parked.id).unwrap().deliverables.factory_branch_anchor,
        Some(restored_tip),
        "the new pushed tip should replace the old anchor after restoring it as a merge parent"
    );
}

/// Characterization of the false reject: evaluating *only* the stale
/// pre-rebase anchor (primary ancestry path) reports stranded after a
/// successful rebase+integrate of A'. Pins the bug class so the full
/// gate's Proceed cannot pass for the wrong reason.
#[test]
fn stale_pre_rebase_anchor_alone_is_stranded_after_rebase_integrate() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task A"]);
    let anchor_a = rev_parse_local(p, "HEAD");

    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("other.rs"), "// other\n").unwrap();
    git(p, &["add", "other.rs"]);
    git(p, &["commit", "-q", "-m", "feat: other"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["rebase", "-q", "main"]);
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &["merge", "-q", "--no-ff", "factory/worker", "-m", "merge A'"],
    );

    assert_eq!(
        count_unmerged_factory_commits(p, &anchor_a, "main"),
        1,
        "stale pre-rebase SHA alone must still look stranded (the bug \
             the refresh path must clear)"
    );
    // A is not an ancestor of live factory tip after rewrite either.
    let live = rev_parse_local(p, "factory/worker");
    let a_anc_of_live = crate::bounded_process::Command::new("git")
        .args(["merge-base", "--is-ancestor", &anchor_a, &live])
        .current_dir(p)
        .status()
        .expect("is-ancestor");
    assert!(
        !a_anc_of_live.success(),
        "precondition: rebase rewrote history — A is not ancestor of live tip"
    );
}

/// cas-5485 safety: after rebase of A→A', if A' is NOT integrated and
/// live tip is still ahead, close must Reject (absent work).
#[test]
fn rebased_but_unmerged_work_still_rejects() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    std::fs::write(p.join("a.rs"), "// a unmerged\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task A"]);
    let anchor_a = rev_parse_local(p, "HEAD");

    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("other.rs"), "// other\n").unwrap();
    git(p, &["add", "other.rs"]);
    git(p, &["commit", "-q", "-m", "feat: other"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["rebase", "-q", "main"]);
    // Do NOT merge into main — work is absent from integration.

    assert!(
        matches!(
            known_unmerged_factory_commits(p, "factory/worker", "main"),
            KnownUnmergedCount::KnownPositive(_)
        ),
        "precondition: rebased tip still genuinely unmerged"
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor_a);
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Reject(_)),
        "rebased but unmerged work must still Reject, got {out:?}"
    );
}

/// cas-5485 P2: park A → rebase A' → integrate A' → unmerged serial B
/// on the same factory branch. Live KnownZero fails (B ahead); tip-tree
/// of pre-rebase A differs from A' after rebase onto parent files.
/// Cherry-equivalence of parked A must still clear task A without
/// letting B satisfy the gate.
#[test]
fn rebased_integrated_a_with_later_unmerged_b_still_closes_a() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task A"]);
    let anchor_a = rev_parse_local(p, "HEAD");

    // Parent advances; rebase A→A'; integrate A'.
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("other.rs"), "// other\n").unwrap();
    git(p, &["add", "other.rs"]);
    git(p, &["commit", "-q", "-m", "feat: other worker"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["rebase", "-q", "main"]);
    let tip_a_prime = rev_parse_local(p, "HEAD");
    assert_ne!(anchor_a, tip_a_prime, "precondition: rebase rewrites SHA");
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &["merge", "-q", "--no-ff", "factory/worker", "-m", "merge A'"],
    );
    git(p, &["checkout", "-q", "factory/worker"]);

    // Serial task B unmerged on the same factory branch.
    std::fs::write(p.join("b.rs"), "// b task B unmerged\n").unwrap();
    git(p, &["add", "b.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task B (unmerged)"]);

    assert!(
        matches!(
            known_unmerged_factory_commits(p, "factory/worker", "main"),
            KnownUnmergedCount::KnownPositive(_)
        ),
        "precondition: live tip carries B — KnownZero path must not apply"
    );
    assert_eq!(
        count_unmerged_factory_commits(p, &anchor_a, "main"),
        1,
        "precondition: pre-rebase A still ancestry-stranded"
    );
    assert!(
        !commit_tip_tree_reachable_from(p, &anchor_a, "main"),
        "precondition: tip-tree of pre-rebase A is not on main after \
             rebase onto parent-with-other (trees differ)"
    );
    assert!(
        commit_patches_cherry_equivalent_on_parent(p, &anchor_a, "main"),
        "precondition: patch of A must be cherry-equivalent on main via A'"
    );

    let mut task_a = worker_task("worker");
    task_a.status = TaskStatus::AwaitingMerge;
    task_a.deliverables.factory_branch_anchor = Some(anchor_a);
    let req = base_req(&task_a.id);
    let out = run_factory_branch_merge_gate(&task_a, &req, "main", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed),
        "task A must close after A' integrated even with later unmerged \
             B on live factory HEAD (cas-5485 P2), got {out:?}"
    );
}

/// cas-5485 P2 safety: later unmerged B must not clear close for an
/// anchor whose patches are still absent from the parent.
#[test]
fn later_unmerged_b_does_not_satisfy_unintegrated_anchor_a() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    // Anchor A — never integrated (no rebase, no merge).
    std::fs::write(p.join("a.rs"), "// a only on factory\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task A never integrated"]);
    let anchor_a = rev_parse_local(p, "HEAD");

    // Task B on same branch — also unmerged.
    std::fs::write(p.join("b.rs"), "// b\n").unwrap();
    git(p, &["add", "b.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task B"]);

    assert!(
        !commit_patches_cherry_equivalent_on_parent(p, &anchor_a, "main"),
        "precondition: A's patch is not on main"
    );

    let mut task_a = worker_task("worker");
    task_a.status = TaskStatus::AwaitingMerge;
    task_a.deliverables.factory_branch_anchor = Some(anchor_a);
    let req = base_req(&task_a.id);
    let out = run_factory_branch_merge_gate(&task_a, &req, "main", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Reject(_)),
        "unintegrated A must still Reject even when live HEAD has later \
             commits (B must not satisfy A), got {out:?}"
    );
}

#[test]
fn cherry_equivalent_fails_closed_on_missing_ref() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    assert!(
        !commit_patches_cherry_equivalent_on_parent(p, "factory/ghost", "main"),
        "missing commit-ish must fail closed"
    );
    assert!(
        !commit_patches_cherry_equivalent_on_parent(p, "factory/worker", "no-such-parent"),
        "missing parent must fail closed"
    );
}

// --- cas-38e2: stale local parent-branch ref vs. origin ----------------

fn rev_parse(dir: &std::path::Path, refname: &str) -> String {
    let out = crate::bounded_process::Command::new("git")
        .args(["rev-parse", refname])
        .current_dir(dir)
        .output()
        .expect("git rev-parse");
    assert!(out.status.success(), "rev-parse {refname} failed");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Reproduces the exact live incident (cas-38e2 AC): the worker's
/// commit was merged into the epic branch and PUSHED to origin (so
/// `origin/<parent_branch>` genuinely contains it), but this repo's
/// LOCAL `<parent_branch>` ref is still at the pre-merge tip — the gate
/// must not bounce off that stale local view when origin already has
/// the work.
#[test]
fn stale_local_parent_branch_falls_back_to_origin_and_proceeds() {
    let bare = tempfile::tempdir().unwrap();
    let bare_status = crate::bounded_process::Command::new("git")
        .args(["init", "-q", "--bare"])
        .current_dir(bare.path())
        .status()
        .expect("git init --bare");
    assert!(bare_status.success());

    let dir = init_factory_repo_with_parent("worker", "epic/x");
    let p = dir.path();
    git(
        p,
        &["remote", "add", "origin", bare.path().to_str().unwrap()],
    );

    // Snapshot the epic branch's pre-merge tip before anything lands.
    let old_epic_tip = rev_parse(p, "epic/x");

    // Worker's commit on factory/worker.
    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: a"]);

    // Supervisor (simulated in the same repo): merge + push epic/x to
    // origin. This is what makes `origin/epic/x` genuinely contain the
    // work.
    git(p, &["checkout", "-q", "epic/x"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "factory/worker",
            "-m",
            "merge worker",
        ],
    );
    git(p, &["push", "-q", "origin", "epic/x"]);

    // Now force the LOCAL epic/x ref back to the pre-merge tip —
    // simulating the closing worker's own checkout not having observed
    // the merge, while `origin/epic/x` (already fetched via the push
    // above) still correctly reflects it.
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["branch", "-f", "epic/x", &old_epic_tip]);

    // Precondition: the LOCAL epic/x view alone really would strand
    // this close (proves the test exercises the origin-fallback path,
    // not a no-op).
    assert_eq!(
        count_unmerged_factory_commits(p, "factory/worker", "epic/x"),
        1,
        "precondition: local epic/x must look stranded before the origin fallback kicks in"
    );

    let task = worker_task("worker");
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "epic/x", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed),
        "a commit already reachable from origin/epic/x must not bounce off \
             a stale local epic/x ref, got {out:?}"
    );
}

/// Negative control: `origin/<parent_branch>` exists but genuinely does
/// NOT contain the worker's commit either — the fallback must not
/// paper over a real integration gap.
#[test]
fn origin_parent_branch_without_the_commit_still_rejects() {
    let bare = tempfile::tempdir().unwrap();
    let bare_status = crate::bounded_process::Command::new("git")
        .args(["init", "-q", "--bare"])
        .current_dir(bare.path())
        .status()
        .expect("git init --bare");
    assert!(bare_status.success());

    let dir = init_factory_repo_with_parent("worker", "epic/x");
    let p = dir.path();
    git(
        p,
        &["remote", "add", "origin", bare.path().to_str().unwrap()],
    );
    // Push epic/x to origin BEFORE the worker's commit exists — origin
    // has a real ref for epic/x, but it's never seen this work.
    git(p, &["push", "-q", "origin", "epic/x"]);

    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: a"]);

    let task = worker_task("worker");
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "epic/x", p);
    match out {
        MergeStateGateOutcome::Reject(msg) => {
            assert!(
                msg.contains("1 commit"),
                "expected stranded count of 1: {msg}"
            );
        }
        other => panic!(
            "commit reachable from neither local nor origin epic/x must still reject, got {other:?}"
        ),
    }
}

/// No `origin` remote configured at all (the common local-only dev/test
/// case) — the best-effort fetch + origin lookup must no-op gracefully,
/// with behavior identical to before cas-38e2.
#[test]
fn no_origin_remote_configured_degrades_to_existing_behavior() {
    let dir = init_factory_repo("worker");
    std::fs::write(dir.path().join("a.rs"), "// a\n").unwrap();
    git(dir.path(), &["add", "a.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "feat: a"]);

    let task = worker_task("worker");
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", dir.path());
    assert!(
        matches!(out, MergeStateGateOutcome::Reject(_)),
        "no-origin-remote case must still reject on the real stranded commit, got {out:?}"
    );
}

// --- cas-f522: origin-parent ancestry fallback fail-closed on Unknown ---

/// AC1: origin/<parent> KnownZero is the only origin-ancestry signal that
/// may authorize close when local parent still looks stranded. Pins the
/// success-bearing helper (not fail-open count==0) for the happy path.
#[test]
fn origin_parent_known_zero_authorizes_close_cas_f522() {
    let bare = tempfile::tempdir().unwrap();
    let bare_status = crate::bounded_process::Command::new("git")
        .args(["init", "-q", "--bare"])
        .current_dir(bare.path())
        .status()
        .expect("git init --bare");
    assert!(bare_status.success());

    let dir = init_factory_repo_with_parent("worker", "epic/x");
    let p = dir.path();
    git(
        p,
        &["remote", "add", "origin", bare.path().to_str().unwrap()],
    );

    let old_epic_tip = rev_parse(p, "epic/x");

    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: a"]);

    git(p, &["checkout", "-q", "epic/x"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "factory/worker",
            "-m",
            "merge worker",
        ],
    );
    git(p, &["push", "-q", "origin", "epic/x"]);

    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["branch", "-f", "epic/x", &old_epic_tip]);

    assert_eq!(
        count_unmerged_factory_commits(p, "factory/worker", "epic/x"),
        1,
        "precondition: local epic/x still looks stranded"
    );
    assert!(
        matches!(
            known_unmerged_factory_commits(p, "factory/worker", "origin/epic/x"),
            KnownUnmergedCount::KnownZero
        ),
        "precondition: origin/epic/x must be KnownZero vs factory tip"
    );

    let task = worker_task("worker");
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "epic/x", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed),
        "origin/<parent> KnownZero must authorize close despite stale local parent, got {out:?}"
    );
}

/// AC2: when origin/<parent> exists but merge-base is unknowable
/// (unrelated histories), legacy count fail-opens to 0 — that must NOT
/// authorize close. Unknown never masquerades as integration.
#[test]
fn origin_parent_unknown_merge_base_rejects_cas_f522() {
    let bare = tempfile::tempdir().unwrap();
    let bare_status = crate::bounded_process::Command::new("git")
        .args(["init", "-q", "--bare"])
        .current_dir(bare.path())
        .status()
        .expect("git init --bare");
    assert!(bare_status.success());

    let dir = init_factory_repo_with_parent("worker", "epic/x");
    let p = dir.path();
    git(
        p,
        &["remote", "add", "origin", bare.path().to_str().unwrap()],
    );

    // Unmerged factory work so local parent ancestry is KnownPositive.
    std::fs::write(p.join("a.rs"), "// a unmerged\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: a (never integrated)"]);

    // Push an UNRELATED orphan tip as origin/epic/x so the origin ref
    // exists but cannot compute merge-base with factory/worker.
    git(p, &["checkout", "-q", "--orphan", "origin-orphan"]);
    let _ = crate::bounded_process::Command::new("git")
        .args(["rm", "-rf", "--cached", "."])
        .current_dir(p)
        .output();
    // Clear the worktree so the orphan commit is pure.
    for entry in std::fs::read_dir(p).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == ".git" {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            let _ = std::fs::remove_dir_all(&path);
        } else {
            let _ = std::fs::remove_file(&path);
        }
    }
    std::fs::write(p.join("orphan.txt"), "unrelated origin tip\n").unwrap();
    git(p, &["add", "orphan.txt"]);
    git(p, &["commit", "-q", "-m", "orphan origin epic tip"]);
    // Publish orphan as epic/x on origin (creates origin/epic/x tracking).
    git(p, &["push", "-q", "origin", "HEAD:epic/x"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    // Ensure remote-tracking ref is present without re-fetching local epic.
    git(
        p,
        &["fetch", "-q", "origin", "epic/x:refs/remotes/origin/epic/x"],
    );

    assert!(
        git_ref_exists(p, "origin/epic/x"),
        "precondition: origin/epic/x must resolve"
    );
    assert_eq!(
        count_unmerged_factory_commits(p, "factory/worker", "epic/x"),
        1,
        "precondition: local epic/x must still strand the factory tip"
    );
    // Pin the fail-open hole under test.
    assert_eq!(
        count_unmerged_factory_commits(p, "factory/worker", "origin/epic/x"),
        0,
        "precondition: legacy count fail-opens to 0 on unknowable origin merge-base"
    );
    assert!(
        matches!(
            known_unmerged_factory_commits(p, "factory/worker", "origin/epic/x"),
            KnownUnmergedCount::Unknown
        ),
        "success-bearing helper must report Unknown for origin merge-base failure"
    );

    let task = worker_task("worker");
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "epic/x", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Reject(_)),
        "origin-parent Unknown (failed merge-base) must not authorize close, got {out:?}"
    );
}

/// AC2 variant: origin/<parent> ref missing entirely — no origin rescue;
/// gate must still Reject on the real local stranded work (not treat
/// absence as KnownZero).
#[test]
fn origin_parent_missing_ref_does_not_authorize_close_cas_f522() {
    let dir = init_factory_repo_with_parent("worker", "epic/x");
    let p = dir.path();
    // Remote present but never pushed — origin/epic/x does not resolve.
    let bare = tempfile::tempdir().unwrap();
    let bare_status = crate::bounded_process::Command::new("git")
        .args(["init", "-q", "--bare"])
        .current_dir(bare.path())
        .status()
        .expect("git init --bare");
    assert!(bare_status.success());
    git(
        p,
        &["remote", "add", "origin", bare.path().to_str().unwrap()],
    );

    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: a"]);

    assert!(
        !git_ref_exists(p, "origin/epic/x"),
        "precondition: origin/epic/x must be missing"
    );
    assert!(
        matches!(
            known_unmerged_factory_commits(p, "factory/worker", "origin/epic/x"),
            KnownUnmergedCount::Unknown
        ),
        "missing origin ref must be Unknown, not zero"
    );

    let task = worker_task("worker");
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "epic/x", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Reject(_)),
        "missing origin/<parent> must not authorize close, got {out:?}"
    );
}

/// AC3: origin/<parent> KnownPositive (genuinely unmerged vs origin) rejects.
/// Strengthens the existing negative control with the success-bearing helper.
#[test]
fn origin_parent_known_positive_rejects_cas_f522() {
    let bare = tempfile::tempdir().unwrap();
    let bare_status = crate::bounded_process::Command::new("git")
        .args(["init", "-q", "--bare"])
        .current_dir(bare.path())
        .status()
        .expect("git init --bare");
    assert!(bare_status.success());

    let dir = init_factory_repo_with_parent("worker", "epic/x");
    let p = dir.path();
    git(
        p,
        &["remote", "add", "origin", bare.path().to_str().unwrap()],
    );
    git(p, &["push", "-q", "origin", "epic/x"]);

    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: a"]);

    assert!(
        matches!(
            known_unmerged_factory_commits(p, "factory/worker", "origin/epic/x"),
            KnownUnmergedCount::KnownPositive(1)
        ),
        "precondition: origin must report KnownPositive(1)"
    );

    let task = worker_task("worker");
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "epic/x", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Reject(_)),
        "origin KnownPositive must reject, got {out:?}"
    );
}

/// cas-93e8: a worker commit that is reachable only from the local target
/// branch must not satisfy the close gate. The local target can be ahead
/// because a worker committed in the primary checkout during merge
/// recovery; only origin/<target> is shared integration evidence for a
/// normal trunk target.
#[test]
fn local_only_trunk_merge_does_not_satisfy_close_gate_cas_93e8() {
    let bare = tempfile::tempdir().unwrap();
    let bare_status = crate::bounded_process::Command::new("git")
        .args(["init", "-q", "--bare"])
        .current_dir(bare.path())
        .status()
        .expect("git init --bare");
    assert!(bare_status.success());

    let dir = init_factory_repo("worker");
    let p = dir.path();
    git(
        p,
        &["remote", "add", "origin", bare.path().to_str().unwrap()],
    );
    // Establish origin/main at the pre-delivery tip.
    git(p, &["push", "-q", "origin", "main"]);

    std::fs::write(p.join("local-only.rs"), "// only on local main\n").unwrap();
    git(p, &["add", "local-only.rs"]);
    git(p, &["commit", "-q", "-m", "worker delivery"]);
    let worker_tip = rev_parse(p, "factory/worker");

    // Simulate the unsafe recovery: merge the worker into local main but
    // leave origin/main at the old tip.
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &["merge", "-q", "--no-ff", "factory/worker", "-m", "local merge"],
    );
    let local_main_tip = rev_parse(p, "main");
    assert!(
        git_commit_is_ancestor(p, &worker_tip, "main"),
        "precondition: worker tip must be reachable from local main"
    );
    assert!(
        !git_commit_is_ancestor(p, &worker_tip, "origin/main"),
        "precondition: worker tip must not be reachable from origin/main"
    );
    assert_ne!(
        local_main_tip,
        rev_parse(p, "origin/main"),
        "precondition: local main must be ahead of origin/main"
    );
    git(p, &["checkout", "-q", "factory/worker"]);

    let task = worker_task("worker");
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Reject(_)),
        "local-only trunk integration must reject until origin/main carries the work, got {out:?}"
    );
}
