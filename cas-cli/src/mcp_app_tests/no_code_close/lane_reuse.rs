//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops/no_code_close_tests/lane_reuse.rs` that need the `cas` application.
use crate::mcp_app_tests::no_code_close::*;
use crate::git_evidence::git_ref_exists;
use crate::mcp::tools::core::task::lifecycle::close_ops::{
    MergeRealityOutcome, check_close_merge_reality, close_measured_factory_branch, commit_is_merged_into_parent,
    resolve_close_delivery_branch,
};

/// A reset starts at the target tip, without inheriting target history as
/// delivery evidence when the no-delivery verdict is consumed.
#[tokio::test]
async fn reset_reused_lane_no_delivery_closes_after_approval_cas_d4d8() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    let repo = f.dir.path();
    let worker_path = f.cas_dir().join("worktrees").join(WORKER);
    git(repo, &["merge", "-q", "--ff-only", LANE]);
    git(repo, &["push", "-q", "origin", "main"]);
    let agents = open_agent_store(&f.cas_dir()).unwrap();
    let mut worker = agents.get("nocode-worker-session").unwrap();
    worker.metadata.insert("clone_path".into(), worker_path.display().to_string());
    agents.update(&worker).unwrap();
    let mut config = crate::config::Config::load(&f.cas_dir()).unwrap();
    config.set("verification.enabled", "true").unwrap();
    config.save(&f.cas_dir()).unwrap();
    env.set("CAS_FACTORY_SUPERVISOR_CLI", "codex");
    let id = "cas-d4d8";
    let mut task = assigned(id, TaskType::Task, "main");
    task.status = TaskStatus::Open;
    f.put(&task);
    let started = call(&f.worker, serde_json::json!({"action":"start", "id":id})).await;
    assert_eq!(f.task(id).status, TaskStatus::InProgress, "{started}");

    // A hold and target merge happen without any delivery from this task.
    let original = f.task(id).deliverables.factory_branch_start.unwrap();
    let mut held = f.task(id);
    held.status = TaskStatus::Open;
    f.put(&held);
    std::fs::write(repo.join("integrated.rs"), "pub fn integrated() {}\n").unwrap();
    git(repo, &["add", "integrated.rs"]);
    git(repo, &["commit", "-q", "-m", "fix(cas-a0b1): integrated sibling delivery"]);
    git(repo, &["push", "-q", "origin", "main"]);
    let target = git(repo, &["rev-parse", "HEAD"]);
    assert_ne!(original.base_sha, target);
    // The incident's target checkout lagged origin. Start resets the lane to
    // origin/main, while dispatch must not treat that integrated tip as work.
    git(repo, &["reset", "--hard", &original.base_sha]);
    assert_eq!(git(repo, &["rev-parse", "main"]), original.base_sha);
    assert_eq!(git(repo, &["rev-parse", "origin/main"]), target);
    let restarted = call(&f.worker, serde_json::json!({"action":"start", "id":id, "full":true})).await;
    assert!(restarted.contains("REUSED FACTORY BRANCH RESET"), "{restarted}");
    assert_eq!(git(&worker_path, &["rev-parse", "HEAD"]), target);

    let request = serde_json::json!({
        "action":"close", "id":id, "no_delivery":true,
        "reason":"Read-only diagnosis completed without delivery",
    });
    let pending = call(&f.worker, request.clone()).await;
    assert!(pending.contains("VERIFICATION REQUIRED"), "{pending}");
    let dispatch = cas_store::get_latest_verification_dispatch(&f.cas_dir(), id).unwrap().unwrap();
    let mut verdict = cas_types::Verification::approved(
        "ver-reset-no-delivery".into(), id.into(), "Read-only diagnosis approved".into(),
    );
    verdict.provenance = cas_types::VerificationProvenance::SupervisorDirect;
    verdict.agent_id = Some("nocode-supervisor-session".into());
    verdict.issuer_agent_id = verdict.agent_id.clone();
    verdict.dispatch_id = Some(dispatch.id.clone());
    use cas_store::VerificationStore;
    cas_store::SqliteVerificationStore::open(&f.cas_dir()).unwrap().add(&verdict).unwrap();
    let conn = rusqlite::Connection::open(f.cas_dir().join("cas.db")).unwrap();
    cas_store::resolve_verification_dispatch_with_conn(
        &conn, &dispatch.id, "nocode-supervisor-session", None, true,
    ).unwrap();
    let closed = call(&f.worker, request).await;
    assert_closed_without_lane(&f, id, &closed);
    assert_eq!(f.task(id).deliverables.factory_branch_start.unwrap().base_sha, target);
    assert!(dispatch.repository.unwrap().anchor_commits.is_empty());
}

/// GH #1673: retargeting an unmodified task lane must allow a supervisor to
/// bind its clean replacement before the worker has to commit any delivery.
#[tokio::test]
async fn retarget_empty_branch_rebind_then_start_gh1673() {
    for obstruction in ["old-commit", "historical-anchor", "dirty", "stale-target", "none"] {
        let mut env = TestEnvGuard::temp_home();
        let f = fixture(&mut env, "main");
        let repo = f.dir.path();
        let id = "cas-a4a7";
        let checkout = f.cas_dir().join("worktrees").join(WORKER);
        let lane = format!("{LANE}-{id}");
        git(&checkout, &["checkout", "-q", "-b", &lane, "main"]);
        let agents = open_agent_store(&f.cas_dir()).unwrap();
        let mut agent = agents.get("nocode-worker-session").unwrap();
        agent.metadata.insert("clone_path".into(), checkout.display().to_string());
        agents.update(&agent).unwrap();
        let mut task = assigned(id, TaskType::Bug, "main");
        task.status = TaskStatus::Open;
        f.put(&task);
        let started = call(&f.worker, serde_json::json!({"action":"start", "id":id})).await;
        assert_eq!(f.task(id).status, TaskStatus::InProgress, "{started}");
        let original = f.task(id).deliverables.factory_branch_start.unwrap();
        if obstruction == "old-commit" {
            std::fs::write(checkout.join("own.rs"), "pub fn own() {}\n").unwrap();
            git(&checkout, &["add", "own.rs"]);
            git(&checkout, &["commit", "-qm", "fix(cas-a4a7): existing work"]);
        }
        let old_tip = git(&checkout, &["rev-parse", "HEAD"]);
        git(repo, &["checkout", "-q", "-b", "new-target"]);
        std::fs::write(repo.join("target.rs"), "pub fn target() {}\n").unwrap();
        git(repo, &["add", "target.rs"]);
        git(repo, &["commit", "-qm", "target history"]);
        git(repo, &["push", "-q", "origin", "new-target"]);
        let target_tip = git(repo, &["rev-parse", "HEAD"]);
        let updated = call(&f.supervisor, serde_json::json!({
            "action":"update", "id":id, "proof_scope_fix":true,
            "target_branch":"new-target", "reason":"Move the task to its new release train",
        })).await;
        assert_eq!(f.task(id).status, TaskStatus::Open, "{updated}");
        let restarted = call(&f.worker, serde_json::json!({"action":"start", "id":id})).await;
        assert_eq!(f.task(id).status, TaskStatus::InProgress, "{restarted}");
        assert_eq!(f.task(id).deliverables.factory_branch_start.as_ref(), Some(&original));

        let replacement = format!("{lane}-retarget");
        let base = if obstruction == "stale-target" { "main" } else { "new-target" };
        git(&checkout, &["checkout", "-q", "-b", &replacement, base]);
        if obstruction == "dirty" {
            std::fs::write(checkout.join("target.rs"), "uncommitted work\n").unwrap();
        }
        if obstruction == "historical-anchor" {
            let mut task = f.task(id);
            task.deliverables.historical_factory_branch_anchors.push(old_tip.clone());
            f.put(&task);
        }
        let before = f.task(id);
        let rebound = f.supervisor.task(Parameters(serde_json::from_value(serde_json::json!({
            "action":"rebind_branch", "id":id, "branch":replacement,
            "reason":"Approve the empty replacement from the new target",
        })).unwrap())).await;
        if matches!(obstruction, "dirty" | "stale-target") {
            assert!(rebound.is_err(), "{obstruction}: {rebound:?}");
            assert_eq!(serde_json::to_value(f.task(id).deliverables).unwrap(),
                serde_json::to_value(before.deliverables).unwrap(), "{obstruction}");
        } else {
            assert!(rebound.is_ok(), "{rebound:?}");
            let restarted = call(&f.worker, serde_json::json!({"action":"start", "id":id})).await;
            let task = f.task(id);
            assert_eq!(task.status, TaskStatus::InProgress, "{restarted}");
            let start = task.deliverables.factory_branch_start.unwrap();
            assert_eq!(start.branch, replacement);
            assert_eq!(start.base_sha, target_tip);
            assert_eq!(Some(start.work_target), task.deliverables.work_target);
            assert_eq!(start.assignee, WORKER);
            assert!(task.deliverables.factory_branch_anchor.is_none());
            assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), target_tip);
            // cas-db91 (GH #1698): close judges the rebound lane, not the original.
            // The approved empty replacement has no commits and is unpushed, so G-81
            // refuses it by name, where the original lane would be named instead.
            assert_eq!(close_measured_factory_branch(repo, &f.task(id), WORKER).trim_start_matches("origin/"), replacement);
            let MergeRealityOutcome::Refuse(message) = check_close_merge_reality(repo, &f.task(id), WORKER, "new-target") else {
                panic!("G-81 must judge the empty rebound lane");
            };
            assert!(message.contains(&replacement), "{message}");
        }
        assert_eq!(git(repo, &["rev-parse", &lane]), old_tip, "{obstruction}");
    }
}

