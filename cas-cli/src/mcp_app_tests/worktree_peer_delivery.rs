//! MCP tests from `crates/cas-mcp-server/src/tools/core/workflow/worktree_ops/cas_6b42_peer_delivery_tests.rs` that need the `cas` application.

use crate::mcp::CasCore;
use cas_types::{Agent, AgentRole, Task, TaskStatus, TaskType, WorkTarget};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};
pub(super) use crate::mcp::test_fixtures::worktree_peer_delivery::*;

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
