//! MCP tests from `crates/cas-mcp-server/src/tools/core/workflow/worktree_ops/cas_6b42_peer_delivery_tests.rs` that need the `cas` application.

use crate::mcp::CasCore;
use crate::mcp::tools::core::workflow::worktree_ops::StartedMergeSource;
use cas_types::{Agent, AgentRole, Task, TaskStatus, TaskType, WorkTarget};
use std::path::Path;
use crate::bounded_process::Command;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn git(path: &Path, args: &[&str]) -> String {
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

async fn merge_shut_down_peer_delivery(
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
            remote.notes = crate::mcp::tools::core::task::audit::parked_note(remote.updated_at, "MERGE REQUIRED");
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

#[tokio::test]
async fn merges_unassigned_parked_peer_delivery_without_a_worktree_cas_8083() {
    merge_shut_down_peer_delivery(false, false, None, true).await;
}

#[tokio::test]
async fn merges_a_parked_peer_delivery_with_no_declared_target_cas_b2c5a() {
    merge_shut_down_peer_delivery(true, false, None, false).await;
}

#[tokio::test]
async fn refreshes_a_missing_peer_park_once_before_g102_cas_2c30() {
    for status in [TaskStatus::InProgress, TaskStatus::AwaitingMerge] {
        merge_shut_down_peer_delivery(true, false, Some(status), true).await;
    }
}

#[tokio::test]
async fn refuses_a_moved_origin_tip_for_a_parked_peer_delivery_cas_8083() {
    merge_shut_down_peer_delivery(true, true, None, true).await;
}

#[tokio::test]
async fn takeover_with_a_rebased_base_merges_the_pushed_tip() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    for key in ["CAS_ROOT", "CAS_CLONE_PATH", "CAS_AGENT_ROLE", "CAS_AGENT_NAME", "CAS_FACTORY_SESSION", "CAS_SESSION_ID"] {
        env.remove(key);
    }
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-qb", "staging"]);
    git(repo, &["config", "user.name", "Cassy Test"]);
    git(repo, &["config", "user.email", "cas-test@example.invalid"]);
    std::fs::write(repo.join(".gitignore"), ".cas/\n").unwrap();
    git(repo, &["add", ".gitignore"]);
    git(repo, &["commit", "-qm", "seed"]);
    git(repo, &["branch", "main"]);
    let lane = "epic/delivery-cas-89d85";
    git(repo, &["branch", lane]);
    let root = crate::store::init_cas_dir(repo).unwrap();
    std::fs::write(root.join("config.toml"),
        "[project]\ncanonical_id='cas-src'\n[verification]\nenabled=false\n[qa]\nmode='batch'\n",
    ).unwrap();
    let origin = root.join("origin.git");
    git(repo, &["init", "-q", "--bare", origin.to_str().unwrap()]);
    git(repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(repo, &["push", "-q", "origin", "staging", lane]);
    let worker = "successor";
    let predecessor_branch = "factory/predecessor-cas-89d85";
    let branch = "factory/successor-cas-89d85";
    let checkout = root.join("worktrees").join(worker);
    git(repo, &["worktree", "add", "-qb", branch, checkout.to_str().unwrap(), lane]);
    std::fs::write(checkout.join("old-base.md"), "discarded\n").unwrap();
    git(&checkout, &["add", "old-base.md"]);
    git(&checkout, &["commit", "-qm", "old base"]);
    let old_base = git(&checkout, &["rev-parse", "HEAD"]);
    std::fs::write(checkout.join("delivery.md"), "delivered\n").unwrap();
    git(&checkout, &["add", "delivery.md"]);
    git(&checkout, &["commit", "-qm", "fix(cas-89d85): deliver"]);
    git(&checkout, &["rebase", "--onto", lane, &old_base]);
    git(&checkout, &["push", "-q", "origin", branch]);
    let tip = git(&checkout, &["rev-parse", "HEAD"]);
    assert!(!crate::worktree::GitOperations::new(repo.to_path_buf()).is_ancestor(&old_base, &tip));
    let core = CasCore::with_daemon(root.clone(), None, None);
    core.set_agent_id_for_testing("supervisor".into());
    let agents = core.open_agent_store().unwrap();
    agents.register(&Agent::new_with_role("supervisor".into(), "supervisor".into(), AgentRole::Supervisor)).unwrap();
    agents.register(&Agent::new_with_role(worker.into(), worker.into(), AgentRole::Worker)).unwrap();
    let target = WorkTarget { repo_selector: "project:cas-src".into(), target_branch: lane.into() };
    let mut task = Task::new("cas-89d85".into(), "Delivery takeover".into());
    task.depth = cas_types::TaskDepth::Light;
    task.status = TaskStatus::InProgress;
    task.assignee = Some(worker.into());
    task.deliverables.work_target = Some(target);
    task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target: WorkTarget { repo_selector: "project:cas-src".into(), target_branch: "retired-target".into() },
        assignee: "predecessor".into(), branch: predecessor_branch.into(), base_sha: old_base.clone(),
    });
    for status in [TaskStatus::InProgress, TaskStatus::AwaitingMerge] {
        let mut delivery = task.clone();
        delivery.status = status;
        delivery.deliverables.factory_branch_anchor = Some(old_base.clone());
        let attributed = crate::mcp::tools::core::task::lifecycle::close_ops::task_attribution::started_delivery(repo, &delivery)
            .unwrap().unwrap();
        assert_eq!(attributed.branch, branch);
        assert_eq!(attributed.commits, vec![tip.clone()]);
    }
    core.open_task_store().unwrap().add(&task).unwrap();

    let merged = core.worktree_merge(branch, false, Some(&task.id), false, Some(false), false, None).await.unwrap();
    assert_ne!(merged.is_error, Some(true), "{merged:?}");
    assert_eq!(git(&origin, &["merge-base", lane, &tip]), tip);
    assert_eq!(git(&origin, &["show", &format!("{lane}:delivery.md")]), "delivered");
    git(&origin, &["diff", "--exit-code", &tip, lane]);
    assert!(!checkout.join("old-base.md").exists());
}