/// GH #2157: reject a divergent base migration before the worker resets its
/// old lane, then execute the supported recovery and park its scoped delivery.
#[tokio::test]
async fn divergent_unparked_retarget_has_executable_recovery_gh2157() {
    let mut env = TestEnvGuard::temp_home();
    for obstruction in ["open", "clean", "dirty", "foreign"] {
        let f = fixture(&mut env, "main");
        let repo = f.dir.path();
        let fork = git(repo, &["rev-parse", "main"]);
        std::fs::write(repo.join("old.md"), "old integration history\n").unwrap();
        git(repo, &["add", "old.md"]);
        git(repo, &["commit", "-qm", "old integration"]);
        git(repo, &["push", "-q", "origin", "main"]);
        let checkout = f.cas_dir().join("worktrees").join(WORKER);
        let id = "cas-9122";
        let lane = format!("{LANE}-{id}");
        git(&checkout, &["checkout", "-q", "-b", &lane, "main"]);
        let agents = open_agent_store(&f.cas_dir()).unwrap();
        let mut worker = agents.get("nocode-worker-session").unwrap();
        worker.metadata.insert("clone_path".into(), checkout.display().to_string());
        agents.update(&worker).unwrap();
        let mut task = assigned(id, TaskType::Bug, "main");
        task.status = TaskStatus::Open;
        f.put(&task);
        call(&f.worker, serde_json::json!({"action":"start", "id":id})).await;
        if obstruction == "open" {
            call(&f.supervisor, serde_json::json!({"action":"update", "id":id, "status":"open"})).await;
            assert_eq!(f.task(id).status, TaskStatus::Open);
            assert!(f.task(id).deliverables.factory_branch_start.is_some());
        }
        if obstruction == "dirty" {
            std::fs::write(checkout.join("local.txt"), "unsaved work\n").unwrap();
        } else if obstruction == "foreign" {
            std::fs::write(checkout.join("foreign.txt"), "another task\n").unwrap();
            git(&checkout, &["add", "foreign.txt"]);
            git(&checkout, &["commit", "-qm", "fix(cas-dead): foreign work"]);
        }
        let old_tip = git(&checkout, &["rev-parse", "HEAD"]);
        git(repo, &["checkout", "-q", "-b", "develop", &fork]);
        std::fs::write(repo.join("new.md"), "new integration history\n").unwrap();
        git(repo, &["add", "new.md"]);
        git(repo, &["commit", "-qm", "new integration"]);
        git(repo, &["push", "-q", "origin", "develop"]);
        let target_tip = git(repo, &["rev-parse", "HEAD"]);
        let before = f.task(id);
        let result = f.supervisor.task(Parameters(serde_json::from_value(serde_json::json!({
            "action":"update", "id":id, "target_branch":"develop",
            "reason":"Supervisor authorizes resetting the clean lane onto develop",
        })).unwrap())).await;
        let recovery = if obstruction == "foreign" {
            // Nonempty retargets keep the old boundary and rely on explicit
            // rebind attribution; a metadata edit must not erase that work.
            result.unwrap();
            assert_eq!(f.task(id).deliverables.factory_branch_start, before.deliverables.factory_branch_start);
            serde_json::json!({
                "branch":format!("{lane}-retarget"), "base":"origin/develop",
                "rebind":{"action":"rebind_branch", "id":id, "branch":format!("{lane}-retarget"),
                    "reason":"Approve replacement without discarding foreign delivery"},
            })
        } else {
            assert!(result.is_err(), "divergent target must not leave a stale start: {result:?}");
            let error = result.unwrap_err();
            assert_eq!(error.data.as_ref().unwrap()["rule_id"], "unparked_target_base_migration");
            assert_eq!(serde_json::to_value(f.task(id).deliverables).unwrap(),
                serde_json::to_value(&before.deliverables).unwrap());
            error.data.as_ref().unwrap()["recovery"].clone()
        };
        if let Some(start) = recovery.get("start") {
            call(&f.worker, start.clone()).await;
            assert_eq!(f.task(id).status, TaskStatus::InProgress);
        }
        if let Some(target_update) = recovery.get("target_update") {
            call(&f.supervisor, target_update.clone()).await;
        }
        let replacement = recovery["branch"].as_str().unwrap();
        git(&checkout, &["checkout", "-q", "-b", replacement, recovery["base"].as_str().unwrap()]);
        let rebound = f.supervisor.task(Parameters(serde_json::from_value(recovery["rebind"].clone()).unwrap())).await;
        if obstruction == "dirty" {
            assert!(rebound.is_err(), "{obstruction}: {rebound:?}");
            assert_eq!(f.task(id).deliverables.factory_branch_start, before.deliverables.factory_branch_start);
            assert_eq!(std::fs::read(checkout.join("local.txt")).unwrap(), b"unsaved work\n");
        } else {
            rebound.unwrap();
            call(&f.worker, serde_json::json!({"action":"start", "id":id})).await;
            let start = f.task(id).deliverables.factory_branch_start.unwrap();
            assert_eq!(start.base_sha, target_tip);
            assert_eq!(start.work_target.target_branch, "develop");
            std::fs::write(checkout.join("README.md"), "Scoped documentation delivery\n").unwrap();
            git(&checkout, &["add", "README.md"]);
            git(&checkout, &["commit", "-qm", "docs(cas-9122): scoped delivery"]);
            git(&checkout, &["push", "-q", "origin", replacement]);
            let closed = call(&f.worker, serde_json::json!({
                "action":"close", "id":id, "reason":"Scoped documentation verified",
            })).await;
            assert_eq!(f.task(id).status, TaskStatus::AwaitingMerge, "{closed}");
        }
        assert_eq!(git(repo, &["rev-parse", &lane]), old_tip, "old lane must be retained");
    }
}

/// Diagnostics expose the immutable source through the real task dispatcher.
#[tokio::test]
async fn start_and_show_report_recorded_source_without_rebinding_gh1407() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    let repo = f.dir.path();
    let worker_path = f.cas_dir().join("worktrees").join(WORKER);
    git(repo, &["merge", "-q", "--ff-only", LANE]);
    git(repo, &["push", "-q", "origin", "main"]);
    let agents = open_agent_store(&f.cas_dir()).unwrap();
    let mut agent = agents.get("nocode-worker-session").unwrap();
    agent.metadata.insert("clone_path".into(), worker_path.display().to_string());
    agents.update(&agent).unwrap();
    let id = "cas-a1c3";
    let mut task = assigned(id, TaskType::Bug, "main");
    task.status = TaskStatus::Open;
    f.put(&task);
    let started = call(&f.worker, serde_json::json!({"action":"start", "id":id})).await;
    let recorded = f.task(id).deliverables.factory_branch_start.unwrap();
    assert!(started.contains(&format!("Recorded source branch: {LANE}")), "{started}");
    assert!(started.contains(&format!("Start base: {}", recorded.base_sha)), "{started}");
    assert!(!started.contains("rebind_branch"), "matching checkout needs no recovery: {started}");

    let replacement = format!("{LANE}-{id}");
    git(&worker_path, &["checkout", "-q", "-b", &replacement]);
    for full in [false, true] {
        let started = call(&f.worker, serde_json::json!({
            "action":"start", "id":id, "brief":!full,
        })).await;
        assert!(started.contains(&format!("Recorded source branch: {LANE}")), "{started}");
        assert!(started.contains(&format!("Start base: {}", recorded.base_sha)), "{started}");
        assert!(started.contains("WARNING") && started.contains(&replacement)
            && started.contains("supervisor") && started.contains("rebind_branch"), "{started}");
        let shown = call(&f.worker, serde_json::json!({"action":"show", "id":id, "full":full})).await;
        assert!(shown.contains(&format!("Recorded source branch: {LANE}")), "{shown}");
        assert!(shown.contains(&format!("Start base: {}", recorded.base_sha)), "{shown}");
        assert_eq!(f.task(id).deliverables.factory_branch_start.as_ref(), Some(&recorded));
        assert_eq!(git(&worker_path, &["branch", "--show-current"]), replacement);
    }
    let mut task = f.task(id);
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.parked_branch = Some(replacement.clone());
    f.put(&task);
    for full in [false, true] {
        let shown = call(&f.worker, serde_json::json!({"action":"show", "id":id, "full":full})).await;
        assert!(shown.contains(&format!("Recorded source branch: {LANE}")), "{shown}");
        assert!(shown.contains(&format!("Parked branch: {replacement}")), "{shown}");
    }
}

/// cas-db91 (GH #1698): after a supervisor rebinds a task to its rebuilt
/// `-r2` lane, close measures `-r2`, whether its tip is local or only on
/// origin, never the old per-task lane that still carries the first build.
/// G-81 judges the same lane. The empty rebind is covered through the real
/// handler in `retarget_empty_branch_rebind_then_start_gh1673`.
#[tokio::test]
async fn rebound_r2_lane_is_the_close_measured_branch_cas_db91() {
    for remote_only in [false, true] {
        let mut env = TestEnvGuard::temp_home();
        let f = fixture(&mut env, "main");
        let repo = f.dir.path();
        let checkout = f.cas_dir().join("worktrees").join(WORKER);
        let agents = open_agent_store(&f.cas_dir()).unwrap();
        let mut agent = agents.get("nocode-worker-session").unwrap();
        agent.metadata.insert("clone_path".into(), checkout.display().to_string());
        agents.update(&agent).unwrap();
        let id = "cas-1698";
        let lane = format!("{LANE}-{id}");
        git(&checkout, &["checkout", "-q", "-b", &lane, "main"]);
        let mut task = assigned(id, TaskType::Bug, "main");
        task.status = TaskStatus::Open;
        f.put(&task);
        let started = call(&f.worker, serde_json::json!({"action":"start", "id":id})).await;
        assert_eq!(f.task(id).status, TaskStatus::InProgress, "{started}");
        std::fs::write(checkout.join("first.rs"), "pub fn first() {}\n").unwrap();
        git(&checkout, &["add", "first.rs"]);
        git(&checkout, &["commit", "-q", "-m", "fix(cas-1698): first build"]);
        git(&checkout, &["push", "-q", "origin", &lane]);
        let rebuilt = format!("{lane}-r2");
        git(&checkout, &["checkout", "-q", "-b", &rebuilt, "main"]);
        std::fs::write(checkout.join("rebuilt.rs"), "pub fn rebuilt() {}\n").unwrap();
        git(&checkout, &["add", "rebuilt.rs"]);
        git(&checkout, &["commit", "-q", "-m", "fix(cas-1698): rebuilt delivery"]);
        git(&checkout, &["push", "-q", "origin", &rebuilt]);
        let rebound = f.supervisor.task(Parameters(serde_json::from_value(serde_json::json!({
            "action":"rebind_branch", "id":id, "branch":rebuilt, "reason":"Bind the rebuilt delivery",
        })).unwrap())).await;
        assert!(rebound.is_ok(), "{rebound:?}");
        if remote_only {
            git(&checkout, &["checkout", "-q", "--detach"]);
            git(repo, &["branch", "-D", &rebuilt]);
        }
        assert_eq!(close_measured_factory_branch(repo, &f.task(id), WORKER).trim_start_matches("origin/"),
            rebuilt, "remote_only={remote_only}");
        // G-81 judges that same lane: a published rebuilt tip proceeds.
        let reality = check_close_merge_reality(repo, &f.task(id), WORKER, "main");
        assert!(matches!(reality, MergeRealityOutcome::Proceed), "remote_only={remote_only}");
    }
}

