//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops/merge_state_gate_tests/park.rs` that need the `cas` application.

use cas_types::{Task, TaskStatus, TaskType};
use rmcp::handler::server::wrapper::Parameters;
use tempfile::TempDir;

use crate::mcp::CasCore;
use crate::mcp::tools::core::task::lifecycle::close_ops::commit_receipt_gate::{
    CloseNoteTracker, append_close_decision_note,
};
use crate::mcp::tools::core::task::lifecycle::close_ops::merge_state_gate_tests::park::close_relay_fixture_cas_3a82;
use crate::mcp::tools::core::task::lifecycle::close_ops::merge_state_gate_tests::{
    commit_local, git, git_command, rev_parse_local,
};
use crate::mcp::tools::core::task::lifecycle::close_ops::{ParkSource, persist_close_flags};
use crate::test_env_guard::TestEnvGuard;

#[test]
fn parked_anchor_advance_replaces_completion_wakes_cas_f16b() {
    use cas_store::{PromptQueueStore, ReminderStatus, ReminderTriggerType, TaskStore};
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "relay-fixture-session");
    let dir = TempDir::new().unwrap();
    let repo = dir.path();
    std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
    std::fs::write(repo.join(".github/workflows/ci.yml"), "name: CI\non: push\n").unwrap();
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["commit", "--allow-empty", "-qm", "base"]);
    let root = repo.join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id = \"fixture\"\n").unwrap();
    let (core, tasks, _, mut task) = close_relay_fixture_cas_3a82(&root);
    let branch = crate::factory_isolation::worker_task_branch("relay-worker", &task.id);
    git(repo, &["checkout", "-qb", &branch]);
    let first = commit_local(repo, "delivery.rs", "first delivery");
    let origin = dir.path().join("origin.git");
    git(repo, &["init", "--bare", "-q", origin.to_str().unwrap()]);
    git(repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(repo, &["push", "-q", "origin", "main", &branch]);
    task.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:fixture".into(), target_branch: "main".into(),
    });
    tasks.update(&task).unwrap();
    task = tasks.get(&task.id).unwrap();
    core.park_task_awaiting_merge(&tasks, &task, &task, &task, "MERGE REQUIRED", "delivery ready",
        Some(first.clone()), false, Some(branch.clone()), None, ParkSource::Delivery).unwrap();
    let parked = tasks.get(&task.id).unwrap();
    assert_eq!(parked.deliverables.published_delivery.as_ref().unwrap().commit, first);
    let reminders = crate::store::open_reminder_store(&root).unwrap();
    assert_eq!(reminders.list_all_pending().unwrap().len(), 2);
    let manual = reminders.create_with_scope("relay-supervisor-id", None, "manual old-SHA watch",
        ReminderTriggerType::Event, None, Some("ci_completed"),
        Some(&serde_json::json!({"sha": first, "workflow":"Release"})), 0,
        Some("relay-fixture-session"), None, true, Some(&task.id)).unwrap();
    let next = commit_local(repo, "correction.rs", &format!("fix({}): review correction", task.id));
    core.advance_awaiting_merge_anchor(&tasks, &parked, repo, "main", Some(&next)).unwrap();
    assert_eq!(tasks.get(&task.id).unwrap().deliverables.factory_branch_anchor.as_deref(), Some(first.as_str()));
    git(repo, &["push", "-q", "origin", &branch]);
    core.advance_awaiting_merge_anchor(&tasks, &parked, repo, "main", Some(&next)).unwrap();
    let advanced = tasks.get(&task.id).unwrap();
    assert_eq!(advanced.deliverables.factory_branch_anchor.as_deref(), Some(next.as_str()));
    assert_eq!(advanced.deliverables.published_delivery.as_ref().unwrap().commit, next);
    let history = reminders.list_for_task(&task.id).unwrap();
    let automatic: Vec<_> = history.iter().filter(|row| row.trigger_filter.as_ref()
        .is_some_and(|filter| filter["delivery_wake"] == true)).collect();
    assert_eq!(automatic.iter().filter(|row| row.status == ReminderStatus::Pending
        && row.trigger_filter.as_ref().and_then(|filter| filter.get("sha").or_else(|| filter.get("commit")))
            == Some(&serde_json::Value::String(next.clone()))).count(), 2);
    assert_eq!(automatic.iter().filter(|row| row.status == ReminderStatus::Cancelled).count(), 2);
    assert_eq!(history.iter().find(|row| row.id == manual).unwrap().status, ReminderStatus::Pending);
    core.advance_awaiting_merge_anchor(&tasks, &advanced, repo, "main", Some(&next)).unwrap();
    assert_eq!(reminders.list_for_task(&task.id).unwrap().len(), history.len());
    crate::mcp::host::task_tests::sweep_progress(&root, "relay-fixture-session", chrono::Utc::now());
    let prompts = cas_store::SqlitePromptQueueStore::open(&root).unwrap().peek_all(20).unwrap();
    assert!(prompts.iter().all(|row| !row.source.starts_with(&format!("lifecycle-wake:{}:", crate::factory_delivery_wake::MISSING_WAKE))));
    // A failed eligibility fetch cannot advance even when a cached ref names the continuation.
    let unknown = commit_local(repo, "unknown.rs", &format!("fix({}): unknown publication", task.id));
    git(repo, &["update-ref", &format!("refs/remotes/origin/{branch}"), &unknown]);
    git(repo, &["remote", "set-url", "origin", repo.join("missing-origin.git").to_str().unwrap()]);
    core.advance_awaiting_merge_anchor(&tasks, &advanced, repo, "main", Some(&unknown)).unwrap();
    let mut local = tasks.get(&task.id).unwrap();
    assert_eq!(local.deliverables.factory_branch_anchor.as_deref(), Some(next.as_str()));
    assert_eq!(local.deliverables.published_delivery.as_ref().unwrap().commit, next);
    local.delivery_mode = cas_types::DeliveryMode::LocalMerge;
    tasks.update(&local).unwrap();
    let local = tasks.get(&task.id).unwrap();
    let local_tip = commit_local(repo, "local.rs", &format!("fix({}): local-only continuation", task.id));
    core.advance_awaiting_merge_anchor(&tasks, &local, repo, "main", Some(&local_tip)).unwrap();
    let local = tasks.get(&task.id).unwrap();
    assert_eq!(local.deliverables.factory_branch_anchor.as_deref(), Some(local_tip.as_str()));
    assert!(local.deliverables.published_delivery.is_none());
}
/// GH #2332: cas-179d, moved with `transfer adopt_branch`, was answered
/// with DELIVERY_WAKE_MISSING on its first park. Its wakes were armed,
/// 0.6 s after the park committed; a watchdog sweep in that window saw an
/// awaiting-merge delivery with no wake yet. A park is observable only
/// once its own arming has had time to finish.
#[test]
fn adopted_park_arms_its_wakes_and_no_sweep_calls_them_missing_gh2332() {
    use cas_store::{AgentStore, PromptQueueStore, ReminderStatus, TaskStore};
    use cas_types::{Agent, AgentRole};
    const SESSION: &str = "relay-fixture-session";
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", SESSION);
    let dir = TempDir::new().unwrap();
    let repo = dir.path();
    std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
    std::fs::write(repo.join(".github/workflows/ci.yml"), "name: CI\non: push\n").unwrap();
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["commit", "--allow-empty", "-qm", "base"]);
    let root = repo.join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    let (core, tasks, _, mut task) = close_relay_fixture_cas_3a82(&root);
    let branch = crate::factory_isolation::worker_task_branch("relay-worker", &task.id);
    git(repo, &["checkout", "-qb", &branch]);
    let first = commit_local(repo, "delivery.rs", "first delivery");
    let origin = dir.path().join("origin.git");
    git(repo, &["init", "--bare", "-q", origin.to_str().unwrap()]);
    git(repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(repo, &["push", "-q", "origin", "main", &branch]);
    task.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:fixture".into(), target_branch: "main".into(),
    });
    tasks.update(&task).unwrap();
    task = tasks.get(&task.id).unwrap();
    core.park_task_awaiting_merge(&tasks, &task, &task, &task, "MERGE REQUIRED", "delivery ready",
        Some(first.clone()), false, Some(branch.clone()), None, ParkSource::Delivery).unwrap();
    // `transfer adopt_branch` hands the parked lane to another worker.
    let mut adopter = Agent::new_with_role("adopter-id".into(), "adopter".into(), AgentRole::Worker);
    adopter.factory_session = Some(SESSION.into());
    crate::store::open_agent_store(&root).unwrap().register(&adopter).unwrap();
    let mut task = tasks.get(&task.id).unwrap();
    task.status = TaskStatus::InProgress;
    task.assignee = Some("adopter".into());
    task.deliverables.record_handoff_branch("factory/relay-worker");
    task.deliverables.parked_branch = Some(branch.clone());
    task.deliverables.mint_or_append(&first);
    tasks.update(&task).unwrap();
    let task = tasks.get(&task.id).unwrap();
    let second = commit_local(repo, "adopted.rs", "adopted correction");
    git(repo, &["push", "-q", "origin", &branch]);
    core.set_agent_id_for_testing("adopter-id".into());
    // The watchdog samples between the park's commit and its arming.
    let hook_root = root.clone();
    crate::mcp::tools::core::task::lifecycle::close_ops::lifecycle_race_hook::after_park(&task.id, move || {
        crate::mcp::host::task_tests::sweep_progress(&hook_root, SESSION, chrono::Utc::now());
    });
    core.park_task_awaiting_merge(&tasks, &task, &task, &task, "MERGE REQUIRED", "delivery ready",
        Some(second.clone()), false, Some(branch.clone()), None, ParkSource::Delivery).unwrap();
    let reminders = crate::store::open_reminder_store(&root).unwrap();
    let armed = reminders.list_for_task(&task.id).unwrap().into_iter().filter(|row| row.status == ReminderStatus::Pending
        && row.trigger_filter.as_ref().and_then(|filter| filter.get("sha").or_else(|| filter.get("commit")))
            == Some(&serde_json::Value::String(second.clone()))).count();
    assert_eq!(armed, 2, "the adopted park arms both wakes for its own SHA");
    let prompts = cas_store::SqlitePromptQueueStore::open(&root).unwrap().peek_all(20).unwrap();
    assert!(prompts.iter().all(|row| !row.source.starts_with(&format!("lifecycle-wake:{}:", crate::factory_delivery_wake::MISSING_WAKE))),
        "a sweep inside the arming window reported a wake that was about to exist: {prompts:?}");
}

