// Drives `cas_factory_runtime::factory::app` through hosts only this application installs.

use crate::ui::factory::app::tests::*;
use cas_factory::TaskSummary;
use cas_types::{Priority, Task, TaskStatus, TaskType};
use chrono::{DateTime, Utc};
use crate::store::open_prompt_queue_store;
use crate::test_env_guard::TestEnvGuard;
use crate::ui::factory::app::DirectorEvent;
use crate::ui::factory::app::session_metadata::stall_session_progress_named;
use crate::ui::factory::daemon::runtime::queue_and_events::commander_tests::answer_ask;
use crate::ui::factory::director::DirectorStores;
use crate::ui::factory::session::metadata_path;
use std::fs;
use std::io::Write;
use std::time::{Duration, Instant};

fn task_summary(
    id: &str,
    title: &str,
    epic: Option<&str>,
    assignee: Option<&str>,
) -> TaskSummary {
    TaskSummary {
        id: id.to_string(),
        title: title.to_string(),
        status: TaskStatus::Open,
        priority: Priority::MEDIUM,
        assignee: assignee.map(str::to_string),
        task_type: TaskType::Task,
        epic: epic.map(str::to_string),
        branch: None,
        updated_at: None,
        epic_verification_owner: None,
    }
}

/// cas-ee0a: overnight a ready backlog alone woke supervisors every 10-30
/// minutes with "spawn worker(s) for ready/open task(s)". Ready work is
/// the operator's call, not a stall; only the focused epic's exit steps
/// (merge, then assembly) wake a silent supervisor, and a covering
/// reminder or open operator ask still quiets them.
#[test]
fn director_refresh_stalls_on_exit_steps_not_ready_backlog_cas_ee0a() {
    use cas_store::{AgentStore, ReminderStore, TaskStore};
    use cas_types::{Agent, AgentRole, Dependency, DependencyType};
    use crate::ui::factory::director::{DirectorStores, SupervisorActionableState, SupervisorStallTracker};

    let mut env = TestEnvGuard::temp_home();
    let session = "stall-snapshot";
    env.set("CAS_FACTORY_SESSION", session);
    let project = tempfile::tempdir().unwrap();
    let cas = crate::store::init_cas_dir(project.path()).unwrap();
    let stores = DirectorStores::open(&cas).unwrap();
    let now = chrono::Utc::now();
    let last_call = now - chrono::Duration::minutes(30);
    let mut metadata = crate::ui::factory::session::create_metadata(
        session, 1, "supervisor", &["idle-worker".into()], None, None, None,
    );
    metadata.pinned_epic_id = Some("cas-epic".into());
    metadata.last_supervisor_mcp_call_at = Some(last_call);
    metadata.supervisor_stall = SupervisorStallTracker {
        actionable_idle_secs: 600,
        last_supervisor_activity_at: Some(last_call),
        ..Default::default()
    };
    let path = crate::ui::factory::session::metadata_path(session);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, serde_json::to_string(&metadata).unwrap()).unwrap();

    let mut epic = Task::new("cas-epic".into(), "Focused epic".into());
    epic.task_type = TaskType::Epic;
    epic.status = TaskStatus::InProgress;
    stores.task_store.add(&epic).unwrap();
    let mut child = Task::new("cas-child".into(), "Ready child".into());
    let mut parked = Task::new("cas-parked".into(), "Parked delivery".into());
    for task in [&child, &parked] {
        stores.task_store.add(task).unwrap();
        stores.task_store.add_dependency(&Dependency::new(
            task.id.clone(), epic.id.clone(), DependencyType::ParentChild,
        )).unwrap();
    }
    let mut worker = Agent::new("id-worker".into(), "idle-worker".into());
    worker.role = AgentRole::Worker;
    worker.factory_session = Some(session.into());
    worker.registered_at = last_call;
    // A local factory worker's delivery, not a peer machine's.
    worker.machine_id = Some(Agent::get_or_generate_machine_id());
    stores.agent_store.register(&worker).unwrap();

    let mut app = crate::ui::factory::app::FactoryApp::for_test();
    app.cas_dir = cas.clone();
    app.factory_session = Some(session.into());
    app.supervisor_name = "supervisor".into();
    app.supervisor_stall_after_secs = 600;
    app.director_data.git_loaded = true;
    app.last_git_refresh = std::time::Instant::now();
    let refresh = |app: &mut crate::ui::factory::app::FactoryApp| {
        app.last_db_fingerprint = None;
        app.supervisor_stall_tracker = None;
        let load = app.director_refresh_request().read(Some(&stores));
        app.resolve_snapshot_ci(&load);
        app.apply_director_refresh(load).unwrap().into_iter().filter_map(|event| {
            if let DirectorEvent::SupervisorStalled { next_step, .. } = event {
                Some(next_step)
            } else {
                None
            }
        }).collect::<Vec<_>>()
    };
    // A ready child and an idle worker under a silent supervisor: no wake.
    assert!(refresh(&mut app).is_empty());

    parked.status = TaskStatus::AwaitingMerge;
    parked.assignee = Some(worker.id.clone());
    stores.task_store.update(&parked).unwrap();
    let merge = refresh(&mut app);
    assert!(matches!(
        merge.as_slice(),
        [SupervisorActionableState::MergeBranches { branches }]
            if branches.iter().map(|(task, ..)| task.as_str()).eq([parked.id.as_str()])
    ), "{merge:?}");

    let shipped = now - chrono::Duration::hours(3);
    for task in [&mut child, &mut parked] {
        task.status = TaskStatus::Closed;
        task.closed_at = Some(shipped - chrono::Duration::hours(1));
        stores.task_store.update(task).unwrap();
    }
    let reminders = stores.reminder_store.as_ref().unwrap();
    reminders.init().unwrap();
    let reminder = reminders.create_with_scope(
        "supervisor", Some("supervisor"), "Check delivery later",
        cas_store::ReminderTriggerType::Time,
        Some(now + chrono::Duration::minutes(5)), None, None, 0,
        Some(session), None, false, None,
    ).unwrap();
    assert!(refresh(&mut app).is_empty());

    reminders.cancel(reminder, "supervisor").unwrap();
    let queue = crate::store::open_prompt_queue_store(&cas).unwrap();
    let ask = queue.record_operator_turn(&cas_store::OperatorTurn {
        source: "supervisor", target: "operator", prompt: r#"{"kind":"ask","message":"Proceed?"}"#,
        factory_session: Some(session),
        metadata: cas_store::OperatorTurnMetadata {
            kind: Some("ask"), origin: Some(&cas_store::QueueOrigin::Daemon), ..Default::default()
        },
    }).unwrap().id();
    assert!(refresh(&mut app).is_empty());
    let already_detected = DirectorEvent::SupervisorStalled {
        next_step: SupervisorActionableState::AssembleGatePipeline { epic_id: epic.id.clone() },
        occurrence: now.to_rfc3339(), actionable_idle_secs: 600,
        operator_page_episode: None,
    };
    assert!(!app.supervisor_stall_event_is_current(
        &already_detected, &app.unfiltered_director_data, &Default::default(),
        &crate::ui::factory::app::stall_session_progress_named(&cas, session, Some(&epic.id)),
    ));
    answer_ask(&cas, session, ask, "Proceed");

    // GH #2825: an epic whose supervisor recorded a passing ASSEMBLY_PROOF
    // has run its integration gate; "assemble the epic" is not a wake
    // while only its close is held.
    let mut held = stores.task_store.get(&epic.id).unwrap();
    held.notes = "ASSEMBLY_PROOF: head=abc result=PASS command=suite log=assembly.log".into();
    stores.task_store.update(&held).unwrap();
    assert!(refresh(&mut app).is_empty());
    // Re-read before clearing: an update from a stale `updated_at` merges
    // the stored notes back in (cas-3045), so the proof would survive.
    let mut held = stores.task_store.get(&epic.id).unwrap();
    held.notes.clear();
    stores.task_store.update(&held).unwrap();
    let assemble = vec![SupervisorActionableState::AssembleGatePipeline {
        epic_id: epic.id.clone(),
    }];
    assert_eq!(refresh(&mut app), assemble);

    // cas-f15d: Dec 20 (notices 163685/163697, reminder #18049) a pending
    // epic-scoped Release `ci_completed` watch did not quiet assembly wakes.
    let release_sha = "2de6a9b9ec9ea2a93edd076eac23bd2a5f78951e";
    let release_filter = serde_json::json!({"sha": release_sha, "workflow": "248982239"});
    let release = reminders.create_with_scope(
        "supervisor", Some("supervisor"), "v9.99.1 Release 50678221703 for PR #2963",
        cas_store::ReminderTriggerType::Event, None, Some("ci_completed"),
        Some(&release_filter), 604_800, Some(session), Some(session), true, Some(&epic.id),
    ).unwrap();
    assert!(refresh(&mut app).is_empty(), "pending release watch quiets assembly");
    assert!(!app.supervisor_stall_event_is_current(
        &already_detected, &app.unfiltered_director_data, &Default::default(),
        &crate::ui::factory::app::stall_session_progress_named(&cas, session, Some(&epic.id)),
    ));

    // Unrelated actions still wake while the epic's release watch is pending.
    let mut reparked = stores.task_store.get(&parked.id).unwrap();
    reparked.status = TaskStatus::AwaitingMerge;
    stores.task_store.update(&reparked).unwrap();
    let merge = refresh(&mut app);
    assert!(matches!(
        merge.as_slice(),
        [SupervisorActionableState::MergeBranches { branches }]
            if branches.iter().map(|(task, ..)| task.as_str()).eq([parked.id.as_str()])
    ), "{merge:?}");
    let mut reparked = stores.task_store.get(&parked.id).unwrap();
    reparked.status = TaskStatus::Closed;
    reparked.closed_at = Some(shipped - chrono::Duration::minutes(28));
    stores.task_store.update(&reparked).unwrap();
    assert!(refresh(&mut app).is_empty());

    // Release failure/completion fires the reminder; once no longer pending
    // (even while recently fired in the snapshot), assembly wakes return.
    assert!(reminders.mark_fired(
        release,
        Some(&serde_json::json!({"event_type": "ci_completed", "data": {"outcome": "failure"}})),
    ).unwrap());
    assert_eq!(refresh(&mut app), assemble, "fired release watch restores assembly wake");

    // Negative controls: unrelated reminders do not suppress genuine assembly.
    let mut supervisor = Agent::new_with_role(
        "id-supervisor".into(), "supervisor".into(), AgentRole::Supervisor,
    );
    supervisor.factory_session = Some(session.into());
    stores.agent_store.register(&supervisor).unwrap();
    let mut other_epic = Task::new("cas-other".into(), "Other epic".into());
    other_epic.task_type = TaskType::Epic;
    stores.task_store.add(&other_epic).unwrap();
    for (label, trigger_type, trigger_at, event, filter, rem_session, target, task_id) in [
        ("unscoped ci_completed", cas_store::ReminderTriggerType::Event, None, Some("ci_completed"),
         Some(release_filter.clone()), Some(session), supervisor.id.as_str(), None),
        ("other epic ci_completed", cas_store::ReminderTriggerType::Event, None, Some("ci_completed"),
         Some(release_filter.clone()), Some(session), supervisor.id.as_str(), Some(other_epic.id.as_str())),
        ("other session ci_completed", cas_store::ReminderTriggerType::Event, None, Some("ci_completed"),
         Some(release_filter.clone()), Some("other-session"), supervisor.id.as_str(), Some(epic.id.as_str())),
        ("worker target ci_completed", cas_store::ReminderTriggerType::Event, None, Some("ci_completed"),
         Some(release_filter.clone()), Some(session), worker.id.as_str(), Some(epic.id.as_str())),
        ("task_completed event", cas_store::ReminderTriggerType::Event, None, Some("task_completed"),
         Some(serde_json::json!({"task_id": epic.id})), Some(session), supervisor.id.as_str(), Some(epic.id.as_str())),
        ("branch_contained_in event", cas_store::ReminderTriggerType::Event, None, Some("branch_contained_in"),
         Some(serde_json::json!({"commit": release_sha, "target_branch": "main"})), Some(session), supervisor.id.as_str(), Some(epic.id.as_str())),
        ("delivery_wake ci_completed", cas_store::ReminderTriggerType::Event, None, Some("ci_completed"),
         Some(serde_json::json!({"sha": release_sha, "delivery_wake": true})), Some(session), supervisor.id.as_str(), Some(epic.id.as_str())),
        ("invalid ci_completed filter", cas_store::ReminderTriggerType::Event, None, Some("ci_completed"),
         Some(serde_json::json!({})), Some(session), supervisor.id.as_str(), Some(epic.id.as_str())),
        ("timed outside stall window", cas_store::ReminderTriggerType::Time, Some(now + chrono::Duration::hours(2)), None,
         None, Some(session), supervisor.id.as_str(), Some(epic.id.as_str())),
    ] {
        let id = reminders.create_with_scope(
            &supervisor.id, Some(target), label, trigger_type, trigger_at, event,
            filter.as_ref(), 604_800, rem_session, Some(session), true, task_id,
        ).unwrap();
        assert_eq!(refresh(&mut app), assemble, "negative control: {label}");
        reminders.cancel(id, &supervisor.id).unwrap();
    }

    // Registered supervisor ID target with 0 workers and an unrelated ready
    // backlog task stays quiet (no AssembleGatePipeline or IdleFactoryReadyWork).
    stores.agent_store.unregister(&worker.id).unwrap();
    stores.task_store.add(&Task::new("cas-unrelated-backlog".into(), "Backlog".into())).unwrap();
    let by_id = reminders.create_with_scope(
        &supervisor.id, Some(&supervisor.id), "v9.99.1 Release",
        cas_store::ReminderTriggerType::Event, None, Some("ci_completed"),
        Some(&release_filter), 604_800, Some(session), Some(session), true, Some(&epic.id),
    ).unwrap();
    assert!(refresh(&mut app).is_empty(), "supervisor-id release watch stays quiet without idle fallback");
    reminders.cancel(by_id, &supervisor.id).unwrap();
    assert_eq!(refresh(&mut app), assemble, "cancelled release watch restores assembly wake");

    use crate::ui::factory::app::delivery_evidence::tests::git;
    let repo = project.path();
    git(repo, &["init", "-b", "main"]);
    git(repo, &["config", "user.name", "Fixture"]);
    git(repo, &["config", "user.email", "fixture@example.test"]);
    // Stage executable bits explicitly, independent of the host filesystem.
    git(repo, &["config", "core.filemode", "false"]);
    let stage = |name: &str, bytes: &[u8]| {
        std::fs::write(repo.join(name), bytes).unwrap();
        git(repo, &["add", name]);
    };
    let commit = |label: &str, at: chrono::DateTime<chrono::Utc>| {
        let output = crate::bounded_process::Command::new("git")
            .current_dir(repo).env("GIT_COMMITTER_DATE", at.to_rfc3339())
            .args(["commit", "-m", label]).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        git(repo, &["rev-parse", "HEAD"])
    };
    let before = |minutes| shipped - chrono::Duration::minutes(minutes);
    stage("asset.bin", b"old\0asset");
    stage("obsolete.bin", b"obsolete\0asset");
    stage("run.sh", b"echo old\n");
    commit("base", before(75));
    stage("unrelated", b"unrelated");
    let checkout = commit("unrelated", before(65));
    git(repo, &["rm", "unrelated"]);
    stage("dependency", b"dependency");
    let skipped = commit("dependency", before(50));
    git(repo, &["switch", "-c", "batch"]);
    stage("asset.bin", b"delivered\0asset");
    git(repo, &["rm", "obsolete.bin"]);
    stage("run.sh", b"echo delivered\n");
    git(repo, &["update-index", "--chmod=+x", "run.sh"]);
    let reviewed = commit("feature", before(45));
    stage("companion", b"companion");
    let tip = commit("companion", before(44));
    git(repo, &["switch", "-c", "epic", &skipped]);
    git(repo, &["merge", "--squash", "batch"]);
    let squash = commit("squash", before(42));
    git(repo, &["switch", "main"]);
    git(repo, &["merge", "--no-ff", "--no-commit", "epic"]);
    commit("release", before(12));
    assert_eq!(git(repo, &["rev-parse", "HEAD^2"]), squash);
    stage("asset.bin", b"evolved\0asset");
    stage("run.sh", b"echo delivered\necho later\n");
    let first = commit("evolve", before(10));
    git(repo, &["tag", "-a", "v5.10.0", "-m", "v5.10.0"]);

    // Each alternate tag loses exactly one property of the delivered batch.
    git(repo, &["switch", "--detach"]);
    let damaged = |tag: &str| {
        let sha = commit("edit", before(8));
        git(repo, &["tag", tag]);
        git(repo, &["switch", "--detach", &first]);
        sha
    };
    git(repo, &["rm", "companion"]);
    let dropped = damaged("v5.10.1");
    git(repo, &["rm", "asset.bin"]);
    let missing = damaged("v5.10.2");
    stage("obsolete.bin", b"new\0bytes");
    let recreated = damaged("v5.10.3");
    git(repo, &["update-index", "--chmod=-x", "run.sh"]);
    let mode = damaged("v5.10.4");
    stage("asset.bin", b"old\0asset");
    let restored = damaged("v5.10.5");
    let link = git(repo, &["rev-parse", "HEAD:companion"]);
    git(repo, &["rm", "asset.bin"]);
    git(repo, &["update-index", "--add", "--cacheinfo", "120000", &link, "asset.bin"]);
    let replaced = damaged("v5.10.6");
    git(repo, &["switch", "main"]);
    stage("later", b"later");
    let later = commit("later", now - chrono::Duration::hours(1));
    git(repo, &["tag", "v5.11.0"]);
    reparked.deliverables.factory_branch_anchor = Some(skipped.clone());
    stores.task_store.update(&reparked).unwrap();
    child.deliverables.factory_branch_anchor = Some(reviewed.clone());
    child.deliverables.integration_batch = Some(cas_types::IntegrationBatchEvidence {
        branch: "batch".into(), base: skipped.clone(), tip, delivered_head: reviewed.clone(),
        supervisor_id: supervisor.id.clone(), recorded_at: before(43),
    });
    stores.task_store.update(&child).unwrap();

    // The Dec 20 epic included an evidence-only spike predating the
    // structured outcome, and an artifact linked after it closed elsewhere.
    let target = cas_types::WorkTarget { repo_selector: "fixture".into(), target_branch: "main".into() };
    let mut focused = stores.task_store.get(&epic.id).unwrap();
    focused.deliverables.work_target = Some(target.clone());
    stores.task_store.update(&focused).unwrap();
    let mut spike = Task::new("cas-spike".into(), "Investigation".into());
    spike.task_type = TaskType::Spike;
    spike.labels.push("evidence-only".into());
    spike.deliverables.work_target = Some(target.clone());
    spike.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        branch: "factory/spike".into(), assignee: worker.id.clone(), base_sha: skipped.clone(),
        work_target: target.clone(),
    });
    let target = cas_types::WorkTarget { target_branch: "epic/old".into(), ..target };
    let mut prior = Task::new("cas-prior".into(), "Earlier release".into());
    prior.task_type = TaskType::Epic;
    prior.status = TaskStatus::Cancelled;
    prior.deliverables.work_target = Some(target.clone());
    stores.task_store.add(&prior).unwrap();
    let mut docs = Task::new("cas-docs".into(), "PR body".into());
    docs.task_type = TaskType::Chore;
    docs.deliverables.work_target = Some(target.clone());
    docs.deliverables.pre_close_hook = Some(cas_types::PreCloseHookEvidence {
        repo_selector: target.repo_selector, target_branch: target.target_branch,
        worktree_branch: Some("factory/docs".into()), task_tip: Some(checkout),
    });
    let mut report = Task::new("cas-report".into(), "Evidence only".into());
    report.terminal_outcome = Some(cas_types::TaskTerminalOutcome::EvidenceOnly);
    report.deliverables.factory_branch_anchor = Some(later.clone());
    for task in [&mut spike, &mut docs, &mut report] {
        task.status = TaskStatus::Closed;
        task.closed_at = Some(if task.id == "cas-report" { now } else { before(30) });
        stores.task_store.add(task).unwrap();
        stores.task_store.add_dependency(&Dependency::new(
            task.id.clone(), epic.id.clone(), DependencyType::ParentChild,
        )).unwrap();
    }

    let mut original = Dependency::new(docs.id.clone(), prior.id.clone(), DependencyType::ParentChild);
    original.created_at = before(64);
    stores.task_store.add_dependency(&original).unwrap();

    let db = rusqlite::Connection::open(cas.join("cas.db")).unwrap();
    let release_run = |owner: &str, task: &str, sha: &str, at: chrono::DateTime<chrono::Utc>| {
        let id = reminders.create_with_scope(
            owner, None, "watch", cas_store::ReminderTriggerType::Event, None,
            Some("ci_completed"), Some(&serde_json::json!({"sha": sha, "workflow": "248982239"})),
            604_800, Some(session), Some(session), true, Some(task),
        ).unwrap();
        assert!(reminders.mark_fired(id, Some(&serde_json::json!({
            "event_type": "ci_completed", "data": {"sha": sha, "outcome": "success",
                "runs": [{"name": "Release", "status": "completed", "conclusion": "success",
                          "event": "push", "head_branch": "main", "head_sha": sha}]}
        }))).unwrap());
        db.execute(
            "UPDATE reminders SET created_at=?1, fired_at=?1 WHERE id=?2",
            rusqlite::params![at.to_rfc3339(), id],
        ).unwrap();
    };
    let due = shipped + chrono::Duration::hours(24);
    let schedule = |owner: &str, cross_session: bool| {
        let id = reminders.create_with_scope(
            owner, None, "read counters", cas_store::ReminderTriggerType::Time,
            Some(due), None, None, 259_200, Some(session), Some(owner), cross_session, Some(&epic.id),
        ).unwrap();
        db.execute("UPDATE reminders SET created_at=?1 WHERE id=?2",
            rusqlite::params![(shipped + chrono::Duration::minutes(2)).to_rfc3339(), id],
        ).unwrap();
        id
    };
    let previous = "previous-supervisor";
    let measurement = schedule(previous, true);
    release_run(&supervisor.id, &other_epic.id, &later, now - chrono::Duration::minutes(42));
    assert_eq!(refresh(&mut app), assemble, "another epic's release cannot cover this one");
    release_run(previous, &epic.id, &skipped, shipped - chrono::Duration::minutes(12));
    assert_eq!(refresh(&mut app), assemble, "success without a release tag needs assembly");
    let events = [already_detected];
    let delivers_assembly = |app: &mut crate::ui::factory::app::FactoryApp| {
        let inputs = app.delivery_request(&events).read(Some(&stores));
        !app.revalidate_and_prompt_for_delivery_from(&events, inputs).0.is_empty()
    };
    for (sha, damage) in [
        (dropped, "dropped sibling"), (missing, "deleted modified binary"),
        (recreated, "recreated deleted binary"), (mode, "lost executable bit"),
        (restored, "restored original bytes"), (replaced, "binary replaced by symlink"),
    ] {
        release_run(previous, &epic.id, &sha, shipped);
        assert_eq!(refresh(&mut app), assemble, "refresh: {damage}");
        assert!(delivers_assembly(&mut app), "dispatch: {damage}");
    }
    release_run(previous, &epic.id, &first, shipped);
    assert!(refresh(&mut app).is_empty(), "measurement is the only remaining step");
    app.supervisor_stall_tracker = None;
    assert!(app.detect_supervisor_stall_at(shipped + chrono::Duration::hours(12)).is_none());
    // The director counts the shared child under its original parent.
    assert_eq!(app.unfiltered_director_data.epic_closed_counts[&epic.id], 4);
    assert_eq!(app.unfiltered_director_data.epic_closed_counts[&prior.id], 1);
    assert!(!delivers_assembly(&mut app), "the tag carries the batch, the late report needs no merge");

    docs.deliverables.files_changed.push("src/unknown.rs".into());
    stores.task_store.update(&docs).unwrap();
    assert!(delivers_assembly(&mut app), "a changed file needs proof even on a shared child");
    assert_eq!(refresh(&mut app), assemble);
    docs.deliverables.files_changed.clear();
    stores.task_store.update(&docs).unwrap();
    stores.task_store.remove_dependency(&docs.id, &prior.id).unwrap();
    assert!(delivers_assembly(&mut app), "a hook checkout alone cannot establish non-code work");
    assert_eq!(refresh(&mut app), assemble);
    stores.task_store.add_dependency(&original).unwrap();
    assert!(!delivers_assembly(&mut app));
    assert!(refresh(&mut app).is_empty());

    // Revalidate without refreshing the cache first, in both directions.
    git(repo, &["tag", "-d", "v5.10.0"]);
    assert!(delivers_assembly(&mut app), "a removed tag invalidates cached success");
    git(repo, &["tag", "v5.10.0", &first]);
    child.deliverables.integration_batch.as_mut().unwrap().delivered_head = skipped.clone();
    stores.task_store.update(&child).unwrap();
    assert!(delivers_assembly(&mut app), "a stale batch cannot cover the reviewed head");
    assert_eq!(refresh(&mut app), assemble);
    child.deliverables.integration_batch.as_mut().unwrap().delivered_head = reviewed.clone();
    stores.task_store.update(&child).unwrap();
    assert!(!delivers_assembly(&mut app), "restored proof retracts a queued assembly wake");
    assert!(refresh(&mut app).is_empty());

    assert!(reminders.list_all_pending().unwrap().iter()
        .any(|row| row.id == measurement && row.trigger_at == Some(due)));
    reminders.cancel(measurement, previous).unwrap();
    for (owner, cross_session) in [(previous, false), (supervisor.id.as_str(), true)] {
        let id = schedule(owner, cross_session);
        assert!(refresh(&mut app).is_empty(), "measurement by {owner}, cross_session={cross_session}");
        reminders.cancel(id, owner).unwrap();
    }
    let measurement = schedule(&supervisor.id, false);
    assert!(refresh(&mut app).is_empty());

    stores.agent_store.register(&worker).unwrap();
    reparked.status = TaskStatus::AwaitingMerge;
    stores.task_store.update(&reparked).unwrap();
    assert_eq!(refresh(&mut app), merge, "a ready merge still wakes during measurement");
    // Reopening retired the anchor, so the second close records it again.
    let mut reparked = stores.task_store.get(&parked.id).unwrap();
    reparked.deliverables.factory_branch_anchor = Some(skipped.clone());
    reparked.status = TaskStatus::Closed;
    reparked.closed_at = Some(shipped - chrono::Duration::minutes(5));
    stores.task_store.update(&reparked).unwrap();
    assert_eq!(refresh(&mut app), assemble, "a late CI observation cannot cover a newer delivery");
    reparked.closed_at = Some(shipped - chrono::Duration::minutes(28));
    stores.task_store.update(&reparked).unwrap();
    assert!(refresh(&mut app).is_empty());
    reparked.deliverables.delivery_cycle += 1;
    reparked.deliverables.historical_factory_branch_anchors.push(skipped);
    reparked.deliverables.factory_branch_anchor = None;
    reparked.deliverables.merge_commit = Some(first);
    stores.task_store.update(&reparked).unwrap();
    assert!(delivers_assembly(&mut app), "retired evidence cannot prove a missing delivery");
    assert_eq!(refresh(&mut app), assemble);
    reparked.deliverables.factory_branch_anchor = Some(later);
    stores.task_store.update(&reparked).unwrap();
    assert!(delivers_assembly(&mut app), "newer main cannot prove membership at send");
    assert_eq!(refresh(&mut app), assemble, "the tagged tree lacks the new reviewed delivery");
    assert!(reminders.list_all_pending().unwrap().iter()
        .any(|row| row.id == measurement && row.trigger_at == Some(due)));
}