/// cas-dae4 (GH #1579): a replacement spawned at the base after its
/// predecessor retired must reach a bound lane without a supervisor override.
/// An untouched predecessor lane (the handoff lives in the artifacts dir) binds
/// at start. A predecessor lane with commits is kept (cas-57df never discards a
/// pending delivery); the replacement starts, delivers, and the supervisor's
/// rebind then succeeds instead of refusing for want of a delivery.
#[tokio::test]
async fn replacement_reaches_a_bound_lane_without_override_cas_dae4() {
    for predecessor in ["untouched", "committed"] {
        let mut env = TestEnvGuard::temp_home();
        let f = fixture(&mut env, "main");
        let repo = f.dir.path();
        let worker_path = f.cas_dir().join("worktrees").join(WORKER);
        let agents = open_agent_store(&f.cas_dir()).unwrap();
        let mut agent = agents.get("nocode-worker-session").unwrap();
        agent.metadata.insert("clone_path".into(), worker_path.display().to_string());
        agents.update(&agent).unwrap();
        let id = "cas-1579";
        let base = git(repo, &["rev-parse", "main"]);
        git(repo, &["branch", "factory/old-worker", "main"]);
        if predecessor == "committed" {
            git(repo, &["checkout", "-q", "factory/old-worker"]);
            std::fs::write(repo.join("HANDOFF.md"), "context checkpoint\n").unwrap();
            git(repo, &["add", "HANDOFF.md"]);
            git(repo, &["commit", "-q", "-m", "chore(cas-1579): handoff"]);
            git(repo, &["checkout", "-q", "main"]);
        }
        let old_tip = git(repo, &["rev-parse", "factory/old-worker"]);
        git(repo, &["push", "-q", "origin", "factory/old-worker"]);
        let replacement = format!("{LANE}-{id}");
        git(&worker_path, &["checkout", "-q", "-b", &replacement, "main"]);
        let mut task = assigned(id, TaskType::Bug, "main");
        task.status = TaskStatus::Open;
        task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: task.deliverables.work_target.clone().unwrap(),
            assignee: "old-worker".into(),
            branch: "factory/old-worker".into(),
            base_sha: base,
        });
        f.put(&task);
        let started = call(&f.worker, serde_json::json!({"action":"start", "id":id})).await;
        assert_eq!(f.task(id).status, TaskStatus::InProgress, "{predecessor}: {started}");
        let bound = |f: &Fixture| f.task(id).deliverables.factory_branch_start.map(|start| start.branch);
        if predecessor == "untouched" {
            assert_eq!(bound(&f).as_deref(), Some(replacement.as_str()), "{started}");
        } else {
            assert_eq!(bound(&f).as_deref(), Some("factory/old-worker"), "{started}");
            std::fs::write(worker_path.join("fix.rs"), "pub fn fix() {}\n").unwrap();
            git(&worker_path, &["add", "fix.rs"]);
            git(&worker_path, &["commit", "-q", "-m", "fix(cas-1579): replacement delivery"]);
            git(&worker_path, &["push", "-q", "origin", &replacement]);
            let rebound = f.supervisor.task(Parameters(serde_json::from_value(serde_json::json!({
                "action":"rebind_branch", "id":id, "branch":replacement,
                "reason":"Bind the replacement after its first delivery",
            })).unwrap())).await;
            assert!(rebound.is_ok(), "{rebound:?}");
            assert_eq!(bound(&f).as_deref(), Some(replacement.as_str()));
        }
        assert_eq!(git(repo, &["rev-parse", "factory/old-worker"]), old_tip, "{predecessor}: the old lane is kept");
    }
}

/// GH #2844: a worker reassigned a returned task and left on its recorded
/// delivery branch, or on its own earlier per-task branch (whether or not its
/// own branch for this task already exists at the target base), is sent to
/// `transfer adopt_branch` for the reviewed tip, not to a fresh cut from the
/// target or a switch to a branch behind it. Start refuses and moves nothing;
/// the queued start's checkout check names the same route.
#[tokio::test]
async fn start_beside_a_recorded_delivery_names_transfer_adopt_gh2844() {
    let mut env = TestEnvGuard::temp_home();
    for (on_delivery, own_exists) in [(true, false), (false, false), (false, true)] {
        let f = fixture(&mut env, "main");
        let repo = f.dir.path();
        let checkout = f.cas_dir().join("worktrees").join(WORKER);
        let agents = open_agent_store(&f.cas_dir()).unwrap();
        let mut agent = agents.get("nocode-worker-session").unwrap();
        agent.metadata.insert("clone_path".into(), checkout.display().to_string());
        agents.update(&agent).unwrap();
        let id = "cas-2844";
        let delivery = format!("factory/old-worker-{id}");
        let left_on = if on_delivery { delivery.clone() } else { format!("{LANE}-cas-9999") };
        git(&checkout, &["checkout", "-q", "-b", &left_on, "main"]);
        if own_exists {
            git(&checkout, &["branch", &format!("{LANE}-{id}"), "main"]);
        }
        let mut task = assigned(id, TaskType::Bug, "main");
        task.status = TaskStatus::Open;
        task.deliverables.parked_branch = Some(delivery.clone());
        task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: task.deliverables.work_target.clone().unwrap(),
            assignee: "old-worker".into(),
            branch: delivery,
            base_sha: git(repo, &["rev-parse", "main"]),
        });
        f.put(&task);
        let tip = git(&checkout, &["rev-parse", "HEAD"]);
        let refused = f.worker.task(Parameters(serde_json::from_value(serde_json::json!({
            "action": "start", "id": id,
        })).unwrap())).await.unwrap_err().message.to_string();
        let route = format!("task action=transfer id={id} to_agent={WORKER} adopt_branch=true");
        assert!(
            refused.contains(&route) && !refused.contains("git switch"),
            "{on_delivery} {own_exists}: {refused}"
        );
        assert_eq!(f.task(id).status, TaskStatus::Open);
        assert_eq!(git(&checkout, &["branch", "--show-current"]), left_on);
        assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), tip);
        if on_delivery {
            let worker = agents.get("nocode-worker-session").unwrap();
            let queued = crate::worker_task_queue::ensure_owned_queue_checkout(&f.cas_dir(), &worker, Some(id))
                .unwrap_err();
            assert!(queued.message.contains(&route), "{queued:?}");
        }
    }
}

/// Start, rather than commit subject conventions, establishes the new task's
/// boundary on a reused lane. A foreign claim after that boundary still refuses.
#[tokio::test]
async fn reused_lane_start_attributes_unnamed_delivery_cas_ead0() {
    let mut env = TestEnvGuard::temp_home();
    for (lane, foreign_after_start, sync) in [
        (LANE, false, None),
        (LANE, true, None),
        // cas-ff6c: a per-task lane is this task's own; start refuses
        // another task's per-task branch rather than reusing it.
        ("factory/nocode-worker-cas-ead0", false, None),
        ("factory/nocode-worker-cas-ead0", true, None),
        (LANE, false, Some("rebase")),
        (LANE, false, Some("merge")),
    ] {
        let f = fixture(&mut env, "main");
        let repo = f.dir.path();
        let worker_path = f.cas_dir().join("worktrees").join(WORKER);
        git(repo, &["merge", "-q", "--ff-only", LANE]);
        git(repo, &["push", "-q", "origin", "main"]);
        if lane != LANE {
            git(&worker_path, &["checkout", "-q", "-b", lane]);
        }
        let base = git(repo, &["rev-parse", "main"]);
        let agents = open_agent_store(&f.cas_dir()).unwrap();
        let mut agent = agents.get("nocode-worker-session").unwrap();
        agent
            .metadata
            .insert("clone_path".into(), worker_path.display().to_string());
        agents.update(&agent).unwrap();
        let id = "cas-ead0";
        let mut task = assigned(id, TaskType::Bug, "main");
        task.status = TaskStatus::Open;
        f.put(&task);
        let started = call(&f.worker, serde_json::json!({"action": "start", "id": id})).await;
        assert_eq!(f.task(id).status, TaskStatus::InProgress, "{started}");
        assert_eq!(git(&worker_path, &["rev-parse", "HEAD"]), base);
        let boundary = f
            .task(id)
            .deliverables
            .factory_branch_start
            .expect("start records lane boundary");
        assert_eq!(
            (&boundary.base_sha, boundary.branch.as_str()),
            (&base, lane)
        );
        for (file, subject) in [
            ("one.rs", "fix(hub): isolate worker cgroups"),
            ("two.rs", "fix(hub): preserve generation ownership"),
        ] {
            std::fs::write(worker_path.join(file), "pub fn changed() {}\n").unwrap();
            git(&worker_path, &["add", file]);
            git(&worker_path, &["commit", "-q", "-m", subject]);
        }
        // No commit hook runs in this fixture: start must suffice on its own,
        // and an administrative re-start must not move its graph boundary.
        assert!(f.task(id).deliverables.factory_branch_anchor.is_none());
        call(&f.worker, serde_json::json!({"action": "start", "id": id})).await;
        assert_eq!(
            f.task(id).deliverables.factory_branch_start.as_ref(),
            Some(&boundary)
        );
        if sync == Some("rebase") {
            // A target update is already integrated work, even when a rebase
            // puts its ordinary foreign-named commit after our start boundary.
            std::fs::write(repo.join("target.rs"), "pub fn integrated() {}\n").unwrap();
            git(repo, &["add", "target.rs"]);
            git(repo, &["commit", "-q", "-m", "fix(cas-a0b1): target delivery"]);
            git(repo, &["push", "-q", "origin", "main"]);
            git(&worker_path, &["rebase", "origin/main"]);
        }
        if sync == Some("merge") {
            std::fs::write(repo.join("target.rs"), "pub fn integrated() {}\n").unwrap();
            git(repo, &["add", "target.rs"]);
            let commit_at = |date: &str, subject: &str| {
                let output = git_command(repo, &["commit", "-q", "--allow-empty", "-m", subject])
                    .env("GIT_COMMITTER_DATE", date)
                    .output()
                    .unwrap();
                assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            };
            commit_at("2026-03-01T00:00:00Z", "fix(cas-a0b1): target delivery");
            git(&worker_path, &["merge", "-q", "--no-edit", "main"]);
            for day in 1..=7 {
                commit_at(&format!("2026-02-{day:02}T00:00:00Z"), "Advance target");
            }
            commit_at("2026-04-01T00:00:00Z", "Publish target");
            git(repo, &["push", "-q", "origin", "main"]);
        }
        if foreign_after_start {
            std::fs::write(worker_path.join("foreign.rs"), "pub fn foreign() {}\n").unwrap();
            git(&worker_path, &["add", "foreign.rs"]);
            git(
                &worker_path,
                &[
                    "commit",
                    "-q",
                    "-m",
                    "fix(cas-a0b1): another delivery\n\nContext: cas-ead0",
                ],
            );
        }
        let tip = git(&worker_path, &["rev-parse", "HEAD"]);
        git(&worker_path, &["push", "-q", "origin", lane]);
        let response = call(
            &f.worker,
            serde_json::json!({
                "action": "close", "id": id, "reason": "Delivery ready for review",
            }),
        )
        .await;
        let parked = f.task(id);
        if foreign_after_start {
            assert!(
                response.contains("DELIVERY BRANCH UNRESOLVED"),
                "{response}"
            );
            assert!(
                response.contains(&tip),
                "refusal must identify foreign commit: {response}"
            );
            assert!(
                parked.deliverables.factory_branch_anchor.is_none(),
                "{response}"
            );
            assert_ne!(parked.status, TaskStatus::Closed, "{response}");
        } else {
            assert!(response.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{response}");
            assert_eq!(
                parked.deliverables.factory_branch_anchor.as_deref(),
                Some(tip.as_str())
            );
            assert_eq!(parked.deliverables.parked_branch.as_deref(), Some(lane));
            assert_eq!(parked.status, TaskStatus::AwaitingMerge, "{response}");
        }
    }
}

/// cas-aa98: a no-code task delivers no commits, so the worker's next task
/// committing on the same lane is not foreign work in this task's delivery.
/// On 2026-10-27 cas-421d refused "DELIVERY BRANCH UNRESOLVED" until its
/// worker reset the lane, then restored its in-progress work.
#[tokio::test]
async fn no_code_close_survives_the_next_task_on_its_lane_cas_aa98() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    let repo = f.dir.path();
    let worker_path = f.cas_dir().join("worktrees").join(WORKER);
    git(repo, &["merge", "-q", "--ff-only", LANE]);
    git(repo, &["push", "-q", "origin", "main"]);
    let agents = open_agent_store(&f.cas_dir()).unwrap();
    let mut agent = agents.get("nocode-worker-session").unwrap();
    agent.metadata.insert("clone_path".into(), worker_path.display().to_string());
    agents.update(&agent).unwrap();
    let id = "cas-aa98";
    let mut task = assigned(id, TaskType::Task, "main");
    task.status = TaskStatus::Open;
    task.execution_note = Some("no-code".into());
    task.external_ref = Some(PR.into());
    f.put(&task);
    let started = call(&f.worker, serde_json::json!({"action": "start", "id": id})).await;
    assert!(f.task(id).deliverables.factory_branch_start.is_some(), "{started}");
    std::fs::write(worker_path.join("next.rs"), "pub fn next() {}\n").unwrap();
    git(&worker_path, &["add", "next.rs"]);
    git(&worker_path, &["commit", "-q", "-m", "feat(cas-b7c0): the worker's next task"]);
    git(&worker_path, &["push", "-q", "origin", LANE]);
    let response = call(&f.worker, serde_json::json!({
        "action": "close", "id": id, "reason": "Read-only QA ledger published",
    })).await;
    assert_closed_without_lane(&f, id, &response);
}