#[test]
fn pushed_identity_merge_uses_live_tip_without_an_anchor() {
    let dir = tempfile::tempdir().unwrap();
    let origin = dir.path().join("origin.git");
    let repo = dir.path().join("work");
    std::fs::create_dir(&repo).unwrap();
    git(dir.path(), &["init", "-q", "--bare", origin.to_str().unwrap()]);
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("feature"), "base").unwrap();
    git(&repo, &["add", "feature"]);
    git(&repo, &["commit", "-qm", "base"]);
    git(&repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(&repo, &["push", "-q", "origin", "main"]);
    git(&repo, &["checkout", "-qb", "factory/worker"]);
    let prior = git(&repo, &["rev-parse", "HEAD"]);
    std::fs::write(repo.join("feature"), "delivery").unwrap();
    git(&repo, &["commit", "-qam", "delivery"]);
    git(&repo, &["push", "-q", "origin", "factory/worker"]);
    let tip = git(&repo, &["rev-parse", "HEAD"]);
    let core = CasCore::with_daemon(repo.clone(), None, None);
    let mut task = Task::new("cas-89d85".into(), "Delivery identity".into());
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.parked_branch = Some("factory/worker".into());
    for anchor in [None, Some(prior), Some("d".repeat(40))] {
        task.deliverables.factory_branch_anchor = anchor;
        assert_eq!(core.parked_merge_source_for_task(&repo, "factory/worker", &task, None), Ok(None));
    }
    git(&repo, &["update-ref", "refs/heads/factory/worker", "main"]);
    std::fs::write(repo.join("unsaved"), "keep").unwrap();
    git(&repo, &["checkout", "--detach", &tip]);
    for missing in [false, true] {
        if missing {
            git(&repo, &["update-ref", "-d", "refs/heads/factory/worker"]);
        }
        assert_eq!(core.parked_merge_source_for_task(&repo, "factory/worker", &task, None), Ok(None));
        assert_eq!(git(&repo, &["rev-parse", "factory/worker"]), tip);
        assert_eq!(std::fs::read(repo.join("unsaved")).unwrap(), b"keep");
    }
}

/// cas-a13b: a worker that kept working while parked (commits ahead of the pushed
/// tip, tracked and untracked files unsaved) must not refuse the approved merge.
#[test]
fn approved_tip_merges_over_a_worker_checkout_that_kept_working_cas_a13b() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let (origin, repo, checkout) = (dir.path().join("origin.git"), dir.path().join("lead"), dir.path().join("worker"));
    std::fs::create_dir(&repo).unwrap();
    git(dir.path(), &["init", "-q", "--bare", origin.to_str().unwrap()]);
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join(".gitignore"), ".cas/\n").unwrap();
    std::fs::write(repo.join("feature"), "base").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "base"]);
    git(&repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(&repo, &["push", "-q", "origin", "main"]);
    git(&repo, &["worktree", "add", "-qb", "factory/worker", checkout.to_str().unwrap()]);
    std::fs::write(checkout.join("feature"), "delivery").unwrap();
    git(&checkout, &["commit", "-qam", "delivery"]);
    git(&checkout, &["push", "-q", "origin", "factory/worker"]);
    let pushed = git(&checkout, &["rev-parse", "HEAD"]);
    for extra in ["one", "two"] {
        std::fs::write(checkout.join(extra), extra).unwrap();
        git(&checkout, &["add", extra]);
        git(&checkout, &["commit", "-qm", extra]);
    }
    let local = git(&checkout, &["rev-parse", "HEAD"]);
    std::fs::write(checkout.join("feature"), "edited").unwrap();
    std::fs::write(checkout.join("notes"), "scratch").unwrap();

    let root = crate::store::init_cas_dir(&repo).unwrap();
    env.set("CAS_ROOT", &root);
    let core = CasCore::with_daemon(root.clone(), None, None);
    core.open_agent_store().unwrap()
        .register(&Agent::new_with_role("worker-id".into(), "worker".into(), AgentRole::Worker)).unwrap();
    let mut task = Task::new("cas-a13b".into(), "Parked delivery".into());
    task.status = TaskStatus::AwaitingMerge;
    task.assignee = Some("worker".into());
    task.deliverables.parked_branch = Some("factory/worker".into());
    task.deliverables.factory_branch_anchor = Some(pushed.clone());

    assert_eq!(core.parked_merge_source_for_task(&repo, "factory/worker", &task, None), Ok(None));

    let side = format!("preserved/factory/worker-{}", &local[..8]);
    assert_eq!(git(&repo, &["rev-parse", "factory/worker"]), pushed);
    assert_eq!(git(&checkout, &["branch", "--show-current"]), side);
    assert_eq!(git(&repo, &["rev-parse", &format!("{side}~1")]), local);
    assert_eq!(git(&repo, &["show", &format!("{side}:feature")]), "edited");
    assert_eq!(git(&repo, &["show", &format!("{side}:notes")]), "scratch");
    assert_eq!(git(&checkout, &["status", "--porcelain"]), "");
    let told = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(10).unwrap();
    assert!(told.iter().any(|prompt| prompt.target == "worker" && prompt.prompt.contains(&side)), "{told:?}");
}

