//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops/zero_change_close_tests.rs` that need the `cas` application.

use cas_types::{Task, TaskRisk, TaskStatus, TaskType};
use rmcp::handler::server::wrapper::Parameters;

use crate::git_evidence::{git_commit_is_ancestor, resolve_branch_sha};
use crate::mcp::CasCore;
use crate::mcp::tools::core::task::lifecycle::close_ops::close_merge_target::{
    EpicShipping, epic_shipping,
};
use crate::mcp::tools::core::task::lifecycle::close_ops::zero_change_close_tests::{
    commit_file, git, head_sha, init_worker_repo_with_origin,
};

#[tokio::test]
async fn released_epic_dispatch_binds_merge_despite_later_main_push_cas_b03c() {
    released_epic_dispatch_binds_landing(false).await;
}

#[cfg(unix)]
#[tokio::test]
async fn released_epic_dispatch_binds_identical_tree_squash_cas_6fd8() {
    released_epic_dispatch_binds_landing(true).await;
}

async fn released_epic_dispatch_binds_landing(squash: bool) {
    use crate::mcp::CasService;
    use crate::test_env_guard::TestEnvGuard;
    use crate::store::{
        open_agent_store, open_rule_store, open_skill_store, open_store, open_task_store,
    };
    use cas_types::{Agent, AgentRole, WorkTarget};

    let mut env = TestEnvGuard::temp_home();
    let (dir, origin) = init_worker_repo_with_origin();
    let p = dir.path();
    git(p, &["checkout", "-q", "-b", "epic/released", "main"]);
    let first_delivery = commit_file(p, "epic.rs", "feat(cas-b03c): epic delivery");
    let epic_tip = if squash {
        commit_file(p, "second.rs", "second epic delivery")
    } else {
        first_delivery.clone()
    };
    git(p, &["push", "-q", "origin", "epic/released"]);
    let target = if squash { "develop" } else { "main" };
    if squash {
        git(p, &["checkout", "-qb", target, "main"]);
        git(p, &["push", "-q", "origin", target]);
        git(p, &["merge", "-q", "--squash", "epic/released"]);
        git(p, &["commit", "-qm", "squash release epic"]);
    } else {
        git(p, &["checkout", "-q", target]);
        git(p, &["merge", "-q", "--no-ff", "epic/released", "-m", "release epic"]);
    }
    let release = head_sha(p);
    let mut same_tree_non_landing = None;
    if squash {
        assert!(!git_commit_is_ancestor(p, &epic_tip, &release));
        let tree = resolve_branch_sha(p, &format!("{epic_tip}^{{tree}}")).unwrap();
        assert_eq!(Some(tree), resolve_branch_sha(p, &format!("{release}^{{tree}}")));
        git(p, &["commit", "-qm", "same tree after release", "--allow-empty"]);
        same_tree_non_landing = Some(head_sha(p));
    }
    let later = commit_file(p, "other.rs", "unrelated work after release");

    let pulls = env.home().join("pulls.json");
    if squash {
        let bare = origin.path().display();
        git(p, &["config", &format!("url.{bare}.insteadOf"), "https://github.com/acme/epic"]);
        git(p, &["config", "remote.origin.url", "https://github.com/acme/epic"]);
        let fake_gh = env.home().join("gh");
        crate::test_paths::warm_stub(&fake_gh, r#"#!/bin/sh
case "$1 $2" in
'pr list') cat "$HOME/pulls.json" ;;
'repo view') printf '%s\n' '{"nameWithOwner":"acme/epic"}' ;;
'api graphql') printf '%s\n' '{"data":{"repository":{"mergeQueue":{"id":"fixture-queue"}}}}' ;;
*) exit 97 ;;
esac
"#);
        env.set(crate::github_issue_attach::GH_BIN_ENV, &fake_gh);
    } else {
        git(p, &["push", "-q", "origin", target]);
    }

    let cas_dir = p.join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    env.set("CAS_ROOT", &cas_dir);
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_SUPERVISOR_CLI", "codex");
    std::fs::write(cas_dir.join("config.toml"), "[project]\ncanonical_id = \"cas-b03c-fixture\"\n[verification]\nenabled = true\n").unwrap();
    open_store(&cas_dir).unwrap().init().unwrap();
    open_rule_store(&cas_dir).unwrap().init().unwrap();
    open_skill_store(&cas_dir).unwrap().init().unwrap();
    let store = open_task_store(&cas_dir).unwrap();
    store.init().unwrap();
    let agents = open_agent_store(&cas_dir).unwrap();
    agents.init().unwrap();
    let actor = "cas-b03c-supervisor";
    agents.register(&Agent::new_with_role(
        actor.into(), "supervisor".into(), AgentRole::Supervisor,
    )).unwrap();
    let mut epic = Task::new("cas-b03c-epic".into(), "released epic".into());
    epic.task_type = TaskType::Epic;
    epic.branch = Some("epic/released".into());
    epic.risk = vec![TaskRisk::None];
    epic.epic_verification_owner = Some(actor.into());
    epic.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:cas-b03c-fixture".into(),
        target_branch: if squash { target } else { "epic/released" }.into(),
    });
    store.add(&epic).unwrap();
    if squash {
        let mut child = Task::new("cas-6fd8-child".into(), "reviewed epic delivery".into());
        child.status = TaskStatus::Closed;
        child.deliverables.factory_branch_anchor = Some(first_delivery.clone());
        child.deliverables.work_target = Some(WorkTarget {
            repo_selector: "project:cas-b03c-fixture".into(),
            target_branch: "epic/released".into(),
        });
        store.add(&child).unwrap();
        store.add_dependency(&cas_types::Dependency::new(
            child.id, epic.id.clone(), cas_types::DependencyType::ParentChild,
        )).unwrap();
    }
    let core = CasCore::with_daemon(cas_dir.clone(), None, None);
    core.set_agent_id_for_testing(actor.into());
    let service = CasService::new(core, None);
    let close_request = |receipt: &str| serde_json::from_value(serde_json::json!({
        "action": "close", "id": epic.id, "commit_receipt": receipt,
        "reason": "released epic needs its exact release review",
    })).unwrap();
    if let Some(same_tree_non_landing) = same_tree_non_landing {
        let pull = |state, base, source: &str, landing: &str| serde_json::json!([{
            "state": state, "baseRefName": base, "headRefName": "epic/released",
            "headRefOid": source, "isCrossRepository": false, "mergeCommit": {"oid": landing},
        }]);
        let landed = pull("MERGED", target, &epic_tip, &release);
        for (case, evidence, receipt) in [
            ("unpublished landing", landed.clone(), release.as_str()),
            ("unmerged PR", pull("OPEN", target, &epic_tip, &release), release.as_str()),
            ("wrong target", pull("MERGED", "main", &epic_tip, &release), release.as_str()),
            ("stale source", pull("MERGED", target, &first_delivery, &release), release.as_str()),
            ("different tree", pull("MERGED", target, &epic_tip, &later), later.as_str()),
            ("wrong receipt with the same tree", landed.clone(), same_tree_non_landing.as_str()),
        ] {
            std::fs::write(&pulls, evidence.to_string()).unwrap();
            let response = service.task(Parameters(close_request(receipt))).await.unwrap();
            assert_eq!(response.is_error, Some(true), "{case}: {response:?}");
            assert!(format!("{response:?}").contains("EPIC NOT SHIPPED"), "{case}: {response:?}");
            if case == "unpublished landing" {
                git(p, &["push", "-q", "origin", target]);
            }
        }
        assert!(cas_store::get_latest_verification_dispatch(&cas_dir, &epic.id).unwrap().is_none());
        std::fs::write(&pulls, landed.to_string()).unwrap();
    }
    let request = close_request(&release);
    let response = service.task(Parameters(request.clone())).await.unwrap();
    let dispatch = cas_store::get_latest_verification_dispatch(&cas_dir, &epic.id)
        .unwrap().unwrap_or_else(|| panic!("close must dispatch release verification: {response:?}"));
    let repository = dispatch.repository.as_ref().unwrap();
    assert_eq!(repository.head_commit, release,
        "the review must bind the landing commit, excluding later unrelated target work");
    assert!(repository.anchor_commits.is_empty());

    if squash {
        let status = serde_json::from_value(serde_json::json!({
            "action": "epic_status", "id": epic.id,
        })).unwrap();
        let report = service.factory(Parameters(status)).await.unwrap();
        assert!(format!("{report:?}").contains("epic_shipping: shipped default=develop"), "{report:?}");
    }

    commit_file(p, "next.rs", "another unrelated target push during review");
    git(p, &["push", "-q", "origin", target]);
    crate::mcp::tools::core::task::lifecycle::repository_proof::verify_repository_proof(repository)
        .expect("a later main push must not stale the release review");
    service.task(Parameters(request)).await.unwrap();
    let retry = cas_store::get_latest_verification_dispatch(&cas_dir, &epic.id).unwrap().unwrap();
    assert_eq!(retry.id, dispatch.id, "close retries must reuse the release dispatch");

    if squash {
        let publisher = tempfile::tempdir().unwrap();
        git(publisher.path(), &["clone", "-q", "-b", "epic/released", origin.path().to_str().unwrap(), "."]);
        commit_file(publisher.path(), "new-delivery.rs", "new epic work after the squash");
        git(publisher.path(), &["push", "-q", "origin", "epic/released"]);
        assert_eq!(resolve_branch_sha(p, "origin/epic/released").as_deref(), Some(epic_tip.as_str()));
        // Pending verification reuses the dispatch before close evaluates shipping.
        // Check the landing proof directly against origin's new, locally unseen tip.
        let shipping = epic_shipping(p, &epic, Some(target), Some(&release));
        assert!(matches!(shipping, EpicShipping::Unshipped { .. }), "{shipping:?}");
    }
}

