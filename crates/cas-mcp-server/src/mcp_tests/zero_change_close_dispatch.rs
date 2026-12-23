//! `zero_change_close_dispatch` tests that need nothing from the `cas` application.

use cas_types::{Task, TaskRisk, TaskStatus, TaskType};
use rmcp::handler::server::wrapper::Parameters;
use crate::git_evidence::{git_commit_is_ancestor, resolve_branch_sha};
use crate::CasCore;
use crate::tools::core::task::lifecycle::close_ops::close_merge_target::{
    EpicShipping, epic_shipping,
};
use crate::tools::core::task::lifecycle::close_ops::zero_change_close_tests::{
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
    use crate::CasService;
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
    let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);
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
    crate::tools::core::task::lifecycle::repository_proof::verify_repository_proof(repository)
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