/// cas-06f53, replaying cas-6a3e at 8:08 PM ET Nov 7: the pre-merge path
/// merged the delivery and moved the worker's local branch to the merged
/// target, then request-changes reopened the task with its anchor declined
/// and its start base at the merged tip. Local and origin tips differ, yet
/// both are in the target: already merged, not unresolved. A new unpushed
/// commit on top is still a real tip conflict.
#[test]
fn an_already_merged_delivery_resolves_as_merged_cas_06f53() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let (origin, repo) = (dir.path().join("origin.git"), dir.path().join("work"));
    std::fs::create_dir_all(&repo).unwrap();
    git(dir.path(), &["init", "-q", "--bare", origin.to_str().unwrap()]);
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join(".gitignore"), ".cas/\n").unwrap();
    git(&repo, &["add", ".gitignore"]);
    git(&repo, &["commit", "-qm", "seed"]);
    git(&repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(&repo, &["push", "-q", "origin", "main"]);
    let branch = "factory/warm-cobra-73";
    git(&repo, &["checkout", "-qb", branch]);
    std::fs::write(repo.join("purge.rs"), "ids\n").unwrap();
    git(&repo, &["add", "purge.rs"]);
    git(&repo, &["commit", "-qm", "test(cas-6a3e): assert ids"]);
    git(&repo, &["push", "-q", "origin", branch]);
    // The pre-merge path merges the delivery and moves the worker branch
    // to the merged target; origin keeps the delivered tip.
    git(&repo, &["checkout", "-q", "main"]);
    git(&repo, &["merge", "-q", "--no-ff", "-m", "merge cas-6a3e", branch]);
    git(&repo, &["push", "-q", "origin", "main"]);
    let merged = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["branch", "-f", branch, "main"]);

    let cas_dir = crate::store::init_cas_dir(&repo).unwrap();
    env.set("CAS_ROOT", &cas_dir);
    let agents = crate::store::open_agent_store(&cas_dir).unwrap();
    agents.register(&cas_types::Agent::new_with_role(
        "sup-soundwave".into(), "calm-koala-86".into(), cas_types::AgentRole::Supervisor,
    )).unwrap();
    agents.register(&cas_types::Agent::new_with_role(
        "worker-warm-cobra".into(), "warm-cobra-73".into(), cas_types::AgentRole::Worker,
    )).unwrap();
    let core = CasCore::with_daemon(cas_dir.clone(), None, None);
    core.set_agent_id_for_testing("sup-soundwave".into());
    let work_target = cas_types::WorkTarget {
        repo_selector: "project:cas-src".into(),
        target_branch: "main".into(),
    };
    // Reopened by request-changes: in progress, anchor declined, start
    // base at the merged tip.
    let mut task = cas_types::Task::new("cas-6a3e".into(), "Purge wording pins".into());
    task.status = cas_types::TaskStatus::InProgress;
    task.assignee = Some("warm-cobra-73".into());
    task.deliverables.work_target = Some(work_target.clone());
    task.deliverables.factory_branch_anchor = None;
    task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target, assignee: "warm-cobra-73".into(), branch: branch.into(), base_sha: merged.clone(),
    });

    let resolved = core.started_task_merge_source(&repo, Some(&task), branch).unwrap();
    assert!(
        matches!(&resolved, Some(StartedMergeSource::AlreadyMerged { target_tip, .. }) if *target_tip == merged),
        "already merged at {merged}: {}",
        resolved.is_some()
    );

    // Another task started on the same reused lane, local at its base and
    // origin at the prior task's merged tip, has delivered nothing.
    let mut next = task.clone();
    next.id = "cas-0b0e".into();
    assert!(
        !matches!(
            core.started_task_merge_source(&repo, Some(&next), branch),
            Ok(Some(StartedMergeSource::AlreadyMerged { .. }))
        ),
        "a prior task's merged work is not this task's delivery"
    );

    // A freshly started task still at its base (= the target tip), with
    // nothing pushed, delivered nothing and is never reported as merged.
    let fresh = "factory/warm-cobra-73-cas-fresh";
    git(&repo, &["branch", fresh, "main"]);
    let mut started = task.clone();
    if let Some(start) = started.deliverables.factory_branch_start.as_mut() {
        start.branch = fresh.into();
    }
    let empty = core.started_task_merge_source(&repo, Some(&started), fresh);
    assert!(
        !matches!(empty, Ok(Some(StartedMergeSource::AlreadyMerged { .. }))),
        "an empty delivery at its base is not already merged"
    );

    git(&repo, &["checkout", "-q", branch]);
    std::fs::write(repo.join("later.rs"), "unpushed\n").unwrap();
    git(&repo, &["add", "later.rs"]);
    git(&repo, &["commit", "-qm", "test(cas-6a3e): unpushed follow-up"]);
    assert!(
        core.started_task_merge_source(&repo, Some(&task), branch).is_err(),
        "an unpushed commit past the merged delivery is still a tip conflict"
    );
}