#[tokio::test(flavor = "current_thread")]
async fn ct2_p1_park_sends_one_relay_after_upkeep_notes() {
    use cas_store::{PromptQueueStore, SupervisorQueueStore, TaskStore};

    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_SESSION", "relay-fixture-session");
    for final_append in [false, true] {
        let dir = TempDir::new().unwrap();
        let repo = dir.path().join("project");
        std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
        std::fs::write(repo.join(".github/workflows/ci.yml"), "name: CI\non: push\n").unwrap();
        let root = repo.join(".cas");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("config.toml"), "[project]\ncanonical_id = \"fixture\"\n").unwrap();
        let (core, tasks, queue, mut task) = close_relay_fixture_cas_3a82(&root);
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "--allow-empty", "-qm", "base"]);
        let origin = dir.path().join("origin.git");
        git(dir.path(), &["init", "--bare", "-q", origin.to_str().unwrap()]);
        git(&repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["checkout", "-qb", "factory/relay-worker-cas-3a82"]);
        git(&repo, &["commit", "--allow-empty", "-qm", "delivery"]);
        git(&repo, &["push", "-q", "origin", "factory/relay-worker-cas-3a82"]);
        if final_append {
            // A rejected follow-up leaves cached origin and the prior push intact.
            // Neither establishes publication of the new task tip.
            use std::os::unix::fs::PermissionsExt;
            let hook = origin.join("hooks/pre-receive");
            std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
            git(&repo, &["commit", "--allow-empty", "-qm", "follow-up"]);
            assert!(!git_command(&repo, &["push", "origin", "factory/relay-worker-cas-3a82"])
                .output().unwrap().status.success());
            std::fs::remove_file(&hook).unwrap();
        }
        let tip = String::from_utf8(git_command(&repo, &["rev-parse", "HEAD"]).output().unwrap().stdout).unwrap().trim().to_string();
        env.set_current_dir(&repo);
        task.deliverables.work_target = Some(cas_types::WorkTarget {
            repo_selector: "project:fixture".into(), target_branch: "main".into(),
        });
        tasks.update(&task).unwrap();
        task = tasks.get(&task.id).unwrap();
        // Deterministically interleave the writes a long close can encounter:
        // its upkeep audits, a receipt imported by another store connection,
        // and another append after the last upkeep audit but before parking.
        let receipts = cas_store::SqliteTaskStore::open(&root).unwrap();
        let mut upkeep = CloseNoteTracker::new(&tasks, &task);
        upkeep.record(&mut task, "UPKEEP: registry checked");
        receipts.append_trusted_note(&task.id, "Receipt imported during close").unwrap();
        upkeep.record(&mut task, "UPKEEP: documentation checked");
        assert!(tasks.get(&task.id).unwrap().notes.contains("UPKEEP: documentation checked"),
            "an intervening receipt note must not prevent close's own upkeep audit");
        if final_append {
            receipts.append_trusted_note(&task.id, "Final receipt imported before park").unwrap();
        } else {
            // A close-owned idempotent flag projection can move only the
            // store clock. The visible InProgress task remains unchanged.
            persist_close_flags(&tasks, &task, |current| current.pending_verification = false).unwrap();
            let expected = serde_json::to_value(&task).unwrap();
            let current = serde_json::to_value(tasks.get(&task.id).unwrap()).unwrap();
            let changed: Vec<_> = expected.as_object().unwrap().iter()
                .filter_map(|(field, value)| (current.get(field) != Some(value)).then_some(field.as_str()))
                .collect();
            assert_eq!(changed, vec!["updated_at"], "audit the actual snapshot difference");
        }
        // Anchor advancement is an unpersisted close-owned change. It must
        // be written against the original snapshot, not mistaken for a
        // conflicting change made by another actor.
        let mut parking = task.clone();
        parking.deliverables.factory_branch_anchor = Some(tip.clone());
        parking.notes.push_str("\n\nDelivery anchor advanced during close");
        core.park_task_awaiting_merge(
            &tasks, &parking, &task, &task, "MERGE REQUIRED", "delivery is ready for merge",
            Some(tip.clone()), false, Some("factory/relay-worker-cas-3a82".into()),
            Some("PASS delivery-tip: relay fixture"), ParkSource::Delivery,
        ).unwrap();
        let parked = tasks.get(&task.id).unwrap();
        if final_append {
            assert!(parked.deliverables.published_delivery.is_none(),
                "the remote rejected this tip, despite an older cached origin ref");
            // Resume the peer-merge portion with the rejected follow-up now published.
            git(&repo, &["push", "-q", "origin", "factory/relay-worker-cas-3a82"]);
        } else {
            let publication = parked.deliverables.published_delivery.as_ref()
                .expect("a real origin observation survives task-store serialization");
            assert_eq!(publication.branch, "factory/relay-worker-cas-3a82");
            assert_eq!(publication.commit, tip);
            assert_eq!(publication.work_target, parked.deliverables.work_target);
            assert_eq!(publication.delivery_cycle, parked.deliverables.delivery_cycle);
        }
        let watches = crate::store::open_reminder_store(&root).unwrap().list_all_pending().unwrap();
        assert_eq!(watches.len(), 2);
        for watch in &watches {
            assert_eq!(watch.owner_id, "relay-supervisor-id");
            assert_eq!(watch.target_id, "relay-supervisor-id");
            assert_eq!(watch.task_id.as_deref(), Some(task.id.as_str()));
            assert!(watch.cross_session);
        }
        assert!(watches.iter().any(|watch| watch.trigger_event.as_deref() == Some("ci_completed")
            && watch.trigger_filter.as_ref().unwrap()["sha"] == tip
            && watch.trigger_filter.as_ref().unwrap()["workflow"] == "CI"));
        assert!(watches.iter().any(|watch| watch.trigger_event.as_deref() == Some("branch_contained_in")
            && watch.trigger_filter.as_ref().unwrap()["commit"] == tip
            && watch.trigger_filter.as_ref().unwrap()["target_branch"] == "main"));
        assert_eq!(parked.status, TaskStatus::AwaitingMerge);
        for note in ["UPKEEP: registry checked", "Receipt imported during close",
            "UPKEEP: documentation checked", "Final receipt imported before park",
            "Delivery anchor advanced during close"]
        {
            assert_eq!(parked.notes.matches(note).count(),
                usize::from(final_append || note != "Final receipt imported before park"),
                "park must retain each intervening audit exactly once: {note}");
        }
        assert_eq!(
            parked.deliverables.parked_close_reason.as_deref(),
            Some("PASS delivery-tip: relay fixture"),
            "cas-eda0: the park keeps the worker's close reason for Cassy's own close"
        );
        let relays = queue.peek("relay-supervisor-id", 10).unwrap();
        assert_eq!(relays.len(), 1, "one park must produce one supervisor relay: {relays:?}");
        let payload: serde_json::Value = serde_json::from_str(&relays[0].payload).unwrap();
        assert_eq!(payload["transition"], "task_awaiting_merge");
        assert_eq!(payload["task_id"], task.id);
        assert_eq!(payload["branch_tip"], tip);
        let prompts = cas_store::SqlitePromptQueueStore::open(&root).unwrap().peek_all(10).unwrap();
        assert_eq!(prompts.len(), 1);
        assert!(prompts[0].prompt.contains("task_awaiting_merge"));

        // A real peer request reuses the park's durable edges. The peer
        // merges in a separate clone and publishes to the shared origin.
        let agents = crate::store::open_agent_store(&root).unwrap();
        let mut peer = cas_types::Agent::new_with_role("peer-id".into(), "relay-peer".into(), cas_types::AgentRole::Supervisor);
        peer.factory_session = Some("peer-session".into());
        agents.register(&peer).unwrap();
        let sender = CasCore::with_daemon(root.clone(), None, None);
        sender.set_agent_id_for_testing("relay-supervisor-id".into());
        #[cfg(feature = "mcp-proxy")]
        let service = crate::mcp::tools::CasService::new(sender, None);
        #[cfg(not(feature = "mcp-proxy"))]
        let service = crate::mcp::tools::CasService::new(sender);
        let request = serde_json::from_value(serde_json::json!({
            "action":"message", "target":"relay-peer", "merge_request":true,
            "task_id":task.id, "summary":"delivery ready", "message":"Merge the recorded delivery.",
        })).unwrap();
        let sent = service.coordination(Parameters(request)).await.unwrap();
        assert_ne!(sent.is_error, Some(true));
        let reminders = crate::store::open_reminder_store(&root).unwrap();
        assert_eq!(reminders.list_for_task(&task.id).unwrap().len(), 2);
        let peer_repo = dir.path().join("peer");
        git(dir.path(), &["clone", "-q", "--branch", "main", origin.to_str().unwrap(), peer_repo.to_str().unwrap()]);
        git(&peer_repo, &["commit", "--allow-empty", "-qm", "main advanced before merge"]);
        git(&peer_repo, &["merge", "--no-ff", "-qm", "peer landing", "origin/factory/relay-worker-cas-3a82"]);
        git(&peer_repo, &["push", "-q", "origin", "main"]);
        let landed = String::from_utf8(git_command(&peer_repo, &["rev-parse", "HEAD"]).output().unwrap().stdout).unwrap().trim().to_string();
        git(&peer_repo, &["commit", "--allow-empty", "-qm", "later target activity"]);
        git(&peer_repo, &["push", "-q", "origin", "main"]);
        let watch = reminders.list_for_task(&task.id).unwrap().into_iter()
            .find(|watch| watch.trigger_event.as_deref() == Some("branch_contained_in")).unwrap();
        let mut ready = crate::mcp::host::task_tests::probe_external_reminder(&repo, &watch);
        assert_eq!(ready.len(), 1);
        let wake = ready.remove(0);
        assert_ne!(wake.compared_sha(), landed);
        assert_eq!(wake.landed_sha(), Some(landed.as_str()));
        let prompts = crate::store::open_prompt_queue_store(&root).unwrap();
        for _ in 0..2 {
            wake.fire(&root, "relay-fixture-session", "relay-supervisor-id", "relay-supervisor");
        }
        let fired = reminders.list_for_task(&task.id).unwrap().into_iter()
            .filter(|row| row.status == cas_store::ReminderStatus::Fired).collect::<Vec<_>>();
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].fired_event.as_ref().unwrap()["data"]["landed_sha"], landed);
        let wakes = prompts.peek_all(20).unwrap().into_iter().filter(|row|
            cas_store::parse_reminder_delivery_id(&row.prompt) == Some(watch.id)).collect::<Vec<_>>();
        assert_eq!(wakes.len(), 1);
        assert_eq!(wakes[0].target, "relay-supervisor");
        assert!(wakes[0].prompt.contains(&landed));

        cas_store::request_changes_for_parked_delivery(
            &root, &task.id, "relay-supervisor-id", "Correct the delivery before parking again",
        ).unwrap();
        let mut stale_close = task.clone();
        append_close_decision_note(&tasks, &mut stale_close, "stale pre-park audit");
        assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::Open);
        let refused = core.park_task_awaiting_merge(
            &tasks, &stale_close, &stale_close, &stale_close, "MERGE REQUIRED", "stale close still running",
            Some(tip.clone()), false, Some("factory/relay-worker-cas-3a82".into()),
            Some("PASS delivery-tip: stale close"), ParkSource::Delivery,
        ).expect_err("GH #1276: a stale close cannot erase the review rejection");
        assert!(refused.to_string().contains("task changed"));
        let reopened = tasks.get(&task.id).unwrap();
        assert_eq!(reopened.status, TaskStatus::Open);
        assert!(reopened.notes.contains("Correct the delivery"));
        assert!(reopened.deliverables.factory_branch_anchor.is_none());
        assert_eq!(queue.peek("relay-supervisor-id", 10).unwrap().len(), 1,
            "a refused park cannot enqueue another relay");
    }
}

