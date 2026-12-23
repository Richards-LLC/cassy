//! Fixtures shared by `mcp_tests::worktree_peer_delivery` and `cas-cli/src/mcp_app_tests/worktree_peer_delivery.rs`.

use crate::CasCore;
use cas_types::{Agent, AgentRole, Task, TaskStatus, WorkTarget};
use std::path::Path;
use crate::bounded_process::Command;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

pub fn git(path: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(path)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Cassy Test")
        .env("GIT_AUTHOR_EMAIL", "cas-test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Cassy Test")
        .env("GIT_COMMITTER_EMAIL", "cas-test@example.invalid")
        .output()
        .expect("git runs");
    assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

pub async fn merge_shut_down_peer_delivery(
    retain_assignee: bool,
    move_origin_tip: bool,
    cloud_status: Option<TaskStatus>,
    declared_target: bool,
) {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    for key in ["CAS_ROOT", "CAS_CLONE_PATH", "CAS_AGENT_ROLE", "CAS_AGENT_NAME", "CAS_FACTORY_SESSION", "CAS_SESSION_ID"] {
        env.remove(key);
    }
    let dir = tempfile::tempdir().unwrap();
    let origin = dir.path().join("origin.git");
    let repo = dir.path().join("lead");
    git(dir.path(), &["init", "-q", "--bare", origin.to_str().unwrap()]);
    git(dir.path(), &["init", "-qb", "main", repo.to_str().unwrap()]);
    git(&repo, &["config", "user.name", "Cassy Test"]);
    git(&repo, &["config", "user.email", "cas-test@example.invalid"]);
    std::fs::write(repo.join(".gitignore"), ".cas/\n").unwrap();
    git(&repo, &["add", ".gitignore"]);
    git(&repo, &["commit", "-qm", "seed"]);
    let base = git(&repo, &["rev-parse", "main"]);
    git(&repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(&repo, &["push", "-q", "origin", "main"]);

    let branch = "factory/peer-worker";
    git(&repo, &["checkout", "-qb", branch]);
    std::fs::write(repo.join("delivery.md"), "parked\n").unwrap();
    git(&repo, &["add", "delivery.md"]);
    git(&repo, &["commit", "-qm", "fix(cas-8083): deliver from peer"]);
    let anchor = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["push", "-q", "origin", branch]);
    if move_origin_tip {
        std::fs::write(repo.join("delivery.md"), "new work\n").unwrap();
        git(&repo, &["commit", "-qam", "unparked peer follow-up"]);
        git(&repo, &["push", "-q", "origin", branch]);
        git(&repo, &["update-ref", &format!("refs/remotes/origin/{branch}"), &anchor]);
    }
    git(&repo, &["checkout", "-q", "main"]);
    git(&repo, &["branch", "-D", branch]);
    if cloud_status.is_some() {
        git(&repo, &["update-ref", "-d", &format!("refs/remotes/origin/{branch}")]);
    }

    let root = crate::store::init_cas_dir(&repo).unwrap();
    env.set("CAS_ROOT", &root);
    std::fs::write(root.join("config.toml"),
        "[project]\ncanonical_id='parked-peer-merge'\n[verification]\nenabled=false\n",
    ).unwrap();
    let server = MockServer::start().await;
    crate::cloud::CloudConfig {
        endpoint: server.uri(),
        token: Some("fixture-token".into()),
        team_id: Some("peer-team".into()),
        ..Default::default()
    }.save_to_cas_dir(&root).unwrap();
    let core = CasCore::with_daemon(root.clone(), None, None);
    let agents = core.open_agent_store().unwrap();
    let supervisor = Agent::new_with_role("lead".into(), "lead".into(), AgentRole::Supervisor);
    agents.register(&supervisor).unwrap();
    core.set_agent_id_for_testing(supervisor.id.clone());
    let mut peer = Agent::new_with_role("retired-agent".into(), "peer-worker".into(), AgentRole::Worker);
    peer.machine_id = Some("other-machine".into());
    peer.mark_shutdown();
    agents.register(&peer).unwrap();

    let mut task = Task::new("cas-8083".into(), "Parked peer delivery".into());
    task.status = TaskStatus::AwaitingMerge;
    task.assignee = retain_assignee.then_some(peer.name);
    task.origin_project = Some("parked-peer-merge".into());
    task.deliverables.work_target = declared_target.then(|| WorkTarget {
        repo_selector: "project:parked-peer-merge".into(), target_branch: "main".into(),
    });
    let task_route = format!("/api/teams/peer-team/sync/task/{}", task.id);
    if let Some(status) = cloud_status {
        task.status = TaskStatus::InProgress;
        task.updated_at -= chrono::Duration::minutes(1);
        task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: task.deliverables.work_target.clone().unwrap(),
            assignee: "peer-worker".into(),
            branch: branch.into(),
            base_sha: base.clone(),
        });
        let mut remote = task.clone();
        remote.status = status;
        if status == TaskStatus::AwaitingMerge {
            remote.updated_at = chrono::Utc::now();
            remote.deliverables.record_park(Some(branch), Some(&anchor), None);
            remote.notes = crate::tools::core::task::audit::parked_note(remote.updated_at, "MERGE REQUIRED");
        }
        Mock::given(method("GET"))
            .and(path(task_route.clone()))
            .and(query_param("project_id", "parked-peer-merge"))
            .and(header("Authorization", "Bearer fixture-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(&remote))
            .mount(&server).await;
    } else {
        task.deliverables.record_park(Some(branch), Some(&anchor), None);
    }
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    tasks.add(&task).unwrap();
    let worktrees = crate::store::open_worktree_store(&root).unwrap();
    assert!(worktrees.get_by_branch(branch).unwrap().is_none());

    if !declared_target {
        let refusal = core.worktree_merge(branch, false, Some(&task.id), false, None, false, None)
            .await.expect_err("a task with no target needs allow_trunk");
        assert!(crate::gates::codes_in(&refusal.message).contains(&"G-140"), "{}", refusal.message);
        assert_eq!(git(&repo, &["rev-parse", branch]), anchor);
        assert_eq!(git(&origin, &["rev-parse", "main"]), base);
    }
    let result = core.worktree_merge(branch, false, Some(&task.id), !declared_target, None, false, None).await;
    if move_origin_tip {
        let refusal = result.expect_err("origin no longer points at the parked commit");
        assert_eq!(refusal.code, rmcp::model::ErrorCode::INVALID_PARAMS);
        assert!(crate::gates::codes_in(&refusal.message).contains(&"G-59"));
        assert_eq!(git(&repo, &["rev-parse", "main"]), base);
        assert_eq!(git(&origin, &["rev-parse", "main"]), base);
        assert_eq!(git(&repo, &["branch", "--list", branch]), "");
    } else if cloud_status == Some(TaskStatus::InProgress) {
        let refusal = result.expect_err("an active peer task has no park to merge");
        assert_eq!(refusal.code, rmcp::model::ErrorCode::INVALID_PARAMS);
        assert!(crate::gates::codes_in(&refusal.message).contains(&"G-102"));
        assert_eq!(refusal.data.unwrap(), serde_json::json!({
            "cloud_task_status": TaskStatus::InProgress,
            "local_task_status": TaskStatus::InProgress,
        }));
        assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::InProgress);
        assert_eq!(git(&repo, &["rev-parse", "main"]), base);
        assert_eq!(git(&origin, &["rev-parse", "main"]), base);
    } else {
        let receipt = result.unwrap();
        assert_ne!(receipt.is_error, Some(true), "{receipt:?}");
        assert_eq!(git(&origin, &["merge-base", "main", &anchor]), anchor);
        assert_eq!(git(&origin, &["show", "main:delivery.md"]), "parked");
        assert_eq!(crate::cloud::crown::snapshot(&root).unwrap().holder.agent_id, supervisor.id);
    }
    assert!(worktrees.get_by_branch(branch).unwrap().is_none());
    let requests = server.received_requests().await.unwrap();
    let scoped_pulls = requests.iter().filter(|request| request.url.path() == task_route).count();
    assert_eq!(scoped_pulls, usize::from(cloud_status.is_some()));
}