/// GH #2103 (G-96), replaying two prowl deliveries: this machine merged a
/// peer delivery once (leaving a local ref at the parked tip T1), the task
/// was returned and the peer pushed T2 on top. The stale local ref is an
/// ancestor of the live origin tip: follow it. Real divergence still refuses.
#[test]
fn a_stale_local_ref_behind_the_live_origin_tip_is_followed_gh_2103() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let (origin, repo) = (dir.path().join("origin.git"), dir.path().join("work"));
    std::fs::create_dir_all(&repo).unwrap();
    git(dir.path(), &["init", "-q", "--bare", origin.to_str().unwrap()]);
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join(".gitignore"), ".cas/\n").unwrap();
    git(&repo, &["add", ".gitignore"]);
    git(&repo, &["commit", "-qm", "seed"]);
    let base = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(&repo, &["push", "-q", "origin", "main"]);
    let branch = "factory/calm-heron-12-cas-2103";
    git(&repo, &["checkout", "-qb", branch]);
    std::fs::write(repo.join("one.rs"), "first\n").unwrap();
    git(&repo, &["add", "one.rs"]);
    git(&repo, &["commit", "-qm", "fix(cas-2103): first park"]);
    git(&repo, &["push", "-q", "origin", branch]);
    git(&repo, &["checkout", "-q", "main"]);
    // The peer reworks and re-parks at T2 on origin.
    let publisher = dir.path().join("peer");
    git(dir.path(), &["clone", "-q", "-b", branch, origin.to_str().unwrap(), publisher.to_str().unwrap()]);
    std::fs::write(publisher.join("two.rs"), "second\n").unwrap();
    git(&publisher, &["add", "two.rs"]);
    git(&publisher, &["commit", "-qm", "fix(cas-2103): rework"]);
    let reparked = git(&publisher, &["rev-parse", "HEAD"]);
    git(&publisher, &["push", "-q", "origin", branch]);

    let cas_dir = crate::store::init_cas_dir(&repo).unwrap();
    std::fs::write(cas_dir.join("config.toml"), "[project]\ncanonical_id = \"cas-src\"\n").unwrap();
    env.set("CAS_ROOT", &cas_dir);
    let agents = crate::store::open_agent_store(&cas_dir).unwrap();
    agents.register(&cas_types::Agent::new_with_role(
        "sup-soundwave".into(), "calm-koala-86".into(), cas_types::AgentRole::Supervisor,
    )).unwrap();
    agents.register(&cas_types::Agent::new_with_role(
        "worker-calm-heron".into(), "calm-heron-12".into(), cas_types::AgentRole::Worker,
    )).unwrap();
    let core = CasCore::with_daemon(cas_dir.clone(), None, None);
    core.set_agent_id_for_testing("sup-soundwave".into());
    let work_target = cas_types::WorkTarget {
        repo_selector: "project:cas-src".into(),
        target_branch: "main".into(),
    };
    let mut task = cas_types::Task::new("cas-2103".into(), "Peer delivery".into());
    task.status = cas_types::TaskStatus::InProgress;
    task.assignee = Some("calm-heron-12".into());
    task.deliverables.work_target = Some(work_target.clone());
    task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target, assignee: "calm-heron-12".into(), branch: branch.into(), base_sha: base,
    });

    // This machine's ref was left at T1 by the earlier merge attempt.
    let stale = git(&repo, &["rev-parse", branch]);
    assert_ne!(stale, reparked);
    let resolved = core.started_task_merge_source(&repo, Some(&task), branch)
        .expect("a local ref that is an ancestor of origin is not a conflict");
    assert!(
        matches!(&resolved, Some(StartedMergeSource::Merge(source)) if source.anchor == reparked),
        "merges the re-parked tip"
    );
    assert_eq!(git(&repo, &["rev-parse", branch]), reparked, "stale ref fast-forwarded");

    // Independent local work is real divergence: refuse and keep it.
    git(&repo, &["checkout", "-q", branch]);
    std::fs::write(repo.join("local.rs"), "local\n").unwrap();
    git(&repo, &["add", "local.rs"]);
    git(&repo, &["commit", "-qm", "local-only"]);
    let local = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["checkout", "-q", "main"]);
    std::fs::write(publisher.join("three.rs"), "third\n").unwrap();
    git(&publisher, &["add", "three.rs"]);
    git(&publisher, &["commit", "-qm", "fix(cas-2103): more rework"]);
    git(&publisher, &["push", "-q", "origin", branch]);
    assert!(core.started_task_merge_source(&repo, Some(&task), branch).is_err());
    assert_eq!(git(&repo, &["rev-parse", branch]), local, "divergent local work is kept");
}

