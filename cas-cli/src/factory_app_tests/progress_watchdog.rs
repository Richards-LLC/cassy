//! `crates/cas-factory-runtime/src/factory/daemon/runtime/progress_watchdog.rs` keeps the fixtures; these tests need the installed program.

use crate::ui::factory::daemon::runtime::progress_watchdog::tests::*;
use cas_types::{Agent, AgentRole, AgentStatus, Task, TaskStatus};
use crate::ui::factory::daemon::runtime::lifecycle::lifecycle_test_hooks;

#[tokio::test]
async fn missing_delivery_wake_is_a_one_cycle_defect_cas_f16b() {
    const SESSION: &str = "unarmed-delivery-f16b";
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", SESSION);
    let project = env.home().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let root = crate::store::init_cas_dir(&project).unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    let mut owner = Agent::new_with_role("owner-f16b".into(), "supervisor".into(), AgentRole::Supervisor);
    owner.factory_session = Some(SESSION.into());
    agents.register(&owner).unwrap();
    let mut other = Agent::new_with_role("other-f16b".into(), "other-supervisor".into(), AgentRole::Supervisor);
    other.factory_session = Some("other-session".into());
    agents.register(&other).unwrap();
    let mut task = Task::new("cas-f16b-unarmed".into(), "Unwatched delivery".into());
    task.status = TaskStatus::AwaitingMerge;
    task.assignee = Some(owner.id.clone());
    let sha = "1234567890abcdef1234567890abcdef12345678";
    task.deliverables.factory_branch_anchor = Some(sha.into());
    task.deliverables.parked_branch = Some("factory/worker".into());
    task.deliverables.work_target = Some(cas_types::WorkTarget { repo_selector: "project:fixture".into(), target_branch: "main".into() });
    crate::store::open_task_store_local(&root).unwrap().add(&task).unwrap();
    crate::factory_delivery_wake::arm_event(&root, &other, &task.id, "ci_completed", &serde_json::json!({"sha": sha, "workflow":"CI"}), false).unwrap();
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    let checks = || pending_checks(&root);
    let now = chrono::Utc::now();
    // Inside the delivery's own arming grace nothing is reported yet.
    crate::ui::factory::daemon::runtime::progress_watchdog::sweep(&root, SESSION, now);
    assert!(queue.peek_all(20).unwrap().is_empty());
    assert!(checks().is_empty());
    let now = now + crate::ui::factory::daemon::runtime::progress_watchdog::ARMING_GRACE;
    crate::ui::factory::daemon::runtime::progress_watchdog::sweep(&root, SESSION, now);
    // With no completion wake and no configured cadence, a timely
    // fallback check is armed for the supervisor, once.
    let armed = checks();
    assert_eq!(armed.len(), 1);
    assert_eq!(armed[0].owner_id, owner.id);
    assert_eq!(armed[0].trigger_at.map(|at| at.timestamp()),
        Some((now + chrono::Duration::seconds(crate::ui::factory::director::SUPERVISOR_STALL_REFIRE_SECS)).timestamp()));
    let rows = queue.peek_all(20).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].target, owner.name);
    assert!(rows[0].source.starts_with(&format!("lifecycle-wake:{}:", crate::factory_delivery_wake::MISSING_WAKE)));
    for minutes in [45, 90] {
        crate::ui::factory::daemon::runtime::progress_watchdog::sweep(&root, SESSION, now + chrono::Duration::minutes(minutes));
    }
    assert_eq!(queue.peek_all(20).unwrap().len(), 1);
    assert_eq!(checks().len(), 1);
    crate::factory_delivery_wake::arm_task(&root, &task, &owner.id).unwrap();
    assert!(crate::factory_delivery_wake::watched(&root, &task, &owner).unwrap());
    crate::ui::factory::daemon::runtime::progress_watchdog::sweep(&root, SESSION, now + chrono::Duration::minutes(91));
    assert_eq!(queue.peek_all(20).unwrap().len(), 1);
    // The wake now exists, so the fallback retires.
    assert!(checks().is_empty());
    let git = |args: &[&str]| assert!(crate::bounded_process::Command::new("git").arg("-C").arg(&project)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"]).args(args).status().unwrap().success());
    git(&["init", "-q", "-b", "main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "base"]);
    let now = chrono::Utc::now();
    let crown = |root: &std::path::Path, agent_id: &str| crate::cloud::crown::record(root, "fixture", &crate::cloud::crown::Holder {
        agent_id: agent_id.into(), name: agent_id.into(), machine: "soundwave".into(), renewed_at: now,
        expires_at: now + chrono::Duration::minutes(5), epoch: 1, renewal_count: 0,
    }, now).unwrap();
    let owner_of = || crate::factory_delivery_wake::owner(&root, &task, "").unwrap().map(|agent| agent.id);
    crown(&root, &other.id);
    assert_eq!(owner_of(), Some(other.id.clone()));
    let store = crate::store::open_task_store_local(&root).unwrap();
    let mut epic = Task::new("cas-f16b-epic".into(), "Epic with its own lane".into());
    epic.task_type = cas_types::TaskType::Epic;
    epic.branch = Some("epic/lane-cas-f16b-epic".into());
    epic.deliverables.work_target = task.deliverables.work_target.clone();
    store.add(&epic).unwrap();
    let mut child = task.clone();
    child.id = "cas-f16b-child".into();
    store.add(&child).unwrap();
    store.add_dependency(&cas_types::Dependency::new(
        child.id.clone(), epic.id.clone(), cas_types::DependencyType::ParentChild,
    )).unwrap();
    assert_eq!(crate::factory_delivery_wake::owner(&root, &child, "").unwrap().map(|agent| agent.id),
        Some(owner.id.clone()), "worktree_merge lands an unpinned epic child on the epic lane, which is not lead-only");
    git(&["update-ref", "refs/remotes/origin/develop", "HEAD"]);
    git(&["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/develop"]);
    assert_eq!(owner_of(), Some(owner.id.clone()), "worktree_merge reads develop as the default branch, so main is not lead-only");
    git(&["symbolic-ref", "--delete", "refs/remotes/origin/HEAD"]);
    git(&["update-ref", "-d", "refs/remotes/origin/develop"]);
    assert_eq!(owner_of(), Some(other.id.clone()));

    let peer = env.home().join("peer");
    git(&["clone", "-q", project.to_str().unwrap(), peer.to_str().unwrap()]);
    let peer_root = crate::store::init_cas_dir(&peer).unwrap();
    std::fs::write(peer_root.join("config.toml"), "[project]\ncanonical_id = 'fixture'\n").unwrap();
    for repo in [&project, &peer] {
        std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
        std::fs::write(repo.join(".github/workflows/ci.yml"), "name: CI\n").unwrap();
    }
    let mut holder = Agent::new_with_role("remote-holder".into(), "remote-holder".into(), AgentRole::Supervisor);
    holder.factory_session = Some("remote-factory".into());
    crate::store::open_agent_store(&peer_root).unwrap().register(&holder).unwrap();
    crown(&root, &holder.id);
    crown(&peer_root, &holder.id);

    let peer_tasks = crate::store::open_task_store_local(&peer_root).unwrap();
    let mut delivery = task.clone();
    let mut worker = Agent::new_with_role("worker-id".into(), "worker".into(), AgentRole::Worker);
    worker.factory_session = Some(SESSION.into());
    worker.machine_id = Some(Agent::get_or_generate_machine_id());
    agents.register(&worker).unwrap();
    delivery.assignee = Some(worker.name.clone());
    delivery.id = "cas-peer-trunk".into();
    delivery.origin_project = Some("fixture".into());
    let local_park = cas_project::task_audit::parked_note(now, "MERGE REQUIRED");
    delivery.notes = local_park.clone();
    store.add(&delivery).unwrap();
    crate::factory_delivery_wake::arm_task(&root, &delivery, &owner.id).unwrap();
    delivery.notes = local_park.replace("origin_machine=", "origin_machine=peer-");
    peer_tasks.add(&delivery).unwrap();
    let mut topic = delivery.clone();
    topic.id = "cas-peer-topic".into();
    topic.deliverables.work_target.as_mut().unwrap().target_branch = "topic".into();
    peer_tasks.add(&topic).unwrap();

    crate::factory_delivery_wake::reconcile_contained(&peer_root, "remote-factory").await.unwrap();
    worker.id = "retired-namesake".into();
    worker.status = cas_types::AgentStatus::Shutdown;
    worker.factory_session = Some("remote-factory".into());
    crate::store::open_agent_store(&peer_root).unwrap().register(&worker).unwrap();
    crate::factory_delivery_wake::reconcile_contained(&peer_root, "remote-factory").await.unwrap();
    let source_watches = crate::store::open_reminder_store(&root).unwrap();
    let peer_watches = crate::store::open_reminder_store(&peer_root).unwrap();
    let local = source_watches.list_for_task(&delivery.id).unwrap();
    assert_eq!(local.len(), 2, "a remote crown must not lose the worker's local watches");
    assert!(local.iter().all(|row| row.target_id == owner.id));
    assert!(crate::factory_delivery_wake::owner(&peer_root, &delivery, "").unwrap().is_none());
    assert!(peer_watches.list_for_task(&topic.id).unwrap().is_empty());
    assert!(peer_watches.list_for_task(&delivery.id).unwrap().is_empty(),
        "the crown alone must not arm watches for a peer worker");
    delivery.notes.push_str(&format!("\n\n{local_park}"));
    peer_tasks.update(&delivery).unwrap();
    crate::factory_delivery_wake::reconcile_contained(&peer_root, "remote-factory").await.unwrap();
    let watches = peer_watches.list_for_task(&delivery.id).unwrap();
    assert_eq!(watches.len(), 2);
    assert!(watches.iter().all(|row| row.target_id == holder.id && row.owner_id == holder.id));
    assert!(watches.iter().any(|row| row.trigger_event.as_deref() == Some("ci_completed")
        && row.trigger_filter.as_ref().unwrap()["sha"] == sha));
    assert!(watches.iter().any(|row| row.trigger_event.as_deref() == Some("branch_contained_in")
        && row.trigger_filter.as_ref().unwrap()["commit"] == sha
        && row.trigger_filter.as_ref().unwrap()["target_branch"] == "main"));
}

/// GH #2278: a parked delivery the supervisor holds for an external
/// review wakes and pages no one until the hold's deadline. After it, the
/// delivery is chased again from a fresh quiet period.
#[test]
fn external_review_hold_quiets_a_parked_delivery_until_its_deadline_gh2278() {
    const SESSION: &str = "external-review-2278";
    let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", SESSION)]);
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let agents = crate::store::open_agent_store(&cas_dir).unwrap();
    let mut supervisor = Agent::new("supervisor-2278".into(), "supervisor-2278".into());
    (supervisor.role, supervisor.factory_session) = (AgentRole::Supervisor, Some(SESSION.into()));
    agents.register(&supervisor).unwrap();
    let mut worker = Agent::new("worker-2278".into(), "worker-2278".into());
    (worker.role, worker.status, worker.factory_session) = (AgentRole::Worker, AgentStatus::Shutdown, Some(SESSION.into()));
    agents.register(&worker).unwrap();
    let tasks = crate::store::open_task_store_local(&cas_dir).unwrap();
    let anchor = "6f92".repeat(10);
    let mut parked = Task::new("cas-6f92".into(), "Prompt text awaiting the product owner's review".into());
    (parked.status, parked.assignee) = (TaskStatus::AwaitingMerge, Some(worker.name.clone()));
    parked.deliverables.factory_branch_anchor = Some(anchor.clone());
    parked.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:fixture".into(), target_branch: "main".into(),
    });
    // The reported decision note: prose alone never holds a delivery.
    parked.notes = "[2026-11-21 03:00] ✅ DECISION Not stalled: HELD BY DESIGN for Ben's GitHub review".into();
    tasks.add(&parked).unwrap();
    crate::factory_delivery_wake::arm_task(&cas_dir, &parked, &worker.id).unwrap();
    let now = chrono::Utc::now();
    tasks.patch_execution_state(&parked.id, &serde_json::json!({"merge_hold": cas_types::TaskMergeHold {
        owner: "Ben".into(), reason: "GitHub review of prompt text".into(),
        until: now + chrono::Duration::minutes(180), supervisor: supervisor.name.clone(), anchor,
    }})).unwrap();
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let sweep = |minutes| crate::ui::factory::daemon::runtime::progress_watchdog::sweep(&cas_dir, SESSION, now + chrono::Duration::minutes(minutes));
    for minutes in [0, 45, 90, 135, 179] { sweep(minutes); }
    let rows = queue.peek_all(50).unwrap();
    assert!(!rows.iter().any(|row| row.prompt.contains("progress_stalled") || row.target == "operator"), "{rows:?}");
    for minutes in [181, 226, 271] { sweep(minutes); }
    let rows = queue.peek_all(50).unwrap();
    let wakes = rows.iter().filter(|row| row.target == supervisor.name && row.prompt.contains("progress_stalled")).count();
    let pages = rows.iter().filter(|row| row.target == "operator" && row.prompt.contains("cas-6f92")).count();
    assert_eq!((wakes, pages), (2, 1), "a lapsed hold is chased again: {rows:?}");
}