/// GH #1983: syncing released trunk for report tooling is not an artifact-only
/// task's delivery. A subsequent unpublished commit still belongs to its lane.
#[tokio::test]
async fn artifact_only_close_after_released_trunk_sync_gh1983() {
    for own_commit in [false, true] {
        let mut env = TestEnvGuard::temp_home();
        let f = fixture(&mut env, "epic/artifact");
        let repo = f.dir.path();
        let checkout = f.cas_dir().join("worktrees").join(WORKER);
        git(&checkout, &["reset", "-q", "--hard", "epic/artifact"]);
        let agents = open_agent_store(&f.cas_dir()).unwrap();
        let mut worker = agents.get("nocode-worker-session").unwrap();
        worker.metadata.insert("clone_path".into(), checkout.display().to_string());
        agents.update(&worker).unwrap();
        let id = "cas-a1983";
        let mut task = assigned(id, TaskType::Task, "epic/artifact");
        task.status = TaskStatus::Open;
        task.execution_note = Some("no-code".into());
        task.external_ref = Some("artifact:art-1983".into());
        f.put(&task);
        let started = call(&f.worker, serde_json::json!({"action":"start", "id":id})).await;
        assert_eq!(f.task(id).status, TaskStatus::InProgress, "{started}");
        git(repo, &["merge", "-q", "--ff-only", &f.foreign_tip]);
        std::fs::write(repo.join("parser.rs"), "pub fn parser() {}\n").unwrap();
        git(repo, &["add", "parser.rs"]);
        git(repo, &["commit", "-qm", "Repair report parser"]);
        git(repo, &["push", "-q", "origin", "main"]);
        git(&checkout, &["merge", "-q", "--ff-only", "origin/main"]);
        if own_commit {
            std::fs::write(checkout.join("own.rs"), "pub fn own() {}\n").unwrap();
            git(&checkout, &["add", "own.rs"]);
            git(&checkout, &["commit", "-qm", "Report tooling changes"]);
        }
        let branch = git(&checkout, &["branch", "--show-current"]);
        let tip = git(&checkout, &["rev-parse", "HEAD"]);
        git(&checkout, &["push", "-q", "origin", &branch]);
        let response = call(&f.worker, serde_json::json!({
            "action":"close", "id":id, "reason":"Report published with portable artifact proof",
        })).await;
        if own_commit {
            assert_ne!(f.task(id).status, TaskStatus::Closed, "{response}");
        } else {
            assert_closed_without_lane(&f, id, &response);
        }
        assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), tip);
    }
}

/// GH #2406: a no-code task anchored to its train epic starts on a worker lane
/// already merged there, so start resets the lane to the epic tip. The lane
/// has no commit of its own and no origin ref, and an artifact-only close must
/// finish without publishing it: a branch push meets the pre-push fast-rows
/// gate, which judged main's SHA instead of the lane.
#[tokio::test]
async fn artifact_only_close_on_a_reset_reused_lane_never_pushes_gh2406() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "epic/train");
    let repo = f.dir.path();
    let worker_path = f.cas_dir().join("worktrees").join(WORKER);
    git(repo, &["checkout", "-q", "epic/train"]);
    git(repo, &["merge", "-q", "--ff-only", LANE]);
    std::fs::write(repo.join("sibling.rs"), "pub fn sibling() {}\n").unwrap();
    git(repo, &["add", "sibling.rs"]);
    git(repo, &["commit", "-q", "-m", "fix(cas-a0b2): sibling delivery"]);
    git(repo, &["push", "-q", "origin", "epic/train"]);
    git(repo, &["checkout", "-q", "main"]);
    git(repo, &["push", "-q", "origin", "--delete", LANE]);
    let agents = open_agent_store(&f.cas_dir()).unwrap();
    let mut worker = agents.get("nocode-worker-session").unwrap();
    worker.metadata.insert("clone_path".into(), worker_path.display().to_string());
    agents.update(&worker).unwrap();

    let id = "cas-a2406";
    let mut task = assigned(id, TaskType::Task, "epic/train");
    task.status = TaskStatus::Open;
    task.execution_note = Some("no-code".into());
    task.external_ref = Some("artifact:art-2406".into());
    f.put(&task);
    let started = call(&f.worker, serde_json::json!({"action":"start", "id":id, "full":true})).await;
    assert!(started.contains("REUSED FACTORY BRANCH RESET"), "{started}");
    assert_eq!(git(&worker_path, &["rev-parse", "HEAD"]), git(repo, &["rev-parse", "epic/train"]));
    assert!(git(repo, &["ls-remote", "--heads", "origin", LANE]).is_empty());

    // Any push from here meets the pre-push gate and is refused.
    let hook = repo.join(".git/hooks/pre-push");
    std::fs::write(&hook, "#!/bin/sh\necho refused >> \"$(dirname \"$0\")/pre-push.ran\"\nexit 1\n").unwrap();
    std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let origin_refs = git(repo, &["ls-remote", "origin"]);

    let response = call(&f.worker, serde_json::json!({
        "action":"close", "id":id, "reason":"Report published with portable artifact proof",
    })).await;
    assert_closed_without_lane(&f, id, &response);
    assert_eq!(git(repo, &["ls-remote", "origin"]), origin_refs, "{response}");
    assert!(!repo.join(".git/hooks/pre-push.ran").exists(), "{response}");
}

/// GH #2022: read-only work in artifacts does not own the shared checkout.
/// Starting it must preserve another worker's branch and uncommitted edits.
#[tokio::test]
async fn no_code_start_preserves_the_shared_checkout_gh2022() {
    for (branch, no_code) in [("main", true), ("factory/other-cas-2022", true), ("factory/other-cas-2022", false)] {
        let mut env = TestEnvGuard::temp_home();
        let f = fixture(&mut env, "main");
        let repo = f.dir.path();
        if branch != "main" {
            git(repo, &["switch", "-qc", branch]);
        }
        std::fs::write(repo.join(".gitignore"), ".cas/\ndurable-artifacts/\nshared-edits/\n").unwrap();
        let before = git(repo, &["status", "--porcelain"]);
        let tip = git(repo, &["rev-parse", "HEAD"]);
        let agents = open_agent_store(&f.cas_dir()).unwrap();
        let mut worker = agents.get("nocode-worker-session").unwrap();
        worker.metadata.insert("clone_path".into(), repo.display().to_string());
        agents.update(&worker).unwrap();
        let id = "cas-a2022";
        let mut task = assigned(id, TaskType::Task, "main");
        task.status = TaskStatus::Open;
        if no_code {
            task.execution_note = Some("no-code".into());
            task.external_ref = Some(PROOF.into());
        }
        f.put(&task);
        let result = f.worker.task(Parameters(serde_json::from_value(serde_json::json!({
            "action":"start", "id":id,
        })).unwrap())).await;
        if no_code {
            assert!(result.is_ok(), "{result:?}");
            assert_eq!(f.task(id).status, TaskStatus::InProgress, "{result:?}");
            assert!(f.task(id).deliverables.factory_branch_start.is_none());
        } else {
            assert!(result.is_err(), "{result:?}");
            assert_eq!(f.task(id).status, TaskStatus::Open);
        }
        assert_eq!(git(repo, &["rev-parse", "HEAD"]), tip);
        assert_eq!(git(repo, &["branch", "--show-current"]), branch);
        assert_eq!(git(repo, &["status", "--porcelain"]), before);
    }
}