/// cas-defb: a no-code delivery is its validated external proof, not the
/// moving epic head. A sibling merge into the epic during review must not
/// stale its dispatch (three re-dispatches in 20 minutes on 2026-10-27).
#[tokio::test]
async fn no_code_dispatch_survives_a_sibling_merge_into_its_epic_cas_defb() {
    use crate::mcp::CasService;
    use crate::test_env_guard::TestEnvGuard;
    use crate::store::{
        open_agent_store, open_rule_store, open_skill_store, open_store, open_task_store,
    };
    use cas_types::{Agent, AgentRole, WorkTarget};

    let mut env = TestEnvGuard::temp_home();
    let (dir, _origin) = init_worker_repo_with_origin();
    let p = dir.path();
    git(p, &["checkout", "-q", "-b", "epic/live", "main"]);
    git(p, &["push", "-q", "origin", "epic/live"]);

    let cas_dir = p.join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    env.set("CAS_ROOT", &cas_dir);
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_SUPERVISOR_CLI", "codex");
    std::fs::write(cas_dir.join("config.toml"), "[project]\ncanonical_id = \"cas-defb-fixture\"\n[verification]\nenabled = true\n").unwrap();
    open_store(&cas_dir).unwrap().init().unwrap();
    open_rule_store(&cas_dir).unwrap().init().unwrap();
    open_skill_store(&cas_dir).unwrap().init().unwrap();
    let store = open_task_store(&cas_dir).unwrap();
    store.init().unwrap();
    let agents = open_agent_store(&cas_dir).unwrap();
    agents.init().unwrap();
    let actor = "cas-defb-supervisor";
    agents.register(&Agent::new_with_role(
        actor.into(), "supervisor".into(), AgentRole::Supervisor,
    )).unwrap();
    let worker = "cas-defb-worker";
    agents.register(&Agent::new_with_role(
        worker.into(), "qa-worker".into(), AgentRole::Worker,
    )).unwrap();
    let mut task = Task::new("cas-defb-qa".into(), "no-code QA pass".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some(worker.into());
    task.task_type = TaskType::Chore;
    task.risk = vec![TaskRisk::None];
    task.execution_note = Some("no-code".into());
    task.external_ref = Some("https://example.test/qa/ledger".into());
    task.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:cas-defb-fixture".into(),
        target_branch: "epic/live".into(),
    });
    store.add(&task).unwrap();
    let core = CasCore::with_daemon(cas_dir.clone(), None, None);
    core.set_agent_id_for_testing(actor.into());
    let service = CasService::new(core, None);
    let request: cas_mcp::TaskRequest = serde_json::from_value(serde_json::json!({
        "action": "close", "id": task.id, "reason": "QA ledger published",
    })).unwrap();
    let response = service.task(Parameters(request.clone())).await.unwrap();
    let dispatch = cas_store::get_latest_verification_dispatch(&cas_dir, &task.id)
        .unwrap().unwrap_or_else(|| panic!("close must dispatch verification: {response:?}"));
    let repository = dispatch.repository.clone().expect("dispatch binds a repository proof");

    git(p, &["checkout", "-q", "-b", "factory/sibling", "epic/live"]);
    commit_file(p, "sibling.rs", "feat: an unrelated sibling task");
    git(p, &["checkout", "-q", "epic/live"]);
    git(p, &["merge", "-q", "--no-ff", "factory/sibling", "-m", "merge sibling"]);
    git(p, &["push", "-q", "origin", "epic/live"]);
    crate::mcp::tools::core::task::lifecycle::repository_proof::verify_repository_proof(&repository)
        .expect("a sibling merge into the epic must not stale a no-code dispatch");
    service.task(Parameters(request)).await.unwrap();
    let retry = cas_store::get_latest_verification_dispatch(&cas_dir, &task.id).unwrap().unwrap();
    assert_eq!(retry.id, dispatch.id, "close retries must reuse the no-code dispatch");

    // cas-f43d (GH #1513 ask 4): a read-only investigation declared with
    // no_delivery, without the no-code note, is pinned the same way: the
    // epic tip moving and the checkout's uncommitted files changing must
    // not stale its dispatch.
    let mut sweep = Task::new("cas-f43d-sweep".into(), "read-only sweep".into());
    sweep.status = TaskStatus::InProgress;
    sweep.assignee = Some(worker.into());
    sweep.task_type = TaskType::Spike;
    sweep.risk = vec![TaskRisk::None];
    sweep.deliverables.work_target = task.deliverables.work_target.clone();
    // Like gabber's tasks, the worker started on a recorded lane at the
    // epic tip and committed nothing to it.
    git(p, &["branch", "factory/cas-defb-worker", "epic/live"]);
    git(p, &["push", "-q", "origin", "factory/cas-defb-worker"]);
    let lane = |target: &Option<WorkTarget>| Some(cas_types::FactoryBranchStart {
        work_target: target.clone().unwrap(), assignee: worker.into(),
        branch: "factory/cas-defb-worker".into(), base_sha: head_sha(p),
    });
    sweep.deliverables.factory_branch_start = lane(&sweep.deliverables.work_target);
    store.add(&sweep).unwrap();
    let request: cas_mcp::TaskRequest = serde_json::from_value(serde_json::json!({
        "action": "close", "id": sweep.id, "no_delivery": true,
        "reason": "read-only sweep; evidence in the artifact",
    })).unwrap();
    let response = service.task(Parameters(request.clone())).await.unwrap();
    let dispatch = cas_store::get_latest_verification_dispatch(&cas_dir, &sweep.id)
        .unwrap().unwrap_or_else(|| panic!("no-delivery close must dispatch verification: {response:?}"));
    let repository = dispatch.repository.clone().expect("dispatch binds a repository proof");
    git(p, &["checkout", "-q", "-b", "factory/sibling-2", "epic/live"]);
    commit_file(p, "sibling2.rs", "feat: another unrelated sibling task");
    git(p, &["checkout", "-q", "epic/live"]);
    git(p, &["merge", "-q", "--no-ff", "factory/sibling-2", "-m", "merge sibling 2"]);
    git(p, &["push", "-q", "origin", "epic/live"]);
    std::fs::write(p.join("scratch.md"), "uncommitted investigation notes").unwrap();
    crate::mcp::tools::core::task::lifecycle::repository_proof::verify_repository_proof(&repository)
        .expect("epic movement and uncommitted files must not stale a no-delivery dispatch");
    std::fs::remove_file(p.join("scratch.md")).unwrap();

}