#[test]
fn park_with_epic_inherited_target_arms_completion_wakes_cas_f16b() {
    use cas_store::TaskStore;
    let _env = TestEnvGuard::temp_home();
    for (branch, binding, expected) in [
        (Some("epic/inherited"), Some("main"), "epic/inherited"),
        (None, Some("staging"), "staging"),
        (Some("epic/legacy"), None, "epic/legacy"),
    ] {
        let dir = TempDir::new().unwrap();
        let repo = dir.path();
        std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
        std::fs::write(repo.join(".github/workflows/ci.yml"), "name: CI\non: push\n").unwrap();
        git(repo, &["init", "-q", "-b", "main"]);
        git(repo, &["commit", "--allow-empty", "-qm", "delivery"]);
        let tip = rev_parse_local(repo, "HEAD");
        let root = repo.join(".cas");
        std::fs::create_dir_all(&root).unwrap();
        let (core, tasks, _, task) = close_relay_fixture_cas_3a82(&root);
        let mut epic = Task::new("cas-f16b-parent".into(), "Inherited delivery target".into());
        epic.task_type = TaskType::Epic;
        epic.branch = branch.map(str::to_string);
        epic.deliverables.work_target = binding.map(|target| cas_types::WorkTarget {
            repo_selector: "project:fixture".into(), target_branch: target.into(),
        });
        tasks.add(&epic).unwrap();
        tasks.add_dependency(&cas_types::Dependency::new(task.id.clone(), epic.id,
            cas_types::DependencyType::ParentChild)).unwrap();
        assert!(task.deliverables.work_target.is_none() && task.branch.is_none());
        core.park_task_awaiting_merge(&tasks, &task, &task, &task, "MERGE REQUIRED", "delivery ready",
            Some(tip.clone()), false, Some("factory/relay-worker".into()), None, ParkSource::Delivery).unwrap();
        let watches = crate::store::open_reminder_store(&root).unwrap().list_all_pending().unwrap();
        assert_eq!(watches.len(), 2, "{expected}");
        assert!(watches.iter().all(|row| row.owner_id == "relay-supervisor-id" && row.target_id == "relay-supervisor-id"));
        assert!(watches.iter().any(|row| row.trigger_event.as_deref() == Some("branch_contained_in")
            && row.trigger_filter.as_ref().unwrap()["target_branch"] == expected
            && row.trigger_filter.as_ref().unwrap()["commit"] == tip));
    }
}