/// either its local parked ref or a recorded noncanonical delivery ref.
#[tokio::test]
async fn integrated_parked_receipt_survives_reused_lane_cas_79fc() {
    let mut env = TestEnvGuard::temp_home();
    for (supervisor, recorded, with_receipt, valid_anchor) in [
        (false, false, true, true), (true, false, true, true),
        (false, true, true, true), (true, true, true, true),
        (false, false, false, true), (true, false, false, true),
        (false, true, false, true), (true, true, false, true),
        (false, true, false, false),
    ] {
        let f = fixture(&mut env, "main");
        env.set("CAS_AGENT_ROLE", if supervisor { "supervisor" } else { "worker" });
        let repo = f.dir.path();
        let worker_path = f.cas_dir().join("worktrees").join(WORKER);
        let id = "cas-79fc";
        let parked = if recorded { format!("{LANE}-cas-aabb") } else { format!("{LANE}-{id}") };
        let base = git(repo, &["rev-parse", "main"]);
        git(&worker_path, &["reset", "--hard", "main"]);
        std::fs::write(worker_path.join("own.rs"), "pub fn own() {}\n").unwrap();
        git(&worker_path, &["add", "own.rs"]);
        git(&worker_path, &["commit", "-q", "-m", "fix(cas-79fc): parked delivery"]);
        let receipt = git(&worker_path, &["rev-parse", "HEAD"]);
        git(repo, &["branch", &parked, &receipt]);
        git(repo, &["merge", "-q", "--no-ff", LANE, "-m", "Merge parked delivery"]);
        git(repo, &["push", "-q", "origin", "main"]);
        assert!(!git_ref_exists(repo, &format!("origin/{parked}")), "parked ref was never pushed");
        if recorded {
            // Legacy start used a different task's suffixed name. The
            // unused bare lane is empty and never published afterwards.
            git(&worker_path, &["reset", "--hard", &base]);
            git(repo, &["push", "-q", "origin", "--delete", LANE]);
        } else {
            std::fs::write(worker_path.join("next.rs"), "pub fn next() {}\n").unwrap();
            git(&worker_path, &["add", "next.rs"]);
            git(&worker_path, &["commit", "-q", "-m", "fix(cas-0ddf): next task"]);
        }
        let next_tip = git(&worker_path, &["rev-parse", "HEAD"]);
        let mut task = assigned(id, TaskType::Bug, "main");
        let start_base = if recorded { f.foreign_tip.clone() } else { base.clone() };
        task.deliverables.factory_branch_start = with_receipt.then(|| cas_types::FactoryBranchStart {
            work_target: task.deliverables.work_target.clone().unwrap(),
            assignee: WORKER.into(), branch: LANE.into(), base_sha: start_base.clone(),
        });
        task.deliverables.parked_branch = Some(parked.clone());
        task.deliverables.factory_branch_anchor = Some(if valid_anchor { receipt.clone() } else { base });
        f.put(&task);
        claim(&f, id);
        if recorded && !with_receipt {
            // Without a recovery receipt, the hook still requires the
            // checkout to contain this task's anchor. Keep that guard intact.
            git(&worker_path, &["checkout", "-q", &parked]);
        }
        let caller = if supervisor { &f.supervisor } else { &f.worker };
        let response = call(caller, serde_json::json!({
            "action": "close", "id": id, "reason": "Integrated parked delivery",
            "commit_receipt": with_receipt.then_some(receipt.as_str()), "supervisor_override": supervisor,
        })).await;
        assert_eq!(f.task(id).status, TaskStatus::Closed, "{supervisor}/{recorded}/{with_receipt}: {response}");
        assert_eq!(resolve_close_delivery_branch(repo, &f.task(id), WORKER).unwrap(), parked,
            "the recorded anchored delivery must outrank the worker lane");
        assert_eq!(git(repo, &["rev-parse", &parked]), receipt);
        assert_eq!(git(repo, &["rev-parse", LANE]), next_tip, "never move the next task's lane");
    }
}


#[tokio::test]
async fn bug_family_statement_extension_parks_through_close_cas_f63f() {
    let family = |statement: &str| format!(
        "version: 1\nupdated: '2026-11-12'\ninvariants:\n  am-payment-to-qbo-2: {{statement: Arrived, check: Read state}}\nbug_families:\n  paid-invoice-duplicated-by-manual-sync:\n    title: Paid invoice duplicated by manual sync\n    statement: {statement}\n    tasks: [cas-f63f]\n    invariants: [am-payment-to-qbo-2]\n    journeys: [FLOW]\njourneys:\n  - id: FLOW\n    status: live\n    entry: {{url: /flow, trigger: Open}}\n    steps: [Arrive]\n    owners: ['src/flow.ts']\n    invariants: [am-payment-to-qbo-2]\n"
    );
    let base = "Manual sync never duplicates a paid invoice";
    let extended = format!("{base}, including linked off-platform PENDING bitcoin webhook evidence and typed-discount exclusion");
    let registry = family(&extended);
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    let checkout = f.cas_dir().join("worktrees").join(WORKER);
    std::fs::create_dir_all(checkout.join("docs/qa")).unwrap();
    std::fs::write(checkout.join("docs/qa/journeys.yaml"), family(base)).unwrap();
    git(&checkout, &["add", "."]);
    git(&checkout, &["commit", "-qm", "docs: base registry"]);
    git(&checkout, &["push", "-q", "origin", LANE]);
    git(f.dir.path(), &["merge", "-q", "--ff-only", LANE]);
    git(f.dir.path(), &["push", "-q", "origin", "main"]);
    let agents = open_agent_store(&f.cas_dir()).unwrap();
    let mut agent = agents.get("nocode-worker-session").unwrap();
    agent.metadata.insert("clone_path".into(), checkout.display().to_string());
    agents.update(&agent).unwrap();
    let mut config = crate::config::Config::load(&f.cas_dir()).unwrap();
    for (key, value) in [("qa.mode", "batch"), ("qa.evidence_gate", "false"),
        ("qa.registry.enforce", "enforce")] {
        config.set(key, value).unwrap();
    }
    config.save(&f.cas_dir()).unwrap();
    env.set("CAS_AGENT_ROLE", "worker");
    let id = "cas-f63f";
    let mut task = assigned(id, TaskType::Bug, "main");
    task.status = TaskStatus::Open;
    f.put(&task);
    call(&f.worker, serde_json::json!({"action":"start", "id":id})).await;
    std::fs::create_dir_all(checkout.join("src")).unwrap();
    std::fs::write(checkout.join("src/flow.ts"), "export const flow = true;\n").unwrap();
    std::fs::write(checkout.join("docs/qa/journeys.yaml"), &registry).unwrap();
    git(&checkout, &["add", "."]);
    git(&checkout, &["commit", "-qm", "fix: manual sync never duplicates a paid invoice"]);
    let tip = git(&checkout, &["rev-parse", "HEAD"]);
    git(&checkout, &["push", "-q", "origin", LANE]);
    let reply = call(&f.worker, serde_json::json!({"action":"close", "id":id, "reason":format!("PASS {tip}")})).await;
    let status = f.task(id).status;
    assert_eq!(status, TaskStatus::AwaitingMerge, "{reply}");
}

/// GH #1596/#1597: refusing A must leave B editable and preserve its owner
/// across the supervisor's correction round; a foreign descendant is refused.
#[tokio::test]
async fn refused_close_keeps_correction_tip_and_restart_cas_56f1() {
    for foreign in [false, true] {
        let mut env = TestEnvGuard::temp_home();
        let f = fixture(&mut env, "main");
        let checkout = f.cas_dir().join("worktrees").join(WORKER);
        // Integrate the fixture's previous delivery before this task starts,
        // keeping every subsequent task push a fast-forward.
        git(f.dir.path(), &["merge", "-q", "--ff-only", LANE]);
        git(f.dir.path(), &["push", "-q", "origin", "main"]);
        let agents = open_agent_store(&f.cas_dir()).unwrap();
        let mut agent = agents.get("nocode-worker-session").unwrap();
        agent.metadata.insert("clone_path".into(), checkout.display().to_string());
        agents.update(&agent).unwrap();
        let mut config = crate::config::Config::load(&f.cas_dir()).unwrap();
        for (key, value) in [("qa.mode", "batch"), ("qa.evidence_gate", "false")] {
            config.set(key, value).unwrap();
        }
        config.save(&f.cas_dir()).unwrap();
        env.set("CAS_AGENT_ROLE", "worker");
        let id = "cas-56f1";
        let mut task = assigned(id, TaskType::Task, "main");
        task.status = TaskStatus::Open;
        f.put(&task);
        call(&f.worker, serde_json::json!({"action":"start", "id":id})).await;
        let start = f.task(id).deliverables.factory_branch_start.unwrap();
        std::fs::create_dir_all(checkout.join("src")).unwrap();
        std::fs::write(checkout.join("src/flow.ts"), "export const flow = true;\n").unwrap();
        // Keep the restart/ownership regression on a live park refusal;
        // registry upkeep now belongs to the lane lint (cas-4b33).
        std::fs::write(checkout.join("HANDOFF.md"), "fixture checkpoint\n").unwrap();
        git(&checkout, &["add", "."]);
        git(&checkout, &["commit", "-qm", "fix: repair flow"]);
        let a = git(&checkout, &["rev-parse", "HEAD"]);
        git(&checkout, &["push", "-q", "origin", LANE]);
        // The commit hook may retain A as work-cycle identity. It is not a park.
        let mut task = f.task(id);
        task.deliverables.factory_branch_anchor = Some(a.clone());
        f.put(&task);
        let close = |tip: &str| serde_json::json!({"action":"close", "id":id, "reason":format!("PASS {tip}")});
        let refused = call(&f.worker, close(&a)).await;
        assert!(refused.contains("ROOT_HANDOFF_COMMITTED"), "{refused}");
        let after = f.task(id);
        assert_eq!(after.status, TaskStatus::InProgress, "{refused}");
        assert!(after.deliverables.parked_branch.is_none(), "{refused}");
        assert!(!after.pending_verification);
        assert!(cas_store::get_latest_worker_delivery(&f.cas_dir(), id).unwrap().is_none());
        git(&checkout, &["rm", "HANDOFF.md"]);
        git(&checkout, &["commit", "-qm", "docs: remove the root checkpoint"]);
        let b = git(&checkout, &["rev-parse", "HEAD"]);
        git(&checkout, &["push", "-q", "origin", LANE]);
        let parked = call(&f.worker, close(&b)).await;
        assert_eq!(f.task(id).status, TaskStatus::AwaitingMerge, "{parked}");
        assert_eq!(f.task(id).deliverables.factory_branch_anchor.as_deref(), Some(b.as_str()), "{parked}");
        // Reproduce recovery of an old runtime's stale A park while B is
        // already pushed; request_changes must retain this task's start graph.
        let mut legacy = f.task(id);
        legacy.deliverables.factory_branch_anchor = Some(a.clone());
        f.put(&legacy);
        env.set("CAS_AGENT_ROLE", "supervisor");
        call(&f.supervisor, serde_json::json!({"action":"request_changes", "id":id, "reason":"Resume the owned corrected delivery"})).await;
        env.set("CAS_AGENT_ROLE", "worker");
        if foreign {
            std::fs::write(checkout.join("foreign.ts"), "foreign work\n").unwrap();
            git(&checkout, &["add", "foreign.ts"]);
            git(&checkout, &["commit", "-qm", "fix(cas-dead): another task's work"]);
            git(&checkout, &["push", "-q", "origin", LANE]);
        }
        let before = git(&checkout, &["rev-parse", "HEAD"]);
        let request = || Parameters(serde_json::from_value(serde_json::json!({"action":"start", "id":id})).unwrap());
        if foreign {
            assert!(f.worker.task(request()).await.is_err());
            assert_eq!(f.task(id).status, TaskStatus::Open);
        } else {
            let resumed = call(&f.worker, serde_json::json!({"action":"start", "id":id})).await;
            assert_eq!(f.task(id).status, TaskStatus::InProgress, "{resumed}");
            assert_eq!(f.task(id).deliverables.factory_branch_start.as_ref(), Some(&start));
        }
        assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), before);
    }
}