/// cas-6b42 (GH #1634), replaying cas-aa10: prowl's worker parked a
/// delivery that soundwave's store still showed in progress. That merge
/// names the peer instead of "branch missing"; once the park syncs, the
/// pushed branch resolves at the recorded tip without a local worktree.
#[tokio::test]
async fn a_peer_machine_delivery_merges_from_origin_at_its_recorded_tip_cas_6b42() {
    use crate::cloud::{CloudConfig, CloudSyncer, CloudSyncerConfig, SyncQueue};
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::{method, path}};
    for team in [false, true] {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let (origin, repo) = (dir.path().join("origin.git"), dir.path().join("work"));
    std::fs::create_dir_all(&repo).unwrap();
    git(dir.path(), &["init", "-q", "--bare", origin.to_str().unwrap()]);
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "Cassy Test"]);
    git(&repo, &["config", "user.email", "cas-test@example.invalid"]);
    std::fs::write(repo.join(".gitignore"), ".cas/\n").unwrap();
    git(&repo, &["add", ".gitignore"]);
    git(&repo, &["commit", "-qm", "seed"]);
    let base = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(&repo, &["push", "-q", "origin", "main"]);
    let branch = "factory/lively-eagle-82";
    git(&repo, &["checkout", "-qb", branch]);
    std::fs::write(repo.join("startup.rs"), "submit\n").unwrap();
    git(&repo, &["add", "startup.rs"]);
    git(&repo, &["commit", "-qm", "fix(cas-aa10): submit the startup brief"]);
    let anchor = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["push", "-q", "origin", branch]);
    // The delivery lives on prowl: no local branch, no local worktree.
    git(&repo, &["checkout", "-q", "main"]);
    git(&repo, &["branch", "-D", branch]);

    let cas_dir = crate::store::init_cas_dir(&repo).unwrap();
    env.set("CAS_ROOT", &cas_dir);
    std::fs::write(
        cas_dir.join("config.toml"),
        "[project]\ncanonical_id='cas-src'\n[verification]\nenabled=false\n",
    ).unwrap();
    let agents = crate::store::open_agent_store(&cas_dir).unwrap();
    agents.register(&cas_types::Agent::new_with_role(
        "sup-soundwave".into(), "calm-koala-86".into(), cas_types::AgentRole::Supervisor,
    )).unwrap();
    let mut peer = cas_types::Agent::new_with_role(
        "peer-worker".into(), "lively-eagle-82".into(), cas_types::AgentRole::Worker,
    );
    peer.machine_id = Some("prowl-machine-cas-6b42".into());
    agents.register(&peer).unwrap();
    let core = CasCore::with_daemon(cas_dir.clone(), None, None);
    core.set_agent_id_for_testing("sup-soundwave".into());

    let work_target = cas_types::WorkTarget {
        repo_selector: "project:cas-src".into(),
        target_branch: "main".into(),
    };
    let mut task = cas_types::Task::new("cas-aa10".into(), "Startup brief submits".into());
    task.origin_project = Some("cas-src".into());
    task.status = cas_types::TaskStatus::InProgress;
    task.assignee = Some("lively-eagle-82".into());
    task.deliverables.work_target = Some(work_target.clone());
    task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target, assignee: "lively-eagle-82".into(), branch: branch.into(), base_sha: base,
    });
    let refused = core.started_task_merge_source(&repo, Some(&task), "lively-eagle-82")
        .err().expect("a locally in-progress peer delivery is never merged here");
    assert!(refused.message.contains("prowl-machine-cas-6b42") && refused.message.contains("lively-eagle-82"), "{refused:?}");

    // GH #2214: the train owner's later note must not hide the builder's
    // completed park. Exercise actual stores and HTTP pull rather than
    // fabricating AwaitingMerge in the merge owner's store.
    let builder = tempfile::tempdir().unwrap();
    let builder_root = crate::store::init_cas_dir(builder.path()).unwrap();
    let builder_tasks = crate::store::open_task_store_local(&builder_root).unwrap();
    let mut parked = task.clone();
    let parked_at = chrono::Utc::now() - chrono::Duration::minutes(2);
    parked.status = cas_types::TaskStatus::AwaitingMerge;
    parked.deliverables.record_park(Some(branch), Some(&anchor), parked.assignee.as_deref());
    parked.notes = crate::mcp::tools::core::task::audit::parked_note(parked_at, "MERGE REQUIRED");
    parked.updated_at = parked_at;
    builder_tasks.add(&parked).unwrap();
    let parked = builder_tasks.get(&parked.id).unwrap();
    let tasks = crate::store::open_task_store_local(&cas_dir).unwrap();
    task.title = "Newer owner bookkeeping".into();
    tasks.add(&task).unwrap();
    let owner_note = "[2026-11-21 22:00] Train owner bookkeeping after peer park";
    tasks.append_note(&task.id, owner_note).unwrap();
    let baseline = tasks.get(&task.id).unwrap();
    assert!(baseline.updated_at > parked.updated_at);
    let server = MockServer::start().await;
    let endpoint = if team { "/api/teams/park-team/sync/pull" } else { "/api/sync/pull" };
    let queue = std::sync::Arc::new(SyncQueue::open(&cas_dir).unwrap());
    queue.init().unwrap();
    let entries = crate::store::open_store_local(&cas_dir).unwrap();
    let rules = crate::store::open_rule_store_local(&cas_dir).unwrap();
    let skills = crate::store::open_skill_store_local(&cas_dir).unwrap();
    for case in ["cycle", "foreign", "branch", "assignee", "target", "start", "declined", "no-audit", "rework", "open", "local-wins", "valid"] {
        let mut receiver = baseline.clone();
        let mut incoming = parked.clone();
        match case {
            "cycle" => receiver.deliverables.delivery_cycle += 1,
            "foreign" => incoming.origin_project = Some("another-project".into()),
            "branch" => incoming.deliverables.parked_branch = Some("factory/another-worker".into()),
            "assignee" => incoming.assignee = Some("another-worker".into()),
            "target" => incoming.deliverables.work_target.as_mut().unwrap().target_branch = "epic/other".into(),
            "start" => incoming.deliverables.factory_branch_start.as_mut().unwrap().base_sha = "c".repeat(40),
            "declined" => receiver.deliverables.declined_factory_branch_anchors = Some(vec![anchor.clone()]),
            "no-audit" => incoming.notes.clear(),
            "rework" => receiver.notes.push_str(&format!("\n\n[{}] {} actor=owner reason=rework",
                chrono::Utc::now().format("%Y-%m-%d %H:%M"), crate::mcp::tools::core::task::audit::REOPENED)),
            "open" => receiver.status = cas_types::TaskStatus::Open,
            _ => {}
        }
        // Each row is an independent fixture. A stale unguarded reset
        // correctly unions prior notes (cas-3045), which would leak the
        // preceding rework decision into the next case.
        // Without a baseline the save replaces the whole row (cas-d209).
        receiver.baseline = Default::default();
        let current = tasks.get(&receiver.id).unwrap();
        tasks.update_if_current(&receiver, &current).unwrap();
        server.reset().await;
        Mock::given(method("GET")).and(path(endpoint))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "tasks":[incoming], "team_id":"park-team", "pulled_at":chrono::Utc::now().to_rfc3339(), "status":"ok"
            }))).mount(&server).await;
        let syncer = CloudSyncer::new_for_project(queue.clone(), CloudConfig {
            endpoint:server.uri(), token:Some("fixture-token".into()), ..Default::default()
        }, CloudSyncerConfig {
            team_conflict_resolution: if case == "local-wins" { crate::cloud::ConflictResolution::LocalWins }
                else { crate::cloud::ConflictResolution::KeepRecent }, ..Default::default()
        }, "cas-src".into(), &cas_dir);
        let result = if team {
            syncer.pull_team("park-team", "cas-src", &*entries, &*tasks, &*rules, &*skills)
        } else {
            syncer.pull(&*entries, &*tasks, &*rules, &*skills,
                &*crate::store::open_spec_store(&cas_dir).unwrap(), &*crate::store::open_event_store(&cas_dir).unwrap(),
                &*crate::store::open_prompt_store(&cas_dir).unwrap(), &*crate::store::open_file_change_store(&cas_dir).unwrap(),
                &*crate::store::open_commit_link_store(&cas_dir).unwrap())
        }.unwrap();
        assert!(result.errors.is_empty(), "{case}: {result:?}");
        let resolves = case == "valid" || (case == "local-wins" && !team);
        assert_eq!(core.parked_delivery_for_worker("lively-eagle-82").is_ok(), resolves, "team={team} {case}");
        let received = tasks.get(&task.id).unwrap();
        assert_eq!(received.title, receiver.title);
        if !resolves { assert!(received.lifecycle_matches(&receiver), "team={team} {case}"); }
    }
    task = tasks.get(&task.id).unwrap();
    // Drive the same G-96 resolver which rejects the incident's unsynced
    // InProgress row, then consume the exact pushed branch/anchor below.
    let bound = core.parked_delivery_for_worker("lively-eagle-82")
        .expect("Cloud park reaches merge admission");
    assert_eq!(bound.0.id, task.id);
    assert!(task.notes.contains(owner_note));
    assert_eq!(task.deliverables.parked_branch.as_deref(), Some(branch));
    assert_eq!(task.deliverables.factory_branch_anchor.as_deref(), Some(anchor.as_str()));
    let manager = crate::worktree::WorktreeManager::new(&repo, Default::default()).unwrap();
    let source = core.task_merge_source(&manager, Some(&task), "lively-eagle-82").unwrap();
    let remote = core
        .prepare_remote_merge_source(&manager, Some(&task), "lively-eagle-82", Some(false), source.as_ref())
        .unwrap()
        .expect("the synced peer delivery resolves from origin");
    assert_eq!((remote.branch.as_str(), remote.anchor.as_str()), (branch, anchor.as_str()));
    assert_eq!(git(&repo, &["rev-parse", branch]), anchor, "bound at the recorded tip");

    // Peer re-parks after rework: origin and the new task anchor advance,
    // but the merge machine still has the previously hydrated local ref.
    let publisher = dir.path().join("peer");
    git(dir.path(), &["clone", "-q", "-b", branch, origin.to_str().unwrap(), publisher.to_str().unwrap()]);
    std::fs::write(publisher.join("startup.rs"), "reworked\n").unwrap();
    git(&publisher, &["commit", "-qam", "peer rework"]);
    let reworked = git(&publisher, &["rev-parse", "HEAD"]);
    git(&publisher, &["push", "-q", "origin", branch]);
    task.deliverables.factory_branch_anchor = Some(reworked.clone());
    core.open_task_store().unwrap().update(&task).unwrap();
    let source = core.task_merge_source(&manager, Some(&task), "lively-eagle-82").unwrap();
    let remote = core.prepare_remote_merge_source(&manager, Some(&task), "lively-eagle-82",
        Some(false), source.as_ref()).expect("a stale ancestor ref must follow the anchored peer re-park").unwrap();
    assert_eq!(remote.anchor, reworked);
    assert_eq!(git(&repo, &["rev-parse", branch]), reworked);

    // Independent local and peer commits must still refuse, preserving
    // the local work instead of resetting it to the newer remote anchor.
    git(&repo, &["checkout", "-q", branch]);
    std::fs::write(repo.join("local-only.rs"), "local work\n").unwrap();
    git(&repo, &["add", "local-only.rs"]);
    git(&repo, &["commit", "-qm", "local follow-up"]);
    let local = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["checkout", "-q", "main"]);
    std::fs::write(publisher.join("startup.rs"), "next peer rework\n").unwrap();
    git(&publisher, &["commit", "-qam", "next peer rework"]);
    let peer = git(&publisher, &["rev-parse", "HEAD"]);
    git(&publisher, &["push", "-q", "origin", branch]);
    task.deliverables.factory_branch_anchor = Some(peer.clone());
    core.open_task_store().unwrap().update(&task).unwrap();
    let source = core.task_merge_source(&manager, Some(&task), "lively-eagle-82").unwrap();
    let refused = core.prepare_remote_merge_source(&manager, Some(&task), "lively-eagle-82",
        Some(false), source.as_ref()).err().expect("divergent local work must be retained");
    assert_eq!(refused.code, rmcp::model::ErrorCode::INVALID_PARAMS);
    assert_eq!(git(&repo, &["rev-parse", branch]), local);
    assert_eq!(git(&repo, &["rev-parse", &format!("origin/{branch}")]), peer);

    if !team {
        let checkout = dir.path().join("worker-checkout");
        let worktrees = crate::store::open_worktree_store(&cas_dir).unwrap();
        worktrees.add(&cas_types::Worktree::new(
            "peer-row".into(), branch.into(), "main".into(), checkout.clone(),
        )).unwrap();
        let merge = || core.worktree_merge(branch, false, Some(&task.id), false, None, false, None);
        let target_before = git(&repo, &["rev-parse", "main"]);
        git(&repo, &["branch", "-D", branch]);

        std::fs::write(publisher.join("startup.rs"), "unparked remote change\n").unwrap();
        git(&publisher, &["commit", "-qam", "unparked remote change"]);
        git(&publisher, &["push", "-q", "origin", branch]);
        let pushed_tip = git(&publisher, &["rev-parse", "HEAD"]);
        git(&publisher, &["push", "-q", "origin", "--delete", branch]);
        let missing = merge().await.expect_err("a missing origin ref must refuse");
        assert_eq!(git(&repo, &["rev-parse", "main"]), target_before);
        assert_eq!(git(&origin, &["rev-parse", "main"]), target_before);
        assert_eq!(git(&repo, &["branch", "--list", branch]), "");
        assert_eq!(tasks.get(&task.id).unwrap().deliverables.factory_branch_anchor.as_deref(), Some(peer.as_str()));

        git(&publisher, &["push", "-q", "origin", &format!("{pushed_tip}:refs/heads/{branch}")]);
        task.deliverables.mint_or_append(&pushed_tip);
        tasks.update(&task).unwrap();
        merge().await.expect("the stale row must not hide the re-parked delivery");
        assert_eq!(git(&origin, &["merge-base", "main", &pushed_tip]), pushed_tip);
        git(&origin, &["diff", "--exit-code", &pushed_tip, "main"]);
        assert!(!checkout.exists());
        assert_eq!(worktrees.get("peer-row").unwrap().status, cas_types::WorktreeStatus::Active);
        assert_eq!(missing.code, rmcp::model::ErrorCode::INVALID_PARAMS);
    }
    }
}