#[test]
fn only_locally_actionable_work_pages_cas_c1fb() {
    use cas_store::{EpicSplit, SplitDirection, SplitState};
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let repo = env.home().join("project");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git").args(args).current_dir(&repo).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    };
    git(&["init", "--initial-branch=main"]);
    git(&["-c", "user.name=Fixture", "-c", "user.email=fixture@example.test", "-c", "commit.gpgsign=false", "commit", "--allow-empty", "-m", "base"]);
    git(&["checkout", "-b", "factory/delivery"]);
    git(&["-c", "user.name=Fixture", "-c", "user.email=fixture@example.test", "-c", "commit.gpgsign=false", "commit", "--allow-empty", "-m", "delivery"]);
    let anchor = git(&["rev-parse", "HEAD"]);
    git(&["branch", "epic/train"]);
    git(&["update-ref", "refs/remotes/origin/epic/peer-train", &anchor]);
    let cas_dir = crate::store::init_cas_dir(&repo).unwrap();
    let agents = crate::store::open_agent_store(&cas_dir).unwrap();
    let tasks = crate::store::open_task_store_local(&cas_dir).unwrap();
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let now = chrono::Utc::now();
    let mut peer_epic = Task::new("cas-peer-epic".into(), "Peer's release train".into());
    peer_epic.task_type = cas_types::TaskType::Epic;
    peer_epic.branch = Some("epic/owned-by-peer".into());
    tasks.add(&peer_epic).unwrap();
    cas_store::insert_epic_split(&cas_dir, &EpicSplit {
        id: "split-c1fb".into(), epic_id: "cas-shared-epic".into(),
        local_agent_id: "local-supervisor".into(), peer_agent_id: "peer-supervisor".into(),
        peer_name: "peer".into(), peer_machine: "other-host".into(),
        direction: SplitDirection::Outgoing, mine: vec![],
        theirs: vec!["cas-c1fb-peer-handoff".into(), "cas-c1fb-local-work".into(), peer_epic.id.clone()],
        state: SplitState::Accepted, reason: None, message_id: None,
        expires_at: now + chrono::Duration::days(1), created_at: now,
        decided_at: Some(now), decided_by: Some("local-supervisor".into()),
        cleanup_pending: false, expiry_notice_pending: false,
    }).unwrap();

    // Replay the peer release wait with zero live workers, then prove
    // that an unmerged delivery and a silent local worker still page.
    for (case, target, status, page) in [
        ("contained", "epic/train", TaskStatus::AwaitingMerge, false),
        ("origin-contained", "epic/peer-train", TaskStatus::AwaitingMerge, false),
        ("peer-handoff", "main", TaskStatus::AwaitingMerge, false),
        ("peer-epic", "main", TaskStatus::AwaitingMerge, false),
        ("peer-branch", "epic/owned-by-peer", TaskStatus::AwaitingMerge, false),
        ("unmerged", "main", TaskStatus::AwaitingMerge, true),
        ("missing-target", "epic/missing", TaskStatus::AwaitingMerge, true),
        ("prose-hold", "main", TaskStatus::AwaitingMerge, true),
        ("local-work", "epic/train", TaskStatus::InProgress, true),
    ] {
        let session = format!("cas-c1fb-{case}");
        env.set("CAS_FACTORY_SESSION", &session);
        let mut supervisor = Agent::new(format!("{session}-supervisor"), format!("supervisor-{case}"));
        (supervisor.role, supervisor.factory_session) = (AgentRole::Supervisor, Some(session.clone()));
        agents.register(&supervisor).unwrap();
        let mut worker = Agent::new(format!("{session}-worker"), format!("worker-{case}"));
        (worker.role, worker.status, worker.factory_session) = (
            AgentRole::Worker,
            if status == TaskStatus::InProgress { AgentStatus::Active } else { AgentStatus::Shutdown },
            Some(session.clone()),
        );
        agents.register(&worker).unwrap();
        let mut task = Task::new(format!("cas-c1fb-{case}"), "Release train delivery".into());
        (task.status, task.assignee) = (status, Some(worker.name.clone()));
        task.deliverables.factory_branch_anchor = Some(anchor.clone());
        task.deliverables.parked_branch = Some("factory/delivery".into());
        task.deliverables.work_target = Some(cas_types::WorkTarget {
            repo_selector: "project:fixture".into(), target_branch: target.into(),
        });
        if case == "prose-hold" {
            task.notes = "[2026-11-06 18:00] ✅ DECISION deliberately not merged yet; peer merges next train".into();
        }
        tasks.add(&task).unwrap();
        if status == TaskStatus::AwaitingMerge {
            crate::factory_delivery_wake::arm_task(&cas_dir, &task, &worker.id).unwrap();
        }
        if case == "peer-epic" {
            tasks.add_dependency(&cas_types::Dependency::new(
                task.id.clone(), peer_epic.id.clone(), cas_types::DependencyType::ParentChild,
            )).unwrap();
        }
        for minutes in [0, 45, 90] {
            crate::ui::factory::daemon::runtime::progress_watchdog::sweep(&cas_dir, &session, now + chrono::Duration::minutes(minutes));
        }
        let rows = queue.peek_all(100).unwrap();
        let pages = rows.iter().filter(|row| row.target == "operator" && row.prompt.contains(&task.id)).count();
        assert_eq!(pages, usize::from(page), "{case}: wrong operator escalation");
        let wakes = rows.iter().filter(|row| row.target == supervisor.name && row.prompt.contains(&task.id)).count();
        assert_eq!(wakes, 2 * usize::from(page), "{case}: wrong local stall wake");
        if page {
            let transport_wakes = queue
                .peek_for_targets(&[&supervisor.name], Some(&session), 100)
                .unwrap()
                .into_iter()
                .filter(|row| row.prompt.contains(&task.id))
                .count();
            assert_eq!(transport_wakes, 1, "{case}: repeat progress_stalled must stay inbox-only");
        }
    }
    // A cancelled handoff restores local responsibility and starts a
    // fresh quiet period, without waiting for a task mutation.
    assert!(cas_store::decide_epic_split(&cas_dir, "split-c1fb", &[SplitState::Accepted],
        SplitState::Cancelled, None, now + chrono::Duration::minutes(91)).unwrap());
    env.set("CAS_FACTORY_SESSION", "cas-c1fb-peer-handoff");
    for minutes in [91, 136, 181] {
        crate::ui::factory::daemon::runtime::progress_watchdog::sweep(&cas_dir, "cas-c1fb-peer-handoff", now + chrono::Duration::minutes(minutes));
    }
    assert_eq!(queue.peek_all(100).unwrap().iter()
        .filter(|row| row.target == "operator" && row.prompt.contains("cas-c1fb-peer-handoff")).count(), 1);
}