/// cas-5dc9e: Lane CI SIGABRT'd a close test ("tokio-runtime-worker has
/// overflowed its stack") after cas-289b added ~20 inline lines. Each wrapper
/// on the blocking-pool path had kept its own copy of the close future,
/// using 1.56 MB of the 2 MiB thread before the close body began. This test
/// measures the stack from the blocking thread's start to the close body.
#[tokio::test]
async fn close_future_frame_stays_under_stack_budget_cas_5dc9e() {
    use crate::async_runtime::stack_probe;
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    let id = "cas-5dc9e";
    let (checkout, lane) = issue_delivery(&f, id, "main");
    std::fs::write(checkout.join("own.rs"), "pub fn own() {}\n").unwrap();
    git(&checkout, &["add", "own.rs"]);
    git(&checkout, &["commit", "-qm", "fix(cas-5dc9e): own delivery"]);
    git(&checkout, &["push", "-q", "origin", &lane]);
    let response = call(&f.worker, serde_json::json!({
        "action": "close", "id": id, "reason": "Own delivery ready",
    })).await;
    assert_eq!(f.task(id).status, TaskStatus::AwaitingMerge, "{response}");
    let top = stack_probe::take("blocking_pool").expect("blocking pool probe");
    let body = stack_probe::take("close_body").expect("close body probe");
    // Debug builds measured 1,561,648 B before boxing at the pool entry and
    // 386,944 B after it; the rest of 2 MiB is for the body's own calls.
    const BUDGET: usize = 512 * 1024;
    let used = top - body;
    assert!(used <= BUDGET,
        "close stack budget exceeded: {used} B from the blocking-pool thread start to the close body, budget {BUDGET} B. \
         Box the growing future (crate::async_runtime::heap_future) or move new close-body code into a helper fn; \
         do not raise the thread stack size.");
}

/// GH2022: queue admission reads the declared task before judging a shared
/// checkout. A no-code task never acquires or mutates that checkout.
#[test]
fn shared_queue_checkout_rebinds_only_executable_work_gh2022() {
    let mut env = TestEnvGuard::temp_home();
    for (no_code, dirty, foreign_active) in [(false, false, false), (false, true, false), (false, false, true), (true, true, true)] {
        let f = fixture(&mut env, "main");
        let root = f.cas_dir();
        let checkout = root.join("worktrees").join(WORKER);
        git(f.dir.path(), &["worktree", "remove", checkout.to_str().unwrap()]);
        git(f.dir.path(), &["switch", "-c", "factory/retired-worker"]);
        let agents = open_agent_store(&root).unwrap();
        let mut worker = agents.get("nocode-worker-session").unwrap();
        worker.metadata.insert("clone_path".into(), f.dir.path().display().to_string());
        agents.update(&worker).unwrap();
        let mut task = assigned("cas-shared-queue", TaskType::Task, "main");
        task.status = TaskStatus::Open;
        task.execution_note = no_code.then(|| "no-code".into());
        f.put(&task);
        if foreign_active {
            let mut other = assigned("cas-other-active", TaskType::Task, "main");
            other.assignee = Some("another-worker".into());
            f.put(&other);
        }
        if dirty { std::fs::write(f.dir.path().join("operator-draft.txt"), "unsaved\n").unwrap(); }
        let before = git(f.dir.path(), &["status", "--porcelain"]);
        let result = crate::worker_task_queue::ensure_owned_queue_checkout(&root, &worker, Some(&task.id));
        assert_eq!(result.is_ok(), no_code || (!dirty && !foreign_active), "{result:?}");
        assert_eq!(git(f.dir.path(), &["status", "--porcelain"]), before);
        if no_code || dirty || foreign_active {
            assert_eq!(git(f.dir.path(), &["branch", "--show-current"]), "factory/retired-worker");
        } else {
            assert_eq!(crate::factory_isolation::classify_worker_binding(&worker.name,
                crate::factory_isolation::branch_at(f.dir.path()).as_deref()), crate::factory_isolation::WorkerBinding::Own);
        }
    }
}

#[tokio::test]
async fn worker_status_keeps_only_history_after_deferred_start_is_accepted_gh2579() {
    use cas_store::worker_task_queue_store::{SqliteWorkerTaskQueueStore, WorkerTaskQueue};
    let mut env = TestEnvGuard::temp_home();
    let fixture = fixture(&mut env, "main");
    let session = "queue-session";
    let worker_id = "nocode-worker-session";
    let task_id = "cas-2579";
    let cas_root = fixture.cas_dir();
    env.set("CAS_FACTORY_SESSION", session);
    let agents = open_agent_store(&cas_root).unwrap();
    for agent_id in [worker_id, "nocode-supervisor-session"] {
        let mut agent = agents.get(agent_id).unwrap();
        agent.factory_session = Some(session.into());
        agent.metadata.insert("clone_path".into(), cas_root.join("worktrees").join(WORKER).display().to_string());
        agents.update(&agent).unwrap();
    }
    let mut task = assigned(task_id, TaskType::Task, "main");
    task.status = TaskStatus::Open;
    task.execution_note = Some("no-code".into());
    fixture.put(&task);
    let correction = "fixture:gh2579:supervisor-correction";
    crate::store::open_prompt_queue_store(&cas_root).unwrap()
        .enqueue_with_session("supervisor", WORKER, correction, session).unwrap();

    let start = || Parameters(serde_json::from_value(serde_json::json!({
        "action": "start", "id": task_id,
    })).unwrap());
    env.set("CAS_AGENT_ROLE", "worker");
    let refused = fixture.worker.task(start()).await.unwrap_err();
    assert!(crate::gates::codes_in(&refused.message).contains(&"G-13"));
    assert_eq!(fixture.task(task_id).status, TaskStatus::Open);
    assert!(agents.get_lease(task_id).unwrap().is_none());

    let queues = SqliteWorkerTaskQueueStore::open(&cas_root).unwrap();
    let mut deferred = WorkerTaskQueue {
        current_task: Some(task_id.into()),
        notes: vec![format!("Task queue deferred {task_id}: {}", refused.message)],
        ..Default::default()
    };
    queues.save(session, WORKER, &mut deferred).unwrap();
    let status = || async {
        let request = serde_json::from_value(serde_json::json!({
            "action": "worker_status", "summary_mode": true,
        })).unwrap();
        fixture.supervisor.factory(Parameters(request)).await.unwrap()
            .content.iter().filter_map(|content| content.as_text().map(|text| text.text.as_str()))
            .collect::<Vec<_>>().join("\n")
    };
    env.set("CAS_AGENT_ROLE", "supervisor");
    let before = status().await;
    assert!(crate::gates::codes_in(&before).contains(&"G-13"), "{before}");
    assert!(before.contains(correction), "{before}");

    env.set("CAS_AGENT_ROLE", "worker");
    let started = fixture.worker.task(start()).await.unwrap();
    assert_eq!(fixture.task(task_id).status, TaskStatus::InProgress, "{started:?}");
    let lease = agents.get_lease(task_id).unwrap().unwrap();
    assert_eq!(lease.agent_id, worker_id);
    assert!(lease.is_valid());
    assert_eq!(queues.get(session, WORKER).unwrap().notes, deferred.notes);

    env.set("CAS_AGENT_ROLE", "supervisor");
    let after = status().await;
    assert!(crate::gates::codes_in(&after).contains(&"G-13"), "{after}");
    assert!(!after.contains(correction), "{after}");
}

/// GH #1695: a supervisor reopens an already-landed task for revalidation.
/// The new cycle delivers nothing, so no_delivery is the honest close, and the
/// handed-off verification must not hold the worker's next queued start.
#[tokio::test(flavor = "multi_thread")]
async fn revalidated_landed_task_does_not_reuse_its_worker_gh1695() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    let repo = f.dir.path();
    let checkout = f.cas_dir().join("worktrees").join(WORKER);
    env.set("CAS_FACTORY_SESSION", "queue-session");
    env.set("CAS_FACTORY_SUPERVISOR_CLI", "codex");
    let agents = open_agent_store(&f.cas_dir()).unwrap();
    for agent_id in ["nocode-worker-session", "nocode-supervisor-session"] {
        let mut agent = agents.get(agent_id).unwrap();
        agent.factory_session = Some("queue-session".into());
        agent.metadata.insert("clone_path".into(), checkout.display().to_string());
        agents.update(&agent).unwrap();
    }
    let mut config = crate::config::Config::load(&f.cas_dir()).unwrap();
    config.set("verification.enabled", "true").unwrap();
    config.save(&f.cas_dir()).unwrap();

    // The first cycle's delivery landed on the target and the task closed.
    let id = "cas-1695a";
    let lane = format!("{LANE}-{id}");
    git(&checkout, &["checkout", "-q", "-b", &lane, "main"]);
    std::fs::write(checkout.join("landed.rs"), "pub fn landed() {}\n").unwrap();
    git(&checkout, &["add", "landed.rs"]);
    git(&checkout, &["commit", "-q", "-m", "fix(cas-1695a): landed fix"]);
    let landed = git(&checkout, &["rev-parse", "HEAD"]);
    git(&checkout, &["push", "-q", "origin", &lane]);
    let mut task = assigned(id, TaskType::Bug, "main");
    task.status = TaskStatus::Closed;
    task.closed_at = Some(chrono::Utc::now());
    task.deliverables.factory_branch_anchor = Some(landed.clone());
    task.deliverables.parked_branch = Some(lane.clone());
    task.deliverables.green_merge_commit = Some(landed.clone());
    f.put(&task);
    let mut next = assigned("cas-1695b", TaskType::Task, "main");
    next.status = TaskStatus::Open;
    next.assignee = None;
    next.execution_note = Some("no-code".into());
    next.external_ref = Some(PROOF.into());
    f.put(&next);

    env.set("CAS_AGENT_ROLE", "supervisor");
    let reopened = call(&f.supervisor, serde_json::json!({
        "action":"reopen", "id":id, "reason":"Revalidate on the current tree",
    })).await;
    assert_eq!(f.task(id).status, TaskStatus::Open, "{reopened}");
    env.set("CAS_AGENT_ROLE", "worker");
    let started = call(&f.worker, serde_json::json!({"action":"start", "id":id})).await;
    assert_eq!(f.task(id).status, TaskStatus::InProgress, "{started}");
    let close = serde_json::json!({
        "action":"close", "id":id, "no_delivery":true,
        "reason":"Revalidated: the landed fix passes on the current tree",
    });

    // Until the retained tip is on the target, it is still a delivery.
    let refused = call(&f.worker, close.clone()).await;
    assert!(refused.contains("G-47"), "{refused}");
    git(repo, &["merge", "-q", "--ff-only", &lane]);
    git(repo, &["push", "-q", "origin", "main"]);
    let closed = call(&f.worker, close).await;
    assert!(cas_store::get_latest_verification_dispatch(&f.cas_dir(), id).unwrap().is_some(), "{closed}");
    let result = f.worker.task(Parameters(serde_json::from_value(serde_json::json!({
        "action":"start", "id":next.id,
    })).unwrap())).await;
    assert!(result.is_err(), "{result:?}");
    assert_eq!(f.task(&next.id).status, TaskStatus::Open);
}