/// GH #1689/#1692: an epic child whose task target is the repository's
/// integration branch (`staging`, also the epic's base) merges into the
/// epic lane. The G-102 repository binding compared the task's raw target
/// against that resolved lane and refused the child as a "repository
/// mismatch" although both name one repository and checkout.
#[tokio::test]
async fn an_epic_child_targeting_the_epic_base_merges_to_its_lane_gh_1689() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    for key in ["CAS_ROOT", "CAS_CLONE_PATH", "CAS_AGENT_ROLE", "CAS_AGENT_NAME", "CAS_FACTORY_SESSION", "CAS_SESSION_ID"] {
        env.remove(key);
    }
    let repo = tempfile::tempdir().unwrap();
    let path = repo.path();
    git(path, &["init", "-qb", "staging"]);
    git(path, &["config", "user.name", "Cassy Test"]);
    git(path, &["config", "user.email", "cas-test@example.invalid"]);
    std::fs::write(path.join(".gitignore"), ".cas/\n").unwrap();
    std::fs::write(path.join("shared.md"), "base\n").unwrap();
    git(path, &["add", "."]);
    git(path, &["commit", "-qm", "seed"]);
    git(path, &["branch", "main"]);
    let lane = "epic/rebuild-cas-0ab0";
    git(path, &["branch", lane]);
    let root = crate::store::init_cas_dir(path).unwrap();
    std::fs::write(
        root.join("config.toml"),
        "[project]\ncanonical_id = \"cas-src\"\n[verification]\nenabled=false\n[qa]\nmode='batch'\n",
    ).unwrap();
    let origin = root.join("origin.git");
    git(path, &["init", "-q", "--bare", origin.to_str().unwrap()]);
    git(path, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(path, &["push", "-q", "origin", "staging", lane]);
    let worker = "cosmic-newt-36";
    let branch = format!("factory/{worker}");
    let checkout = root.join("worktrees").join(worker);
    git(path, &["worktree", "add", "-qb", &branch, checkout.to_str().unwrap(), lane]);
    std::fs::write(checkout.join("delivery.md"), "delivered\n").unwrap();
    git(&checkout, &["add", "delivery.md"]);
    git(&checkout, &["commit", "-qm", "fix(cas-ff46): deliver"]);
    git(&checkout, &["push", "-q", "origin", &branch]);
    let tip = git(&checkout, &["rev-parse", "HEAD"]);

    let core = CasCore::with_daemon(root.clone(), None, None);
    core.set_agent_id_for_testing("supervisor".into());
    let agents = core.open_agent_store().unwrap();
    let mut supervisor = Agent::new("supervisor".into(), "supervisor".into());
    supervisor.role = AgentRole::Supervisor;
    agents.register(&supervisor).unwrap();
    let mut agent = Agent::new(worker.into(), worker.into());
    agent.role = AgentRole::Worker;
    agent.metadata.insert("clone_path".into(), checkout.to_string_lossy().into_owned());
    agents.register(&agent).unwrap();

    let target = WorkTarget { repo_selector: "project:cas-src".into(), target_branch: "staging".into() };
    let tasks = core.open_task_store().unwrap();
    let mut epic = Task::new("cas-0ab0".into(), "rebuild".into());
    epic.task_type = TaskType::Epic;
    epic.branch = Some(lane.into());
    epic.deliverables.work_target = Some(target.clone());
    tasks.add(&epic).unwrap();
    let mut task = Task::new("cas-ff46".into(), "child".into());
    task.depth = cas_types::TaskDepth::Light;
    task.status = TaskStatus::AwaitingMerge;
    task.assignee = Some(worker.into());
    task.deliverables.work_target = Some(target);
    task.deliverables.factory_branch_anchor = Some(tip.clone());
    task.deliverables.parked_branch = Some(branch.clone());
    tasks.create_atomic(&task, &[], Some(&epic.id), None).unwrap();

    // cas-eaaa: a failed origin read is reported as such, not as unpushed work.
    // Only the first read fails; origin answers every later one.
    let failed = root.join("first-read-failed");
    git(path, &["config", "remote.origin.uploadpack", &format!(
        "f() {{ test -e '{0}' || {{ touch '{0}'; exit 1; }}; git upload-pack \"$@\"; }}; f", failed.display(),
    )]);
    let refs = git(path, &["for-each-ref"]);
    let unread = core.worktree_merge(&branch, false, Some("cas-ff46"), false, None, false, None).await
        .expect_err("an unreadable origin cannot approve a merge");
    assert!(failed.exists());
    assert_eq!(unread.code, rmcp::model::ErrorCode::INTERNAL_ERROR, "{unread}");
    assert!(crate::gates::codes_in(&unread.message).is_empty(), "{unread}");
    assert_eq!(git(path, &["for-each-ref"]), refs);
    assert_eq!(tasks.get("cas-ff46").unwrap().status, TaskStatus::AwaitingMerge);

    let merged = core.worktree_merge(&branch, false, Some("cas-ff46"), false, None, false, None).await;
    let refusal = merged.as_ref().err().map(|error| error.message.to_string());
    assert!(
        refusal.as_deref().is_none_or(|message| !message.contains("G-102")),
        "{refusal:?}"
    );
    assert!(
        crate::worktree::GitOperations::new(path.to_path_buf()).is_ancestor(&tip, lane),
        "delivery reaches the epic lane: {refusal:?}"
    );
}