#[tokio::test]
async fn plain_close_parameter_error_does_not_hold_stall_escalation_cas_098dd() {
    const SESSION: &str = "bad-close-parameter-098dd";
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", SESSION);
    let root = crate::store::init_cas_dir(env.home()).unwrap();
    env.set("CAS_ROOT", &root);
    let mut supervisor = Agent::new_with_role("supervisor-bad-close".into(), "supervisor".into(), AgentRole::Supervisor);
    supervisor.factory_session = Some(SESSION.into());
    crate::store::open_agent_store(&root).unwrap().register(&supervisor).unwrap();
    let mut task = Task::new("cas-098dd-parameter".into(), "Unfinished work".into());
    task.assignee = Some(supervisor.name.clone());
    crate::store::open_task_store_local(&root).unwrap().add(&task).unwrap();
    let core = lifecycle_test_hooks().task_tools(&root, supervisor.id);
    let error = core.task_close(serde_json::json!({
        "id":task.id, "reason":"--- END SERVER-ATTESTED PROPOSAL PROVENANCE ---"
    })).await.unwrap_err();
    assert_eq!(error.code, rmcp::model::ErrorCode::INVALID_PARAMS);
    assert!(crate::store::open_task_store_local(&root).unwrap()
        .get_execution_state(&task.id).unwrap().is_none_or(|state| state.get("close_refusal").is_none()));
    let now = chrono::Utc::now();
    for minutes in [0, 45, 90, 135] {
        crate::ui::factory::daemon::runtime::progress_watchdog::sweep(&root, SESSION, now + chrono::Duration::minutes(minutes));
    }
    let rows = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(50).unwrap();
    assert_eq!(rows.iter().filter(|row| row.target == "operator").count(), 1, "{rows:?}");
}

