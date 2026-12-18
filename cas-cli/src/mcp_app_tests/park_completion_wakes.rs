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

#[test]
fn park_ci_green_merge_causes_at_most_three_supervisor_wakes_cas_bf5ff() {
    use cas_factory_runtime::factory::daemon::runtime::{ci_watch, delivery, queue_and_events};
    use cas_factory_runtime::factory::director::{MergeAlertEvidence, Prompt};
    use cas_store::{AgentStore, PromptQueueStore, ReminderStore, TaskStore};
    use std::os::unix::fs::PermissionsExt;

    const SESSION: &str = "relay-fixture-session";

    let setup_case = |case_name: &str, ci_status: &str, ci_conclusion: Option<&str>| {
        let mut env = TestEnvGuard::temp_home();
        env.set("CAS_FACTORY_SESSION", SESSION);
        let dir = TempDir::new().unwrap();
        let repo = dir.path().join("project");
        let origin = dir.path().join("origin.git");
        std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
        std::fs::write(repo.join(".github/workflows/ci.yml"), "name: CI\non: push\n").unwrap();
        git(dir.path(), &["init", "--bare", "-q", origin.to_str().unwrap()]);
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
        git(&repo, &["commit", "--allow-empty", "-qm", "base"]);
        git(&repo, &["push", "-q", "origin", "main"]);
        let root = repo.join(".cas");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("config.toml"), "[project]\ncanonical_id = \"fixture\"\n").unwrap();
        let (core, tasks, _, mut task) = close_relay_fixture_cas_3a82(&root);
        let branch = crate::factory_isolation::worker_task_branch("relay-worker", &task.id);
        git(&repo, &["checkout", "-qb", &branch]);
        let tip = commit_local(&repo, &format!("{case_name}.rs"), &format!("delivery {case_name}"));
        git(&repo, &["push", "-q", "origin", &branch]);
        git(
            &repo,
            &[
                "config",
                &format!("url.{}.insteadOf", origin.display()),
                &format!("https://github.com/acme/{case_name}.git"),
            ],
        );
        git(
            &repo,
            &[
                "remote",
                "set-url",
                "origin",
                &format!("https://github.com/acme/{case_name}.git"),
            ],
        );
        let gh = root.join("gh-fixture");
        std::fs::write(
            &gh,
            format!(
                "#!/bin/sh\nif [ \"$1 $2\" = 'repo view' ]; then printf '%s\\n' '{{\"nameWithOwner\":\"acme/{case_name}\"}}'; else cat \"{}/ci.json\"; fi\n",
                root.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        env.set(cas_runtime::github_repo::GH_BIN_ENV, &gh);
        let check_runs = serde_json::json!({
            "check_runs": [{
                "id": 1001,
                "name": "Fast Validation — suite shard",
                "status": ci_status,
                "conclusion": ci_conclusion,
                "head_sha": tip,
            }]
        });
        std::fs::write(root.join("ci.json"), check_runs.to_string()).unwrap();
        task.deliverables.work_target = Some(cas_types::WorkTarget {
            repo_selector: "project:fixture".into(),
            target_branch: "main".into(),
        });
        tasks.update(&task).unwrap();
        let task = tasks.get(&task.id).unwrap();
        (env, dir, repo, root, core, tasks, task, branch, tip)
    };

    let make_ready_prompt = |task_id: &str, branch: &str, tip: &str, target: &str| Prompt {
        target: target.into(),
        text: format!("READY TO MERGE — CI completed successfully for delivery {tip}."),
        retract_task: Some(task_id.into()),
        retract_worker: None,
        retract_epic: None,
        drop_if_worker_assigned: None,
        merge_ready: true,
        merge_alert: Some(MergeAlertEvidence {
            task_id: task_id.into(),
            factory_branch: branch.into(),
            factory_tip: tip.into(),
            checked_epic_ref: "origin/main".into(),
            epic_sha: "0".repeat(40),
            unmerged_count: 1,
            ref_disagreement: None,
            push_required: false,
        }),
        stall_nudge_task: None,
        durable_retry: true,
    };

    let write_preparing_receipt = |root: &std::path::Path, task_id: &str, pid: u32| {
        let dir = root.join("merge-receipts");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("99999999-0000-0000-0000-000000000000.json");
        std::fs::write(
            &path,
            serde_json::json!({
                "receipt_id": "99999999-0000-0000-0000-000000000000",
                "task_id": task_id,
                "source": "relay-worker",
                "process_id": pid,
                "state": "preparing",
                "mutation_outcome": "IN_PROGRESS"
            })
            .to_string(),
        )
        .unwrap();
        path
    };

    let fire_ci_completed = |root: &std::path::Path, task_id: &str, tip: &str| {
        let reminders = crate::store::open_reminder_store(root).unwrap();
        let records = crate::store::open_supervisor_queue_store(root).unwrap();
        let prompts = crate::store::open_prompt_queue_store(root).unwrap();
        let names = std::collections::HashMap::from([(
            "relay-supervisor-id".to_string(),
            "relay-supervisor".to_string(),
        )]);
        let ci_row = reminders
            .list_for_task(task_id)
            .unwrap()
            .into_iter()
            .find(|r| r.trigger_event.as_deref() == Some("ci_completed") && r.status == cas_store::ReminderStatus::Pending)
            .expect("pending ci_completed reminder");
        let wake = ci_watch::CiWake {
            reminder: ci_row,
            condition: ci_watch::CiCompleted { sha: tip.into(), workflow: Some("CI".into()) },
            runs: vec![ci_watch::CiRun {
                id: 77,
                workflow_id: Some(1),
                name: "CI".into(),
                head_branch: "factory/relay-worker".into(),
                head_sha: tip.into(),
                html_url: "https://github.test/runs/77".into(),
                status: "completed".into(),
                conclusion: Some("success".into()),
                event: "push".into(),
                run_attempt: 1,
                check_suite_id: None,
                created_at: None,
                updated_at: Some(chrono::Utc::now()),
            }],
        };
        queue_and_events::fire_reminder(
            &wake.reminder,
            &reminders,
            &Some(records),
            &Some(prompts),
            SESSION,
            "relay-supervisor",
            &names,
            Some(&queue_and_events::ReminderTriggerContext::ci(&wake)),
            root,
        );
    };

    let emit_merge_outcome = |root: &std::path::Path, task_id: &str, tip: &str| {
        let agents = crate::store::open_agent_store(root).unwrap();
        let sup = agents.get("relay-supervisor-id").unwrap();
        crate::supervisor_notices::enqueue_once(
            root,
            &crate::supervisor_notices::Recipient::agent(&sup),
            "merge_outcome",
            &format!("Task {task_id} merged to main at {tip}."),
            &format!("merge_outcome:{task_id}:{tip}"),
            Some(serde_json::json!({"task_id": task_id, "outcome": "merged"})),
        )
        .unwrap();
    };

    {
        let (_env, _dir, repo, root, core, tasks, task, branch, tip) =
            setup_case("bf5ff-pending-then-green", "in_progress", None);
        core.park_task_awaiting_merge(
            &tasks, &task, &task, &task, "MERGE REQUIRED", "delivery ready",
            Some(tip.clone()), false, Some(branch.clone()), None, ParkSource::Delivery,
        )
        .unwrap();
        let prompts = crate::store::open_prompt_queue_store(&root).unwrap();
        let park_rows = prompts.peek_for_targets(&["relay-supervisor"], Some(SESSION), 20).unwrap();
        assert_eq!(park_rows.len(), 1);
        assert!(park_rows[0].prompt.contains("ci=\"pending\""), "{}", park_rows[0].prompt);
        assert!(park_rows[0].prompt.contains("CI: pending"), "{}", park_rows[0].prompt);

        fire_ci_completed(&root, &task.id, &tip);
        let ready_prompt = make_ready_prompt(&task.id, &branch, &tip, "relay-supervisor");
        let director_id = delivery::enqueue_merge_ready_prompt(&root, SESSION, &ready_prompt).unwrap();
        assert!(director_id.is_some());

        write_preparing_receipt(&root, &task.id, std::process::id());
        assert!(
            delivery::enqueue_merge_ready_prompt(&root, SESSION, &ready_prompt)
                .unwrap()
                .is_none(),
            "director READY TO MERGE must be suppressed while merge receipt is in flight"
        );
        git(&repo, &["checkout", "-q", "main"]);
        git(&repo, &["merge", "--no-ff", "-qm", "land delivery", &branch]);
        git(&repo, &["push", "-q", "origin", "main"]);
        let reminders = crate::store::open_reminder_store(&root).unwrap();
        let watch = reminders
            .list_for_task(&task.id)
            .unwrap()
            .into_iter()
            .find(|r| r.trigger_event.as_deref() == Some("branch_contained_in"))
            .unwrap();
        let wake = crate::mcp::host::task_tests::probe_external_reminder(&repo, &watch).remove(0);
        wake.fire(&root, SESSION, "relay-supervisor-id", "relay-supervisor");

        emit_merge_outcome(&root, &task.id, &tip);
        let wakes = prompts.peek_for_targets(&["relay-supervisor"], Some(SESSION), 20).unwrap();
        assert!(wakes.len() <= 3, "expected <= 3 supervisor wakes, got {}: {wakes:?}", wakes.len());
        assert_eq!(wakes.len(), 3, "park + ci_completed + merge_outcome: {wakes:?}");
        assert!(
            wakes.iter().all(|row| !row.prompt.contains("<cas-director-ready>")),
            "director READY TO MERGE must never produce an extra wake: {wakes:?}"
        );
    }

    {
        let (_env, _dir, _repo, root, core, tasks, task, branch, tip) =
            setup_case("bf5ff-merge-in-flight", "in_progress", None);
        core.park_task_awaiting_merge(
            &tasks, &task, &task, &task, "MERGE REQUIRED", "delivery ready",
            Some(tip.clone()), false, Some(branch.clone()), None, ParkSource::Delivery,
        )
        .unwrap();
        write_preparing_receipt(&root, &task.id, std::process::id());
        fire_ci_completed(&root, &task.id, &tip);
        let ready_prompt = make_ready_prompt(&task.id, &branch, &tip, "relay-supervisor");
        assert!(
            delivery::enqueue_merge_ready_prompt(&root, SESSION, &ready_prompt)
                .unwrap()
                .is_none(),
            "zero READY TO MERGE while merge receipt is in flight"
        );
        emit_merge_outcome(&root, &task.id, &tip);
        let prompts = crate::store::open_prompt_queue_store(&root).unwrap();
        let wakes = prompts.peek_for_targets(&["relay-supervisor"], Some(SESSION), 20).unwrap();
        assert_eq!(wakes.len(), 2, "park + merge_outcome only when merge already in flight: {wakes:?}");
        assert!(
            wakes.iter().all(|row| !row.prompt.contains("ci_completed") && !row.prompt.contains("<cas-director-ready>")),
            "ci_completed must be state-only and READY TO MERGE must not wake: {wakes:?}"
        );
        let all = prompts.peek_all(20).unwrap();
        let ci_row = all
            .iter()
            .find(|row| row.prompt.contains("ci_completed"))
            .expect("ci_completed must still record state-only update");
        assert!(ci_row.prompt.starts_with("<cas-message-quiet/>\n"), "{}", ci_row.prompt);
        let conn = cas_store::shared_db::shared_connection(&root.join("cas.db")).unwrap();
        let db_kind: Option<String> = conn
            .lock()
            .unwrap()
            .query_row("SELECT kind FROM prompt_queue WHERE id=?1", [ci_row.id], |row| row.get(0))
            .unwrap();
        assert!(
            db_kind.as_deref().is_some_and(|k| k == "state" || k.starts_with("state:")),
            "expected state kind, got {db_kind:?}"
        );
    }

    {
        let (_env, _dir, _repo, root, core, tasks, task, branch, tip) =
            setup_case("bf5ff-already-green", "completed", Some("success"));
        core.park_task_awaiting_merge(
            &tasks, &task, &task, &task, "MERGE REQUIRED", "delivery ready",
            Some(tip.clone()), false, Some(branch.clone()), None, ParkSource::Delivery,
        )
        .unwrap();
        let prompts = crate::store::open_prompt_queue_store(&root).unwrap();
        let park_rows = prompts.peek_for_targets(&["relay-supervisor"], Some(SESSION), 20).unwrap();
        assert_eq!(park_rows.len(), 1);
        assert!(park_rows[0].prompt.contains("ci=\"success\""), "{}", park_rows[0].prompt);
        assert!(park_rows[0].prompt.contains("CI: success"), "{}", park_rows[0].prompt);
        let reminders = crate::store::open_reminder_store(&root).unwrap();
        let pending = reminders.list_for_task(&task.id).unwrap();
        assert!(
            pending.iter().all(|row| row.trigger_event.as_deref() != Some("ci_completed")),
            "already-green park must not arm automatic ci_completed reminder: {pending:?}"
        );
        let sup = crate::store::open_agent_store(&root).unwrap().get("relay-supervisor-id").unwrap();
        let parked = tasks.get(&task.id).unwrap();
        assert!(crate::factory_delivery_wake::watched(&root, &parked, &sup).unwrap());
        write_preparing_receipt(&root, &task.id, std::process::id());
        let ready_prompt = make_ready_prompt(&task.id, &branch, &tip, "relay-supervisor");
        assert!(delivery::enqueue_merge_ready_prompt(&root, SESSION, &ready_prompt).unwrap().is_none());
        emit_merge_outcome(&root, &task.id, &tip);
        let wakes = prompts.peek_for_targets(&["relay-supervisor"], Some(SESSION), 20).unwrap();
        assert_eq!(wakes.len(), 2, "park (with CI: success) + merge_outcome: {wakes:?}");
    }

    {
        let (_env, _dir, _repo, root, core, tasks, task, branch, tip) =
            setup_case("bf5ff-dead-pid-neg", "in_progress", None);
        core.park_task_awaiting_merge(
            &tasks, &task, &task, &task, "MERGE REQUIRED", "delivery ready",
            Some(tip.clone()), false, Some(branch.clone()), None, ParkSource::Delivery,
        )
        .unwrap();
        write_preparing_receipt(&root, &task.id, u32::MAX);
        fire_ci_completed(&root, &task.id, &tip);
        let prompts = crate::store::open_prompt_queue_store(&root).unwrap();
        let wakes = prompts.peek_for_targets(&["relay-supervisor"], Some(SESSION), 20).unwrap();
        assert_eq!(
            wakes.len(),
            2,
            "negative control: dead-PID preparing receipt must NOT suppress ci_completed wake: {wakes:?}"
        );
        let ready_prompt = make_ready_prompt(&task.id, &branch, &tip, "relay-supervisor");
        assert!(
            delivery::enqueue_merge_ready_prompt(&root, SESSION, &ready_prompt)
                .unwrap()
                .is_some(),
            "negative control: dead-PID preparing receipt must NOT suppress enqueue_merge_ready_prompt"
        );
    }

    {
        let (_env, _dir, _repo, root, core, tasks, task, branch, tip) =
            setup_case("bf5ff-fast-lane-post-merge", "in_progress", None);
        core.park_task_awaiting_merge(
            &tasks, &task, &task, &task, "MERGE REQUIRED", "delivery ready",
            Some(tip.clone()), false, Some(branch.clone()), None, ParkSource::Delivery,
        )
        .unwrap();
        let merge_sha = "d".repeat(40);
        let mut merged = tasks.get(&task.id).unwrap();
        merged.deliverables.green_merge_commit = Some(merge_sha.clone());
        tasks.update(&merged).unwrap();

        let reminders = crate::store::open_reminder_store(&root).unwrap();
        let records = crate::store::open_supervisor_queue_store(&root).unwrap();
        let prompts = crate::store::open_prompt_queue_store(&root).unwrap();
        let names = std::collections::HashMap::from([(
            "relay-supervisor-id".to_string(),
            "relay-supervisor".to_string(),
        )]);

        let fast_lane_id = reminders
            .create_with_scope(
                "relay-supervisor-id",
                None,
                &format!("FAST LANE RECEIPT for {}: check post-merge CI on {merge_sha}", task.id),
                cas_store::ReminderTriggerType::Event,
                None,
                Some("ci_completed"),
                Some(&serde_json::json!({"sha": merge_sha})),
                0,
                Some(SESSION),
                Some("relay-supervisor-id"),
                true,
                Some(&task.id),
            )
            .unwrap();
        let fast_lane_row = reminders
            .list_for_task(&task.id)
            .unwrap()
            .into_iter()
            .find(|r| r.id == fast_lane_id)
            .unwrap();
        let wake = ci_watch::CiWake {
            reminder: fast_lane_row,
            condition: ci_watch::CiCompleted { sha: merge_sha.clone(), workflow: None },
            runs: vec![ci_watch::CiRun {
                id: 88,
                workflow_id: Some(1),
                name: "CI".into(),
                head_branch: "main".into(),
                head_sha: merge_sha.clone(),
                html_url: "https://github.test/runs/88".into(),
                status: "completed".into(),
                conclusion: Some("success".into()),
                event: "push".into(),
                run_attempt: 1,
                check_suite_id: None,
                created_at: None,
                updated_at: Some(chrono::Utc::now()),
            }],
        };
        queue_and_events::fire_reminder(
            &wake.reminder,
            &reminders,
            &Some(records.clone()),
            &Some(prompts.clone()),
            SESSION,
            "relay-supervisor",
            &names,
            Some(&queue_and_events::ReminderTriggerContext::ci(&wake)),
            &root,
        );
        let wakes = prompts.peek_for_targets(&["relay-supervisor"], Some(SESSION), 20).unwrap();
        assert!(
            wakes.iter().any(|row| row.prompt.contains("FAST LANE RECEIPT")),
            "fast-lane post-merge ci_completed wake must NOT be downgraded to state-only: {wakes:?}"
        );

        let mut closed = tasks.get(&task.id).unwrap();
        closed.status = TaskStatus::Closed;
        tasks.update(&closed).unwrap();
        let manual_id = reminders
            .create_with_scope(
                "relay-supervisor-id",
                None,
                &format!("Manual post-merge watch for {}", task.id),
                cas_store::ReminderTriggerType::Event,
                None,
                Some("ci_completed"),
                Some(&serde_json::json!({"sha": tip})),
                0,
                Some(SESSION),
                Some("relay-supervisor-id"),
                true,
                Some(&task.id),
            )
            .unwrap();
        let manual_row = reminders
            .list_for_task(&task.id)
            .unwrap()
            .into_iter()
            .find(|r| r.id == manual_id)
            .unwrap();
        let manual_wake = ci_watch::CiWake {
            reminder: manual_row,
            condition: ci_watch::CiCompleted { sha: tip.clone(), workflow: None },
            runs: vec![ci_watch::CiRun {
                id: 89,
                workflow_id: Some(1),
                name: "CI".into(),
                head_branch: "main".into(),
                head_sha: tip.clone(),
                html_url: "https://github.test/runs/89".into(),
                status: "completed".into(),
                conclusion: Some("success".into()),
                event: "push".into(),
                run_attempt: 1,
                check_suite_id: None,
                created_at: None,
                updated_at: Some(chrono::Utc::now()),
            }],
        };
        queue_and_events::fire_reminder(
            &manual_wake.reminder,
            &reminders,
            &Some(records),
            &Some(prompts.clone()),
            SESSION,
            "relay-supervisor",
            &names,
            Some(&queue_and_events::ReminderTriggerContext::ci(&manual_wake)),
            &root,
        );
        let wakes = prompts.peek_for_targets(&["relay-supervisor"], Some(SESSION), 20).unwrap();
        assert!(
            wakes.iter().any(|row| row.prompt.contains("Manual post-merge watch")),
            "manual ci_completed reminder on a closed task must NOT be downgraded to state-only: {wakes:?}"
        );
    }
}