/// GH #2384: an operations-only epic whose branch is the repository's root
/// commit has no structural range to lint. Its approved epic verification and
/// code-free children close it by the ordinary path; a child code delivery
/// keeps the pre-close hook and its refusal.
#[tokio::test]
async fn ops_only_epic_on_root_commit_closes_by_ordinary_path_gh2384() {
    use cas_types::{Verification, VerificationStatus, VerificationType};
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    let epic_branch = "epic/ops-cas-e2384";
    let f = fixture(&mut env, epic_branch);
    let root = git(f.dir.path(), &["rev-parse", epic_branch]);
    assert!(git(f.dir.path(), &["rev-list", "--parents", "-n1", &root]).split_whitespace().count() == 1);
    let mut epic = assigned("cas-e2384", TaskType::Epic, epic_branch);
    epic.assignee = None;
    epic.branch = Some(epic_branch.into());
    epic.epic_verification_owner = Some("nocode-supervisor-session".into());
    f.put(&epic);
    let mut child = assigned("cas-c2384", TaskType::Chore, epic_branch);
    child.status = TaskStatus::Closed;
    child.assignee = None;
    child.execution_note = Some("no-code".into());
    child.external_ref = Some(PROOF.into());
    child.deliverables.commit_hash = Some(root.clone());
    f.put(&child);
    open_task_store(&f.cas_dir()).unwrap().add_dependency(&Dependency::new(
        child.id.clone(), epic.id.clone(), DependencyType::ParentChild,
    )).unwrap();
    let mut verdict = Verification::new("ver-e2384".into(), epic.id.clone());
    verdict.verification_type = VerificationType::Epic;
    verdict.status = VerificationStatus::Approved;
    verdict.summary = "Operations epic reviewed".into();
    crate::mcp_app_tests::recovery_delivery::record_late_verdict(
        &f.cas_dir(), "nocode-supervisor-session", verdict, VerificationStatus::Rejected,
    );
    let close = serde_json::json!({"action":"close", "id":epic.id, "reason":"All operations children verified"});

    let refused = call(&f.supervisor, close.clone()).await;
    assert!(refused.contains("G-41"), "a child code delivery keeps the hook: {refused}");
    assert_ne!(f.task(&epic.id).status, TaskStatus::Closed);

    // cas-9b06: an integration batch alone is a recorded delivery too.
    child.deliverables.commit_hash = None;
    child.deliverables.integration_batch = Some(cas_types::IntegrationBatchEvidence {
        branch: "batch/ops".into(), tip: root.clone(), base: root.clone(), delivered_head: root.clone(),
        supervisor_id: "nocode-supervisor-session".into(), recorded_at: chrono::Utc::now(),
    });
    f.put(&child);
    let refused = call(&f.supervisor, close.clone()).await;
    assert!(refused.contains("G-41"), "an integration batch keeps the hook: {refused}");
    assert_ne!(f.task(&epic.id).status, TaskStatus::Closed);

    child.deliverables.integration_batch = None;
    f.put(&child);

    // GH #2411: the repository is on GitHub with no merge queue and no
    // declared required checks. The root-commit epic has no delivery, so no
    // CI authority is owed for it.
    let gh = env.home().join("gh");
    crate::test_paths::warm_stub(&gh, r#"#!/bin/sh
case "$1 $2" in
'repo view') printf '%s\n' '{"nameWithOwner":"acme/epic"}' ;;
'api graphql') printf '%s\n' '{"data":{"repository":{"mergeQueue":null}}}' ;;
*) exit 1 ;;
esac
"#);
    env.set(crate::github_issue_attach::GH_BIN_ENV, &gh);
    let bare = f._origin.path().to_str().unwrap();
    git(f.dir.path(), &["config", &format!("url.{bare}.insteadOf"), "https://github.com/acme/epic"]);
    git(f.dir.path(), &["config", "remote.origin.url", "https://github.com/acme/epic"]);

    let response = call(&f.supervisor, close).await;
    let closed = f.task(&epic.id);
    assert_eq!(closed.status, TaskStatus::Closed, "{response}");
    assert!(closed.notes.contains("ver-e2384"), "audit names the verdict: {}", closed.notes);
}

#[tokio::test]
async fn pushed_identity_ignores_stale_anchors_and_receipts_at_park() {
    let mut env = TestEnvGuard::temp_home();
    for stale in ["missing", "ancestor", "landed"] {
        let f = fixture(&mut env, "main");
        let id = "cas-89d85";
        let (checkout, lane) = issue_delivery(&f, id, "main");
        std::fs::write(checkout.join("feature.rs"), "pub fn feature() {}\n").unwrap();
        git(&checkout, &["add", "feature.rs"]);
        git(&checkout, &["commit", "-qm", "feat(cas-89d85): prior delivery"]);
        let prior = git(&checkout, &["rev-parse", "HEAD"]);
        if stale == "landed" {
            git(f.dir.path(), &["merge", "--no-ff", &lane, "-m", "land delivery A"]);
            git(f.dir.path(), &["push", "-q", "origin", "main"]);
        }
        std::fs::write(checkout.join("feature.rs"), "pub fn feature() { println!(\"new\"); }\n").unwrap();
        git(&checkout, &["commit", "-qam", "Continue delivery after takeover"]);
        git(&checkout, &["push", "-q", "origin", &lane]);
        let tip = git(&checkout, &["rev-parse", "HEAD"]);
        let mut task = f.task(id);
        task.deliverables.factory_branch_anchor = Some(if stale == "missing" { "d".repeat(40) } else { prior.clone() });
        if stale == "landed" {
            task.status = TaskStatus::AwaitingMerge;
            task.deliverables.parked_branch = Some(lane.clone());
        }
        task.deliverables.factory_branch_start.as_mut().unwrap().assignee = "previous-worker".into();
        f.put(&task);
        let response = call(&f.worker, serde_json::json!({
            "action":"close", "id":id, "reason":"Delivery continued on the pushed branch",
            "commit_receipt": if stale == "landed" { prior.as_str() } else { "invalid-old-receipt" },
            "completion_receipt":"{}",
        })).await;
        let parked = f.task(id);
        assert_eq!(parked.status, TaskStatus::AwaitingMerge, "{stale}: {response}");
        let recorded = if stale == "landed" { prior.as_str() } else { tip.as_str() };
        assert_eq!(parked.deliverables.factory_branch_anchor.as_deref(), Some(recorded), "{stale}: {response}");
        assert_eq!(parked.deliverables.parked_branch.as_deref(), Some(lane.as_str()));
        assert_eq!(crate::qa_batch::delivery_anchor(f.dir.path(), &parked), Some(tip.clone()));
        let state = open_task_store(&f.cas_dir()).unwrap().get_execution_state(id).unwrap().unwrap();
        assert_eq!(state["qa_impact"]["head_sha"], tip);
        assert!(!commit_is_merged_into_parent(f.dir.path(), &tip, "main"));
    }
}

/// cas-9b06: a reassigned task keeps its first worker's `parked_branch`. Batch
/// QA reads the tip close measures, the new worker's, not the stale lane's.
#[test]
fn batch_qa_reads_the_tip_close_measures_after_reassignment_cas_9b06() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    let id = "cas-9b06";
    let (checkout, lane) = issue_delivery(&f, id, "main");
    let deliver = |branch: &str, body: &str| {
        std::fs::write(checkout.join("feature.rs"), body).unwrap();
        git(&checkout, &["add", "feature.rs"]);
        git(&checkout, &["commit", "-qm", &format!("feat({id}): {branch}")]);
        git(&checkout, &["push", "-q", "origin", branch]);
        git(&checkout, &["rev-parse", "HEAD"])
    };
    git(&checkout, &["checkout", "-q", "-b", "factory/first-worker"]);
    deliver("factory/first-worker", "pub fn first() {}\n");
    git(&checkout, &["checkout", "-q", &lane]);
    let tip = deliver(&lane, "pub fn second() {}\n");
    let mut task = f.task(id);
    task.deliverables.parked_branch = Some("factory/first-worker".into());
    task.deliverables.factory_branch_anchor = Some(tip.clone());
    f.put(&task);

    // Whether or not the first worker's start is still recorded, QA and close agree.
    for start in [task.deliverables.factory_branch_start.take(), None] {
        task.deliverables.factory_branch_start = start;
        let measured = resolve_close_delivery_branch(f.dir.path(), &task, WORKER).unwrap();
        assert_eq!(crate::qa_batch::delivery_anchor(f.dir.path(), &task),
            Some(git(f.dir.path(), &["rev-parse", &format!("origin/{}", measured.trim_start_matches("origin/"))])));
    }
    assert_eq!(crate::qa_batch::delivery_anchor(f.dir.path(), &task), Some(tip));
}

#[tokio::test]
async fn pushed_identity_current_anchor_does_not_preserve_landed_receipt() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    let id = "cas-89d85";
    let (checkout, lane) = issue_delivery(&f, id, "main");
    std::fs::write(checkout.join("feature.rs"), "pub fn feature() {}\n").unwrap();
    git(&checkout, &["add", "feature.rs"]);
    git(&checkout, &["commit", "-qm", "feat(cas-89d85): delivery A"]);
    let landed = git(&checkout, &["rev-parse", "HEAD"]);
    git(f.dir.path(), &["merge", "--no-ff", &lane, "-m", "land delivery A"]);
    git(f.dir.path(), &["push", "-q", "origin", "main"]);
    std::fs::write(checkout.join("feature.rs"), "pub fn feature() { println!(\"new\"); }\n").unwrap();
    git(&checkout, &["commit", "-qam", "fix(cas-89d85): delivery B"]);
    git(&checkout, &["push", "-q", "origin", &lane]);
    let head = git(&checkout, &["rev-parse", "HEAD"]);
    let mut task = f.task(id);
    task.deliverables.factory_branch_anchor = Some(head.clone());
    f.put(&task);
    crate::factory_worker_check::record_passing_test_with_log_for_tests(
        &f.cas_dir(), &checkout, &head, "cas", "test(delivery_b)",
    );

    let response = call(&f.worker, serde_json::json!({
        "action":"close", "id":id, "reason":"Continue with delivery B", "commit_receipt":landed,
    })).await;

    let parked = f.task(id);
    assert_eq!(parked.status, TaskStatus::AwaitingMerge, "{response}");
    assert_eq!(parked.deliverables.factory_branch_anchor.as_deref(), Some(head.as_str()));
    assert_eq!(crate::qa_batch::delivery_anchor(f.dir.path(), &parked), Some(head.clone()));
    let state = open_task_store(&f.cas_dir()).unwrap().get_execution_state(id).unwrap().unwrap();
    assert_eq!(state["qa_impact"]["head_sha"], head);
    assert!(parked.deliverables.test_receipts.iter().any(|receipt| receipt.head == head));
    assert!(!commit_is_merged_into_parent(f.dir.path(), &head, "main"));
}