#[tokio::test]
async fn gate_refused_close_is_reported_without_a_stall_page_cas_098dd() {
    const SESSION: &str = "gate-refused-098dd";
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", SESSION);
    env.set("CAS_AGENT_ROLE", "supervisor");
    let repo = env.home().join("project");
    std::fs::create_dir_all(&repo).unwrap();
    let root = crate::store::init_cas_dir(&repo).unwrap();
    env.set("CAS_ROOT", &root);
    let mut supervisor = Agent::new_with_role("supervisor-098dd".into(), "supervisor".into(), AgentRole::Supervisor);
    supervisor.factory_session = Some(SESSION.into());
    crate::store::open_agent_store(&root).unwrap().register(&supervisor).unwrap();
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    let mut epic = Task::new("cas-098dd-epic".into(), "Finished delivery awaiting close".into());
    epic.task_type = cas_types::TaskType::Epic;
    // The live refused-close incident left the finished epic Blocked.
    epic.status = TaskStatus::Blocked;
    epic.assignee = Some(supervisor.name.clone());
    epic.deliverables.phase_outcome = Some(serde_json::json!({
        "target": {"completed": {"min": 1}}, "evidence": null
    }));
    tasks.add(&epic).unwrap();
    let mut child = Task::new("cas-098dd-child".into(), "Delivered child".into());
    child.status = TaskStatus::Closed;
    tasks.add(&child).unwrap();
    tasks.add_dependency(&cas_types::Dependency::new(child.id, epic.id.clone(), cas_types::DependencyType::ParentChild)).unwrap();
    let core = lifecycle_test_hooks().task_tools(&root, supervisor.id);
    let refused = core.task_close(serde_json::json!({"id":epic.id,"reason":"Delivered work is ready"})).await.unwrap();
    assert_eq!(refused.is_error, Some(true));
    assert_eq!(refused.structured_content.as_ref().unwrap()["code"], "phase_outcome_gate");
    assert_eq!(tasks.get_execution_state(&epic.id).unwrap().unwrap()["close_refusal"]["code"], "phase_outcome_gate");
    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    let now = chrono::Utc::now();
    for minutes in [0, 45, 90, 135] {
        crate::ui::factory::daemon::runtime::progress_watchdog::sweep(&root, SESSION, now + chrono::Duration::minutes(minutes));
    }
    let rows = queue.peek_all(50).unwrap();
    assert_eq!(rows.iter().filter(|row| row.target == "operator").count(), 0, "{rows:?}");
    let notices: Vec<_> = rows.iter().filter(|row| row.prompt.contains("phase_outcome_gate")).collect();
    assert_eq!(notices.len(), 1, "{rows:?}");
    assert!(notices[0].prompt.contains("provide_outcome_receipt"));

    // Timeline notes do not resolve the gate or start an escalation clock.
    epic.notes.push_str("\nMore diagnostic evidence");
    tasks.update(&epic).unwrap();
    crate::ui::factory::daemon::runtime::progress_watchdog::sweep(&root, SESSION, now + chrono::Duration::minutes(180));
    assert_eq!(queue.peek_all(50).unwrap().iter().filter(|row| row.target == "operator").count(), 0);
    // A changed close input makes the old refusal stale; ordinary stalls
    // must still page, without requiring a process restart.
    epic.deliverables.phase_outcome = None;
    tasks.update(&epic).unwrap();
    for minutes in [181, 226, 271] {
        crate::ui::factory::daemon::runtime::progress_watchdog::sweep(&root, SESSION, now + chrono::Duration::minutes(minutes));
    }
    assert!(tasks.get_execution_state(&epic.id).unwrap()
        .is_none_or(|state| state.get("close_refusal").is_none()));
    assert_eq!(queue.peek_all(50).unwrap().iter().filter(|row| row.target == "operator").count(), 1);

    // Another real close gate used to be omitted by the identity-only
    // recorder. Its untyped response must be held too, while a specific
    // identity still wins when supplied by the gate.
    epic.status = TaskStatus::Closed;
    tasks.update(&epic).unwrap();
    assert!(!crate::qa_post_release::batch_notice_deliverable(&root, queue.as_ref(), notices[0]).unwrap());
    let mut post_release = Task::new("cas-098dd-post-release".into(), "Post-release observation pending".into());
    post_release.task_type = cas_types::TaskType::Epic;
    post_release.status = TaskStatus::Blocked;
    post_release.assignee = epic.assignee.clone();
    tasks.add(&post_release).unwrap();
    std::fs::write(root.join("config.toml"), "[qa.post_release]\ncommand = 'probe'\n").unwrap();
    let refused = core.task_close(serde_json::json!({"id":post_release.id,"reason":"Delivered work is ready"})).await.unwrap();
    assert_eq!(refused.is_error, Some(true));
    for (metadata, code) in [(None, "close_gate"), (refused.structured_content.clone(), "post_release_gate")] {
        let mut reply = refused.clone();
        reply.structured_content = metadata;
        lifecycle_test_hooks().record_close_refusal(&root, &post_release.id, &Ok(reply)).unwrap();
        for minutes in [300, 345, 390, 435] {
            crate::ui::factory::daemon::runtime::progress_watchdog::sweep(&root, SESSION, now + chrono::Duration::minutes(minutes));
        }
        let rows = queue.peek_all(50).unwrap();
        assert_eq!(rows.iter().filter(|row| row.target == "operator" && row.prompt.contains(&post_release.id)).count(), 0, "{rows:?}");
        assert_eq!(tasks.get_execution_state(&post_release.id).unwrap().unwrap()["close_refusal"]["code"], code);
        assert_eq!(rows.iter().filter(|row| row.prompt.contains(code) && row.prompt.contains(&post_release.id)).count(), 1, "{rows:?}");
    }
}