#[tokio::test]
async fn an_exact_sha_merge_ignores_a_checkout_that_kept_working_cas_a13b() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    for key in ["CAS_ROOT", "CAS_CLONE_PATH", "CAS_AGENT_ROLE", "CAS_AGENT_NAME", "CAS_FACTORY_SESSION", "CAS_SESSION_ID"] {
        env.remove(key);
    }
    let repo = tempfile::tempdir().unwrap();
    let path = repo.path();
    git(path, &["init", "-qb", "staging"]);
    git(path, &["config", "user.name", "Cassy Test"]);
    git(path, &["config", "user.email", "cas-test@example.invalid"]);
    std::fs::write(path.join(".gitignore"), ".cas/\n").unwrap();
    git(path, &["add", "."]);
    git(path, &["commit", "-qm", "seed"]);
    git(path, &["branch", "main"]);
    let lane = "epic/rebuild-cas-a13b";
    git(path, &["branch", lane]);
    let root = crate::store::init_cas_dir(path).unwrap();
    std::fs::write(
        root.join("config.toml"),
        "[project]\ncanonical_id = \"cas-src\"\n[verification]\nenabled=false\n[qa]\nmode='batch'\n",
    ).unwrap();
    let origin = root.join("origin.git");
    git(path, &["init", "-q", "--bare", origin.to_str().unwrap()]);
    git(path, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(path, &["push", "-q", "origin", "staging", lane]);
    let worker = "cosmic-newt-37";
    let branch = format!("factory/{worker}");
    let checkout = root.join("worktrees").join(worker);
    git(path, &["worktree", "add", "-qb", &branch, checkout.to_str().unwrap(), lane]);
    std::fs::write(checkout.join("delivery.md"), "delivered\n").unwrap();
    git(&checkout, &["add", "delivery.md"]);
    git(&checkout, &["commit", "-qm", "fix(cas-a13b): deliver"]);
    git(&checkout, &["push", "-q", "origin", &branch]);
    let tip = git(&checkout, &["rev-parse", "HEAD"]);
    std::fs::write(checkout.join("later.md"), "later\n").unwrap();
    git(&checkout, &["add", "later.md"]);
    git(&checkout, &["commit", "-qm", "later"]);
    let local = git(&checkout, &["rev-parse", "HEAD"]);
    std::fs::write(checkout.join("wip.md"), "staged\n").unwrap();
    git(&checkout, &["add", "wip.md"]);
    std::fs::write(checkout.join("wip.md"), "edited\n").unwrap();

    let core = CasCore::with_daemon(root.clone(), None, None);
    core.set_agent_id_for_testing("supervisor".into());
    let agents = core.open_agent_store().unwrap();
    let mut supervisor = Agent::new("supervisor".into(), "supervisor".into());
    supervisor.role = AgentRole::Supervisor;
    agents.register(&supervisor).unwrap();
    let mut agent = Agent::new(worker.into(), worker.into());
    agent.role = AgentRole::Worker;
    agent.metadata.insert("clone_path".into(), checkout.to_string_lossy().into_owned());
    agents.register(&agent).unwrap();

    let target = WorkTarget { repo_selector: "project:cas-src".into(), target_branch: "staging".into() };
    let tasks = core.open_task_store().unwrap();
    let mut epic = Task::new("cas-0a13".into(), "rebuild".into());
    epic.task_type = TaskType::Epic;
    epic.branch = Some(lane.into());
    epic.deliverables.work_target = Some(target.clone());
    tasks.add(&epic).unwrap();
    let mut task = Task::new("cas-a13b".into(), "child".into());
    task.depth = cas_types::TaskDepth::Light;
    task.status = TaskStatus::AwaitingMerge;
    task.assignee = Some(worker.into());
    task.deliverables.work_target = Some(target);
    task.deliverables.factory_branch_anchor = Some(tip.clone());
    task.deliverables.parked_branch = Some(branch.clone());
    tasks.create_atomic(&task, &[], Some(&epic.id), None).unwrap();

    let merged = core.worktree_merge(&tip, false, Some("cas-a13b"), false, None, false, None).await;
    let refusal = merged.as_ref().err().map(|error| error.message.to_string());
    let git_ops = crate::worktree::GitOperations::new(path.to_path_buf());
    assert!(git_ops.is_ancestor(&tip, lane), "the approved SHA reaches the lane: {refusal:?}");
    assert!(!git_ops.is_ancestor(&local, lane), "work past the approved SHA stays out");
    let side = format!("preserved/{branch}-{}", &local[..8]);
    assert_eq!(git(path, &["rev-parse", &format!("{side}~2")]), local);
    assert_eq!(git(path, &["show", &format!("{side}~1:wip.md")]), "staged");
    assert_eq!(git(path, &["show", &format!("{side}:wip.md")]), "edited");
}
