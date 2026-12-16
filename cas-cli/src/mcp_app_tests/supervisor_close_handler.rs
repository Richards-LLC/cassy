//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops/merge_state_gate_tests/supervisor_close.rs` that need the `cas` application.

use cas_types::{TaskRisk, TaskStatus, TaskType};
use rmcp::handler::server::wrapper::Parameters;

use crate::git_evidence::git_commit_is_ancestor;
use crate::mcp::CasCore;
use crate::mcp::tools::core::task::lifecycle::close_ops::merge_state_gate_tests::supervisor_close::retired_worker_receipt_close_cas_9ffa;
#[cfg(unix)]
use crate::mcp::tools::core::task::lifecycle::close_ops::merge_state_gate_tests::supervisor_close::{
    FAST_REQUIRING_CHECKER_CAS_74CB, run_epic_close_fixture_cas_7e91e, unreleased_epic_lane_cas_74cb,
};
use crate::mcp::tools::core::task::lifecycle::close_ops::merge_state_gate_tests::{
    git, rev_parse_local, worker_task,
};
use crate::test_env_guard::TestEnvGuard;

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

#[tokio::test]
async fn supervisor_parks_reopened_retired_workers_pushed_receipt_cas_9ffa() {
    retired_worker_receipt_close_cas_9ffa(TaskStatus::Open, true).await;
}

#[tokio::test]
async fn supervisor_parks_inprogress_retired_workers_pushed_receipt_cas_9ffa() {
    retired_worker_receipt_close_cas_9ffa(TaskStatus::InProgress, true).await;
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