#[tokio::test]
async fn pushed_identity_g59_refuses_empty_and_unpushed_work() {
    let mut env = TestEnvGuard::temp_home();
    for mode in ["empty", "unpushed", "local-ahead", "landed-anchor-ahead"] {
        let f = fixture(&mut env, "main");
        let id = "cas-89d85";
        let (checkout, lane) = issue_delivery(&f, id, "main");
        if mode != "unpushed" { git(&checkout, &["push", "-q", "origin", &lane]); }
        if mode != "empty" {
            std::fs::write(checkout.join("feature.rs"), "pub fn feature() {}\n").unwrap();
            git(&checkout, &["add", "feature.rs"]);
            git(&checkout, &["commit", "-qm", "feat(cas-89d85): unpushed delivery"]);
        }
        let receipt = (mode == "landed-anchor-ahead").then(|| {
            let base = git(&checkout, &["rev-parse", "main"]);
            let mut task = f.task(id);
            task.deliverables.factory_branch_anchor = Some(base.clone());
            f.put(&task);
            base
        });
        let response = call(&f.worker, serde_json::json!({
            "action":"close", "id":id, "reason":"Attempt delivery", "commit_receipt":receipt,
        })).await;
        assert!(crate::gates::codes_in(&response).contains(&"G-59"), "{mode}: {response}");
        assert_eq!(f.task(id).status, TaskStatus::InProgress);
    }
}

#[tokio::test]
async fn supervisor_close_on_a_landed_receipt_ignores_a_dropped_unpublished_tip_cas_9778() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    env.set("CAS_AGENT_ROLE", "supervisor");
    let id = "cas-9778";
    let (checkout, lane) = issue_delivery(&f, id, "main");
    std::fs::write(checkout.join("feature.rs"), "pub fn feature() {}\n").unwrap();
    git(&checkout, &["add", "feature.rs"]);
    git(&checkout, &["commit", "-qm", "fix(cas-9778): landed delivery"]);
    let landed = git(&checkout, &["rev-parse", "HEAD"]);
    git(&checkout, &["push", "-q", "origin", &lane]);
    git(f.dir.path(), &["merge", "-q", "--no-ff", &lane, "-m", "Merge landed delivery"]);
    git(f.dir.path(), &["push", "-q", "origin", "main"]);
    std::fs::write(checkout.join("corrective.rs"), "pub fn corrective() {}\n").unwrap();
    git(&checkout, &["add", "corrective.rs"]);
    git(&checkout, &["commit", "-qm", "fix(cas-9778): dropped corrective"]);
    let mut task = f.task(id);
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.parked_branch = Some(lane.clone());
    task.deliverables.factory_branch_anchor = Some(git(&checkout, &["rev-parse", "HEAD"]));
    f.put(&task);
    let response = call(&f.supervisor, serde_json::json!({
        "action":"close", "id":id, "reason":"Closed on the landed delivery",
        "commit_receipt":landed, "supervisor_override":true,
    })).await;
    assert_eq!(f.task(id).status, TaskStatus::Closed, "{response}");
}

/// GH #1437: worker A parked, a supervisor transferred the task to worker B
/// and requested changes, and B redid the work on a fresh branch from the
/// target. Once B's branch merges, the task closes without an override and
/// QA batch evidence binds B's merged tip, never A's declined anchor.
#[tokio::test]
async fn transferred_redo_on_fresh_branch_closes_after_merge_gh1437() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    let repo = f.dir.path();
    let checkout = f.cas_dir().join("worktrees").join(WORKER);
    let id = "cas-1437a";
    let agents = open_agent_store(&f.cas_dir()).unwrap();
    agents.register(&Agent::new_with_role("gone-session".into(), "gone-worker".into(), AgentRole::Worker)).unwrap();

    // Worker A's parked delivery on its own lane.
    let old_lane = format!("factory/gone-worker-{id}");
    git(repo, &["checkout", "-q", "-b", &old_lane, "main"]);
    std::fs::write(repo.join("fix.rs"), "pub fn first_attempt() {}\n").unwrap();
    git(repo, &["add", "fix.rs"]);
    git(repo, &["commit", "-q", "-m", &format!("fix({id}): first attempt")]);
    let declined = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["push", "-q", "origin", &old_lane]);
    git(repo, &["checkout", "-q", "main"]);
    let mut task = assigned(id, TaskType::Bug, "main");
    task.status = TaskStatus::AwaitingMerge;
    task.assignee = Some("gone-worker".into());
    task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target: task.deliverables.work_target.clone().unwrap(),
        assignee: "gone-worker".into(), branch: old_lane.clone(),
        base_sha: git(repo, &["rev-parse", "main"]),
    });
    task.deliverables.factory_branch_anchor = Some(declined.clone());
    task.deliverables.parked_branch = Some(old_lane.clone());
    f.put(&task);

    env.set("CAS_AGENT_ROLE", "supervisor");
    let moved = call(&f.supervisor, serde_json::json!({
        "action":"transfer", "id":id, "to_agent":WORKER, "supervisor_override":true,
        "reason":"Worker A shut down",
    })).await;
    assert_eq!(f.task(id).assignee.as_deref(), Some(WORKER), "{moved}");
    let returned = call(&f.supervisor, serde_json::json!({
        "action":"request_changes", "id":id, "reason":"Redo on a fresh branch",
    })).await;
    assert_eq!(f.task(id).status, TaskStatus::Open, "{returned}");

    // Worker B redoes the work on a fresh branch cut from the target.
    env.set("CAS_AGENT_ROLE", "worker");
    let lane = format!("{LANE}-{id}");
    git(&checkout, &["checkout", "-q", "-b", &lane, "main"]);
    let started = call(&f.worker, serde_json::json!({"action":"start", "id":id})).await;
    assert_eq!(f.task(id).status, TaskStatus::InProgress, "{started}");
    // The incident's path: A's tip is not inherited, so start keeps A's source.
    assert_eq!(f.task(id).deliverables.factory_branch_start.unwrap().branch, old_lane, "{started}");
    std::fs::write(checkout.join("fix.rs"), "pub fn redone() {}\n").unwrap();
    git(&checkout, &["add", "fix.rs"]);
    git(&checkout, &["commit", "-q", "-m", &format!("fix({id}): redo")]);
    let redo = git(&checkout, &["rev-parse", "HEAD"]);
    git(&checkout, &["push", "-q", "origin", &lane]);
    let parked = call(&f.worker, serde_json::json!({
        "action":"close", "id":id, "reason":"Redone on a fresh branch",
    })).await;
    assert_eq!(f.task(id).status, TaskStatus::AwaitingMerge, "{started}\n---\n{parked}");
    assert_eq!(f.task(id).deliverables.factory_branch_anchor.as_deref(), Some(redo.as_str()), "{parked}");
    assert!(f.task(id).deliverables.declined_factory_anchors().contains(&declined));

    git(repo, &["merge", "-q", "--no-ff", "-m", "Merge B's redo", &lane]);
    git(repo, &["push", "-q", "origin", "main"]);
    let anchor = crate::qa_batch::resolved_delivery_anchor(repo, &f.task(id), "main");
    assert_eq!(anchor.as_deref(), Some(redo.as_str()), "{parked}");
    env.set("CAS_AGENT_ROLE", "supervisor");
    let closed = call(&f.supervisor, serde_json::json!({
        "action":"close", "id":id, "reason":"B's redo merged",
    })).await;
    assert_eq!(f.task(id).status, TaskStatus::Closed, "{closed}");
}

/// GH #1437, #2312: worker A died mid-delivery and the supervisor moved the
/// task to B. B's start cannot bind the fresh lane yet (A's work is not on it).
/// B then merges A's lane, finishes and pushes. Park binds B's lane as the
/// task source and anchors B's pushed tip, with no supervisor rebind.
#[tokio::test]
async fn transfer_then_merged_prior_lane_rebinds_source_at_park_gh1437_gh2312() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env, "main");
    let repo = f.dir.path();
    let checkout = f.cas_dir().join("worktrees").join(WORKER);
    let id = "cas-2312a";
    let agents = open_agent_store(&f.cas_dir()).unwrap();
    agents.register(&Agent::new_with_role("gone-session".into(), "gone-worker".into(), AgentRole::Worker)).unwrap();

    let train_tip = git(repo, &["rev-parse", "main"]);
    let old_lane = format!("factory/gone-worker-{id}");
    git(repo, &["checkout", "-q", "-b", &old_lane, "main"]);
    std::fs::write(repo.join("fix.rs"), "pub fn started() {}\n").unwrap();
    git(repo, &["add", "fix.rs"]);
    git(repo, &["commit", "-q", "-m", &format!("fix({id}): A's work")]);
    git(repo, &["push", "-q", "origin", &old_lane]);
    git(repo, &["checkout", "-q", "main"]);
    let mut task = assigned(id, TaskType::Bug, "main");
    task.assignee = Some("gone-worker".into());
    task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target: task.deliverables.work_target.clone().unwrap(),
        assignee: "gone-worker".into(), branch: old_lane.clone(), base_sha: train_tip.clone(),
    });
    task.deliverables.factory_branch_anchor = Some(train_tip.clone());
    f.put(&task);

    env.set("CAS_AGENT_ROLE", "supervisor");
    let moved = call(&f.supervisor, serde_json::json!({
        "action":"transfer", "id":id, "to_agent":WORKER,
        "supervisor_override":true, "reason":"Worker A died",
    })).await;
    assert_eq!(f.task(id).deliverables.factory_branch_anchor.as_deref(), Some(train_tip.as_str()), "{moved}");
    let lane = format!("{LANE}-{id}");
    git(&checkout, &["checkout", "-q", "-b", &lane, "main"]);
    env.set("CAS_AGENT_ROLE", "worker");
    let started = call(&f.worker, serde_json::json!({"action":"start", "id":id})).await;
    assert_eq!(f.task(id).deliverables.factory_branch_start.unwrap().branch, old_lane, "{started}");

    // As in the incident, B's own commit need not repeat the task id.
    git(&checkout, &["merge", "-q", "--no-ff", "--no-edit", &format!("origin/{old_lane}")]);
    std::fs::write(checkout.join("fix.rs"), "pub fn finished() {}\n").unwrap();
    git(&checkout, &["add", "fix.rs"]);
    git(&checkout, &["commit", "-q", "-m", "fix: finish the handoff"]);
    let tip = git(&checkout, &["rev-parse", "HEAD"]);
    git(&checkout, &["push", "-q", "origin", &lane]);
    let parked = call(&f.worker, serde_json::json!({
        "action":"close", "id":id, "reason":"Finished A's work",
    })).await;
    let parked_task = f.task(id);
    assert_eq!(parked_task.status, TaskStatus::AwaitingMerge, "{started}\n---\n{parked}");
    assert_eq!(parked_task.deliverables.factory_branch_anchor.as_deref(), Some(tip.as_str()), "{parked}");
    let start = parked_task.deliverables.factory_branch_start.unwrap();
    assert_eq!((start.assignee.as_str(), start.branch.as_str()), (WORKER, lane.as_str()), "{parked}");
}
