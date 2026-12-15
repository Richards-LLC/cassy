use super::*;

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
