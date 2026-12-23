//! `worktree_peer_delivery` tests that need nothing from the `cas` application.

use crate::CasCore;
use crate::tools::core::workflow::worktree_ops::StartedMergeSource;
use cas_types::{Agent, AgentRole, Task, TaskStatus, WorkTarget};
use wiremock::matchers::path;
use crate::test_fixtures::worktree_peer_delivery::*;

#[tokio::test]
async fn refuses_a_moved_origin_tip_for_a_parked_peer_delivery_cas_8083() {
    merge_shut_down_peer_delivery(true, true, None, true).await;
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