/// cas-0ba7 (cas-f705, cas-7ba8): a park woke its merge owner at once, but
/// its row reached Cloud only on the daemon's next 60 s tick, so the owner's
/// merge was refused as "Cloud reports in_progress". The park itself must
/// publish its row, in-budget or late, before anyone is woken.
#[tokio::test]
async fn park_publishes_its_row_to_cloud_instead_of_waiting_for_the_tick_cas_0ba7() {
    use cas_store::TaskStore;
    use std::io::Read;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let _env = TestEnvGuard::temp_home();
    let (project, team) = ("park-publish-project", "park-publish-team");
    let push_path = format!("/api/teams/{team}/sync/push");
    let server = MockServer::start().await;
    Mock::given(method("POST")).and(path(push_path.clone()))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "synced": {"tasks": {"inserted": 0, "updated": 1, "skipped": 0}}
        })))
        .mount(&server).await;
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    std::fs::write(root.join("config.toml"), format!("[project]\ncanonical_id = \"{project}\"\n")).unwrap();
    crate::cloud::CloudConfig {
        endpoint: server.uri(), token: Some("test-token".into()),
        team_id: Some(team.into()), team_only: true, ..Default::default()
    }.save_to_cas_dir(root).unwrap();
    let (core, local, _, mut task) = close_relay_fixture_cas_3a82(root);
    task.origin_project = Some(project.into());
    local.update(&task).unwrap();
    let syncing = crate::store::open_task_store(root).unwrap();
    let task = syncing.get(&task.id).unwrap();
    let mut unrelated = Task::new("cas-0ba7-unrelated".into(), "Unrelated queued task".into());
    unrelated.origin_project = Some(project.into());
    syncing.add(&unrelated).unwrap();

    core.park_task_awaiting_merge(
        syncing.as_ref(), &task, &task, &task, "MERGE REQUIRED", "delivery ready",
        Some("delivery-tip".into()), false, Some("factory/relay-worker-cas-0ba7".into()),
        None, ParkSource::Delivery,
    ).unwrap();

    let pushes: Vec<_> = server.received_requests().await.unwrap().into_iter()
        .filter(|request| request.url.path() == push_path).collect();
    assert_eq!(pushes.len(), 1, "the park must publish its own row");
    let mut body = String::new();
    flate2::read::GzDecoder::new(pushes[0].body.as_slice()).read_to_string(&mut body).unwrap();
    let body: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["tasks"].as_array().unwrap().len(), 1, "an unrelated queued task rode along");
    assert_eq!(body["tasks"][0]["id"], task.id);
    assert_eq!(body["tasks"][0]["status"], "awaiting_merge");
    let still_queued: Vec<_> = crate::cloud::SyncQueue::open(root).unwrap()
        .pending_for_team(team, usize::MAX, i32::MAX).unwrap().into_iter()
        .filter(|item| item.entity_type == crate::cloud::EntityType::Task)
        .map(|item| item.entity_id).collect();
    assert_eq!(still_queued, [unrelated.id], "the published row leaves the queue; the other stays");
}