/// cas-bff7: Dec 4 a supervisor with no workers, no work of its own and
/// only a ready backlog was told it had stalled every ten minutes while it
/// waited on the operator's answer and stop. Ready work still wakes a
/// supervisor alone in its factory (cas-47d4), but not while the operator
/// holds the next move.
#[test]
fn idle_factory_wake_waits_for_the_operator_cas_bff7() {
    use cas_store::TaskStore;
    use crate::ui::factory::director::{DirectorStores, SupervisorActionableState, SupervisorStallTracker};

    let mut env = TestEnvGuard::temp_home();
    let session = "dec4-idle";
    env.set("CAS_FACTORY_SESSION", session);
    let project = tempfile::tempdir().unwrap();
    let cas = crate::store::init_cas_dir(project.path()).unwrap();
    let stores = DirectorStores::open(&cas).unwrap();
    let last_call = chrono::Utc::now() - chrono::Duration::minutes(30);
    let mut metadata =
        crate::ui::factory::session::create_metadata(session, 1, "supervisor", &[], None, None, None);
    metadata.last_supervisor_mcp_call_at = Some(last_call);
    metadata.supervisor_stall = SupervisorStallTracker {
        actionable_idle_secs: 600,
        last_supervisor_activity_at: Some(last_call),
        ..Default::default()
    };
    let path = crate::ui::factory::session::metadata_path(session);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, serde_json::to_string(&metadata).unwrap()).unwrap();
    stores.task_store.add(&Task::new("cas-backlog".into(), "Ready backlog".into())).unwrap();

    let mut app = crate::ui::factory::app::FactoryApp::for_test();
    app.cas_dir = cas.clone();
    app.factory_session = Some(session.into());
    app.supervisor_name = "supervisor".into();
    app.supervisor_stall_after_secs = 600;
    app.director_data.git_loaded = true;
    app.last_git_refresh = std::time::Instant::now();
    let stalls = |app: &mut crate::ui::factory::app::FactoryApp| {
        app.last_db_fingerprint = None;
        app.supervisor_stall_tracker = None;
        let load = app.director_refresh_request().read(Some(&stores));
        app.apply_director_refresh(load).unwrap().into_iter().filter_map(|event| match event {
            DirectorEvent::SupervisorStalled { next_step, .. } => Some(next_step),
            _ => None,
        }).collect::<Vec<_>>()
    };

    // The operator's stop, recorded as standby.
    crate::factory_standby::enter(&cas, &crate::factory_standby::Standby {
        session: session.into(), since: chrono::Utc::now(), handoff: None, workers: Vec::new(),
    }).unwrap();
    assert!(stalls(&mut app).is_empty());
    crate::factory_standby::clear(&cas, session).unwrap();

    // The question to the operator, still open.
    let queue = crate::store::open_prompt_queue_store(&cas).unwrap();
    let ask = queue.record_operator_turn(&cas_store::OperatorTurn {
        source: "supervisor", target: "operator", prompt: r#"{"kind":"ask","message":"Staff the backlog?"}"#,
        factory_session: Some(session),
        metadata: cas_store::OperatorTurnMetadata {
            kind: Some("ask"), origin: Some(&cas_store::QueueOrigin::Daemon), ..Default::default()
        },
    }).unwrap().id();
    assert!(stalls(&mut app).is_empty());

    // Answered, with neither left, the same factory wakes.
    answer_ask(&cas, session, ask, "Staff it");
    assert_eq!(stalls(&mut app), vec![SupervisorActionableState::IdleFactoryReadyWork { tasks: vec!["cas-backlog".into()], crown_holder: None }]);

    let mut supervisor = cas_types::Agent::new_with_role(
        "local-supervisor".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
    );
    supervisor.factory_session = Some(session.into());
    cas_store::AgentStore::register(&stores.agent_store, &supervisor).unwrap();
    let now = chrono::Utc::now();
    let mut holder = crate::cloud::crown::Holder {
        agent_id: "remote-supervisor".into(), name: "remote".into(), machine: "other-machine".into(),
        renewed_at: now, expires_at: now + chrono::Duration::minutes(10), epoch: 1, renewal_count: 1,
    };
    crate::cloud::crown::record(&cas, "fixture", &holder, now).unwrap();
    // cas-2f10: Dec 16 a non-crown peer sat at 0 workers for 149 minutes
    // beside 20 ready tasks with no wake. It now wakes, sent to the holder.
    let crowned = stalls(&mut app);
    assert_eq!(crowned, vec![SupervisorActionableState::IdleFactoryReadyWork {
        tasks: vec!["cas-backlog".into()], crown_holder: Some("remote@other-machine".into()),
    }]);
    assert!(crowned[0].next_step_text().contains("remote@other-machine holds the project crown"));
    // The operator's standby still holds it.
    crate::factory_standby::enter(&cas, &crate::factory_standby::Standby {
        session: session.into(), since: chrono::Utc::now(), handoff: None, workers: Vec::new(),
    }).unwrap();
    assert!(stalls(&mut app).is_empty());
    crate::factory_standby::clear(&cas, session).unwrap();
    holder.expires_at = now - chrono::Duration::seconds(1);
    crate::cloud::crown::record(&cas, "fixture", &holder, now).unwrap();
    assert_eq!(stalls(&mut app), vec![SupervisorActionableState::IdleFactoryReadyWork { tasks: vec!["cas-backlog".into()], crown_holder: None }]);

    let lane = "epic/retired-train";
    let mut retired = Task::new("cas-retired".into(), "Retired release train".into());
    retired.task_type = TaskType::Epic;
    retired.status = TaskStatus::Cancelled;
    retired.branch = Some(lane.into());
    stores.task_store.add(&retired).unwrap();
    let mut backlog = stores.task_store.get("cas-backlog").unwrap();
    backlog.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:fixture".into(), target_branch: lane.into(),
    });
    stores.task_store.update(&backlog).unwrap();
    assert!(stalls(&mut app).is_empty());
    stores.task_store.add(&Task::new("cas-live".into(), "Ready on the default branch".into())).unwrap();
    assert_eq!(stalls(&mut app), vec![SupervisorActionableState::IdleFactoryReadyWork { tasks: vec!["cas-live".into()], crown_holder: None }]);

    // cas-979c: a wake the relay would drop (a full machine, a held
    // project) fails delivery revalidation, so it keeps no key.
    let event = DirectorEvent::SupervisorStalled {
        next_step: SupervisorActionableState::IdleFactoryReadyWork { tasks: vec!["cas-live".into()], crown_holder: None },
        occurrence: chrono::Utc::now().to_rfc3339(), actionable_idle_secs: 600,
        operator_page_episode: None,
    };
    let mut progress = crate::ui::factory::app::stall_session_progress_named(&cas, session, None);
    assert!(app.supervisor_stall_event_is_current(
        &event, &app.unfiltered_director_data, &Default::default(), &progress,
    ));
    progress.idle_wake_blocked = true;
    assert!(!app.supervisor_stall_event_is_current(
        &event, &app.unfiltered_director_data, &Default::default(), &progress,
    ));

    // cas-2f10: delivery re-checks the crown holder the wake names, whatever
    // the ready list did meanwhile. A crown acquired, changed or released
    // since detection drops the wake for a fresh one.
    let wake = |tasks: &[&str], holder: Option<&str>| DirectorEvent::SupervisorStalled {
        next_step: SupervisorActionableState::IdleFactoryReadyWork {
            tasks: tasks.iter().map(|id| id.to_string()).collect(),
            crown_holder: holder.map(str::to_string),
        },
        occurrence: chrono::Utc::now().to_rfc3339(), actionable_idle_secs: 600,
        operator_page_episode: None,
    };
    let current = |app: &crate::ui::factory::app::FactoryApp, event: &DirectorEvent| {
        let progress = crate::ui::factory::app::stall_session_progress_named(&cas, session, None);
        app.supervisor_stall_event_is_current(event, &app.unfiltered_director_data, &Default::default(), &progress)
    };
    holder.expires_at = now + chrono::Duration::minutes(10);
    crate::cloud::crown::record(&cas, "fixture", &holder, now).unwrap();
    assert!(!current(&app, &wake(&["cas-live"], None)), "a crown acquired since detection");
    assert!(current(&app, &wake(&["cas-gone"], Some("remote@other-machine"))), "ready-list churn");
    assert!(!current(&app, &wake(&["cas-live"], Some("former@machine"))), "a crown that changed hands");
    holder.expires_at = now - chrono::Duration::seconds(1);
    crate::cloud::crown::record(&cas, "fixture", &holder, now).unwrap();
    assert!(!current(&app, &wake(&["cas-live"], Some("remote@other-machine"))), "a released crown");
    assert!(current(&app, &wake(&["cas-live"], None)));

    // Dec 21 (cas-ba78): the 1:23 AM page was answered at 1:24 AM ET.
    // At 3:24 AM the same 136 tasks still waited, with no new wake to answer.
    use crate::ui::factory::daemon::runtime::lifecycle::worker_attention_tests::deliver_stall;
    let page = chrono::DateTime::parse_from_rfc3339("2026-12-21T01:23:00-05:00").unwrap().to_utc();
    let at = |minutes| page + chrono::Duration::minutes(minutes);
    app.unfiltered_director_data.ready_tasks = (0..136)
        .map(|i| task_summary(&format!("cas-{i}"), "Ready", None, None))
        .collect();
    app.supervisor_stall_tracker = None;
    app.session_progress.progress = Some((Some(at(-120)), Default::default()));
    let pages = || queue.peek_all(20).unwrap().into_iter()
        .filter(|row| row.target == "operator" && row.source == "supervisor-idle-watchdog")
        .count();
    assert!(app.detect_supervisor_stall_at(at(-120)).is_none());
    deliver_stall(&cas, &app.detect_supervisor_stall_at(at(-110)).unwrap());
    assert_eq!(pages(), 0);
    deliver_stall(&cas, &app.detect_supervisor_stall_at(page).unwrap());
    assert_eq!(pages(), 1, "an unanswered wake still escalates after two hours");

    app.session_progress.progress = Some((Some(at(1)), Default::default()));
    for minute in [1, 11, 121, 131] {
        assert!(app.detect_supervisor_stall_at(at(minute)).is_none(), "repeat at +{minute}m");
    }
    app.unfiltered_director_data.ready_tasks.push(task_summary("cas-new", "New", None, None));
    deliver_stall(&cas, &app.detect_supervisor_stall_at(at(132)).unwrap());
    assert_eq!(pages(), 2, "new work still reaches the operator during prolonged silence");
}
