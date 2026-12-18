use super::subdir_test_hooks::subdir_hooks;
use super::{matches_event_filter, reminder_matches_factory_session};
use crate::factory::daemon::FactoryDaemon;
use crate::factory::director::DirectorEvent;
use cas_types::{AgentStatus, Task, TaskStatus};
use std::collections::HashMap;
use std::sync::Arc;

// app-test #[test]
pub fn external_wake_delivery_is_durable_and_not_repeated_after_restart() {
    let temp = tempfile::TempDir::new().unwrap();
    let reminder_store: Arc<dyn cas_store::ReminderStore> =
        Arc::new(cas_store::SqliteReminderStore::open(temp.path()).unwrap());
    reminder_store.init().unwrap();
    let supervisor_store: Arc<dyn cas_store::SupervisorQueueStore> =
        Arc::new(cas_store::SqliteSupervisorQueueStore::open(temp.path()).unwrap());
    supervisor_store.init().unwrap();
    let prompt_store: Arc<dyn cas_store::PromptQueueStore> =
        Arc::new(cas_store::SqlitePromptQueueStore::open(temp.path()).unwrap());
    prompt_store.init().unwrap();
    let agent_store = crate::store::open_agent_store(temp.path()).unwrap();
    let mut old_owner = cas_types::Agent::new_with_role(
        "supervisor-1".into(), "old-supervisor".into(), cas_types::AgentRole::Supervisor,
    );
    old_owner.status = cas_types::AgentStatus::Shutdown;
    old_owner.factory_session = Some("old-factory-session".into());
    agent_store.register(&old_owner).unwrap();

    let id = reminder_store
        .create_with_scope(
            "supervisor-1",
            None,
            "inspect the landed delivery",
            cas_store::ReminderTriggerType::Event,
            None,
            Some(super::super::ci_watch::EXTERNAL_TAG_EXISTS_EVENT),
            Some(&serde_json::json!({"tag": "v9.99.0"})),
            0,
            Some("old-factory-session"),
            Some("old-origin-session"),
            true,
            None,
        )
        .unwrap();
    let reminder = reminder_store
        .list_pending("supervisor-1")
        .unwrap()
        .pop()
        .unwrap();
    let condition = super::super::ci_watch::ExternalWakeCondition::TagExists {
        tag: "v9.99.0".to_string(),
    };
    let context = super::ReminderTriggerContext::external(
        &condition,
        &super::super::ci_watch::ExternalWakeObservation {
            compared_ref: "refs/tags/v9.99.0".to_string(),
            compared_sha: "0123456789012345678901234567890123456789".to_string(),
            landed_sha: None,
        },
    );
    let supervisor = Some(Arc::clone(&supervisor_store));
    let prompt = Some(Arc::clone(&prompt_store));

    assert!(super::reminder_matches_factory_session(
        reminder.session_id.as_deref(),
        reminder.cross_session,
        "new-factory-session"
    ));
    super::fire_reminder(
        &reminder,
        &reminder_store,
        &supervisor,
        &prompt,
        "new-factory-session",
        "new-supervisor",
        &HashMap::new(),
        Some(&context),
        temp.path(),
    );

    let fired = reminder_store.list_recently_fired(60).unwrap();
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0].id, id);
    assert_eq!(
        fired[0].fired_event.as_ref().unwrap()["event_type"],
        "tag_exists"
    );
    assert_eq!(
        fired[0].fired_event.as_ref().unwrap()["description"],
        // pin: external reminder descriptions persist the observed tag and exact ref.
        "external condition satisfied: tag v9.99.0 exists at refs/tags/v9.99.0@0123456789012345678901234567890123456789"
    );
    // cas-5871: the record is written, and consumed once the prompt is
    // queued, so it is no longer pending.
    let records = || -> Vec<(String, String, Option<String>)> {
        let conn = rusqlite::Connection::open(temp.path().join("cas.db")).unwrap();
        let mut stmt = conn
            .prepare("SELECT event_type, payload, processed_at FROM supervisor_queue")
            .unwrap();
        stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    let notifications = records();
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0].0, "reminder_fired");
    assert!(notifications[0].1.contains("tag_exists"));
    assert!(notifications[0].2.is_some(), "consumed once delivered");
    assert!(supervisor_store.peek("supervisor-1", 10).unwrap().is_empty());
    let prompts = prompt_store.peek_all(10).unwrap();
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0].target, "new-supervisor");
    // pin: the supervisor wake preserves the reminder's external-condition trigger.
    assert!(prompts[0].prompt.contains("external condition satisfied"));

    // A stale pre-restart snapshot cannot create a second delivery: the
    // durable pending→fired transition is the false-to-true edge.
    super::fire_reminder(
        &reminder,
        &reminder_store,
        &supervisor,
        &prompt,
        "new-factory-session",
        "new-supervisor",
        &HashMap::new(),
        Some(&context),
        temp.path(),
    );
    assert_eq!(records().len(), 1);
    assert_eq!(prompt_store.peek_all(10).unwrap().len(), 1);
}

// app-test #[test]
pub fn accepted_split_last_remote_child_wakes_epic_owner_once_cas_d8a1() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let root = tempfile::tempdir().unwrap();
    let cas = root.path();
    let agents = crate::store::open_agent_store(cas).unwrap();
    let mut owner = cas_types::Agent::new_with_role(
        "epic-owner".into(), "owner".into(), cas_types::AgentRole::Supervisor);
    owner.factory_session = Some("owner-session".into());
    agents.register(&owner).unwrap();
    let tasks = crate::store::open_task_store(cas).unwrap();
    let mut epic = Task::new("cas-ready".into(), "Split epic".into());
    epic.task_type = cas_types::TaskType::Epic;
    epic.epic_verification_owner = Some(owner.id.clone());
    tasks.add(&epic).unwrap();
    for id in ["cas-remote", "cas-extra"] {
        let task = Task::new(id.into(), "child".into());
        tasks.add(&task).unwrap();
        tasks.add_dependency(&cas_types::Dependency::new(
            id.into(), epic.id.clone(), cas_types::DependencyType::ParentChild)).unwrap();
    }
    let now = chrono::Utc::now();
    cas_store::insert_epic_split(cas, &cas_store::EpicSplit {
        id: "split-ready".into(), epic_id: epic.id.clone(), local_agent_id: owner.id.clone(),
        peer_agent_id: "soundwave-peer".into(), peer_name: "peer".into(), peer_machine: "soundwave".into(),
        direction: cas_store::SplitDirection::Outgoing, mine: vec![], theirs: vec!["cas-remote".into(), "cas-released".into()],
        state: cas_store::SplitState::Accepted, reason: None, message_id: None,
        expires_at: now + chrono::Duration::minutes(30), created_at: now, decided_at: Some(now),
        decided_by: Some("soundwave-peer".into()), cleanup_pending: false, expiry_notice_pending: false,
    }).unwrap();
    // A released share no longer belongs to this epic, even if its old
    // task row is absent locally. Readiness follows the live split projection.
    cas_store::mark_epic_split_child_released(cas, "split-ready", "cas-released", now).unwrap();
    let queue = crate::store::open_prompt_queue_store(cas).unwrap();
    for id in ["cas-remote", "cas-extra"] {
        crate::cloud::epic_split::reconcile(cas, "owner-session", now).unwrap();
        assert!(queue.peek_all(10).unwrap().is_empty());
        // Apply the same persisted task transition as a Cloud pull, without a local director edge.
        let old = tasks.get(id).unwrap();
        let mut closed = old.clone();
        closed.status = TaskStatus::Closed;
        tasks.update_from_sync(&closed, &old).unwrap();
    }
    owner.status = cas_types::AgentStatus::Shutdown;
    agents.register(&owner).unwrap();
    let mut successor = cas_types::Agent::new_with_role(
        "epic-successor".into(), owner.name.clone(), cas_types::AgentRole::Supervisor);
    successor.factory_session = Some("successor-session".into());
    agents.register(&successor).unwrap();
    for _ in 0..2 {
        crate::cloud::epic_split::reconcile(cas, "successor-session", now).unwrap();
    }
    let rows = queue.peek_all(10).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].target, owner.name);
    // pin: EPIC READY identifies the actionable release handoff.
    assert!(rows[0].prompt.contains("EPIC READY: all children closed"));
    assert_eq!(rows[0].origin, Some(cas_store::QueueOrigin::Daemon));
    assert!(FactoryDaemon::supervisor_wake_class(
        &super::WakeSender::Daemon, &owner.name, &rows[0].source, &rows[0].prompt).is_some());
    queue.mark_processed(rows[0].id).unwrap();
    crate::cloud::epic_split::reconcile(cas, "successor-session", now).unwrap();
    assert!(queue.peek_all(10).unwrap().is_empty());
}

// app-test #[test]
pub fn ended_reminder_owner_cannot_stall_later_task_waits_cas_d8a1() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    // Pin the history window before and after midnight. SQL-formatted
    // creation dates must compare as instants against the RFC3339 cutoff.
    for instant in ["2000-01-01T23:30:00Z", "2000-01-02T00:30:00Z"] {
        let now = chrono::DateTime::parse_from_rfc3339(instant).unwrap().with_timezone(&chrono::Utc);
        let root = tempfile::tempdir().unwrap();
        let cas = root.path();
        let mut owner = cas_types::Agent::new_with_role(
            "live-owner".into(), "owner".into(), cas_types::AgentRole::Supervisor);
        owner.factory_session = Some("owner-session".into());
        crate::store::open_agent_store(cas).unwrap().register(&owner).unwrap();
        let tasks = crate::store::open_task_store(cas).unwrap();
        for id in ["cas-live", "cas-done"] {
            tasks.add(&Task::new(id.into(), id.into())).unwrap();
        }
        let reminders = crate::store::open_reminder_store(cas).unwrap();
        let mut ids = Vec::new();
        for (owner_id, task_id, ttl) in [
            ("deleted-owner", "cas-live", 60),
            (owner.id.as_str(), "cas-done", 0),
            (owner.id.as_str(), "cas-live", 60),
        ] {
            ids.push(reminders.create_with_scope(owner_id, None, "watch remote task",
                cas_store::ReminderTriggerType::Event, None, Some("task_completed"),
                Some(&serde_json::json!({"task_id": task_id})), ttl,
                Some("owner-session"), None, true, None).unwrap());
        }
        let conn = rusqlite::Connection::open(cas.join("cas.db")).unwrap();
        conn.execute("UPDATE reminders SET created_at = ?1",
            [(now - chrono::Duration::hours(2)).format("%Y-%m-%d %H:%M:%S").to_string()]).unwrap();
        let old = tasks.get("cas-done").unwrap();
        let mut closed = old.clone(); closed.status = TaskStatus::Closed;
        tasks.update_from_sync(&closed, &old).unwrap();
        for _ in 0..2 {
            super::run_reminder_scan(super::ReminderScanInput {
                cas_dir: cas.to_path_buf(), session_name: "owner-session".into(), supervisor_name: owner.name.clone(),
                agent_id_to_name: HashMap::from([(owner.id.clone(), owner.name.clone())]),
                events: vec![], external_ready: vec![], ci_wakes: vec![],
            });
        }
        let fired = reminders.list_recently_fired(60).unwrap();
        assert_eq!(fired.len(), 1, "an orphan before this reminder cannot suppress its remote close");
        assert_eq!(fired[0].id, ids[1]);
        assert!(reminders.list_all_pending().unwrap().is_empty(), "orphan and later finite waits must expire");
        let history = crate::store::SqliteReminderStore::open(cas).unwrap();
        let ended = history.list_recently_ended_at(&owner.id, 86400, now).unwrap();
        assert!(ended.iter().any(|row| row.id == ids[2] && row.status == cas_store::ReminderStatus::Expired));
        let rows = crate::store::open_prompt_queue_store(cas).unwrap().peek_all(20).unwrap();
        assert_eq!(rows.iter().filter(|row| cas_store::parse_reminder_delivery_id(&row.prompt) == Some(ids[1])).count(), 1);
        conn.execute("UPDATE reminders SET created_at = ?1 WHERE id = ?2",
            rusqlite::params![(now - chrono::Duration::hours(25)).format("%Y-%m-%d %H:%M:%S").to_string(), ids[2]]).unwrap();
        assert!(!history.list_recently_ended_at(&owner.id, 86400, now).unwrap()
            .iter().any(|row| row.id == ids[2]), "old history stays outside the pinned window at {instant}");
    }
}

// app-test #[tokio::test]
pub async fn bound_task_reminder_survives_phase_and_observes_remote_close_cas_d8a1() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let root = tempfile::tempdir().unwrap();
    let cas = root.path();
    let mut owner = cas_types::Agent::new_with_role(
        "reminder-owner".into(), "owner".into(), cas_types::AgentRole::Supervisor);
    owner.factory_session = Some("owner-session".into());
    let service = subdir_hooks().service_for_owner(cas, &owner);
    let tasks = crate::store::open_task_store(cas).unwrap();
    tasks.add(&Task::new("cas-remote".into(), "remote task".into())).unwrap();
    for ttl in [None, Some(60)] {
        let mut req = serde_json::json!({"action": "remind", "remind_event": "task_completed",
            "remind_filter": "{\"task_id\":\"cas-remote\"}", "cross_session": true,
            "remind_message": "release after remote completion"});
        if let Some(ttl) = ttl { req["remind_ttl_secs"] = serde_json::json!(ttl); }
        service.coordination(req).await;
    }
    let reminders = crate::store::open_reminder_store(cas).unwrap();
    let pending = reminders.list_pending(&owner.id).unwrap();
    assert_eq!(pending[0].ttl_secs, 0, "a filtered task wait must outlive a one-hour phase");
    rusqlite::Connection::open(cas.join("cas.db")).unwrap().execute(
        "UPDATE reminders SET created_at = datetime('now', '-2 hours')", []).unwrap();
    let scan = || super::run_reminder_scan(super::ReminderScanInput {
        cas_dir: cas.to_path_buf(), session_name: "owner-session".into(), supervisor_name: owner.name.clone(),
        agent_id_to_name: HashMap::from([(owner.id.clone(), owner.name.clone())]),
        events: vec![], external_ready: vec![], ci_wakes: vec![],
    });
    scan(); scan();
    let queue = crate::store::open_prompt_queue_store(cas).unwrap();
    let notices = queue.peek_all(10).unwrap();
    assert_eq!(notices.len(), 1, "explicit expiry must visibly notify its owner exactly once");
    assert_eq!(notices[0].target, owner.name);
    assert!(FactoryDaemon::supervisor_wake_class(
        &super::WakeSender::Daemon, &owner.name, &notices[0].source, &notices[0].prompt).is_some());
    assert_eq!(reminders.list_pending(&owner.id).unwrap().len(), 1);
    let old = tasks.get("cas-remote").unwrap();
    let mut closed = old.clone(); closed.status = TaskStatus::Closed;
    tasks.update_from_sync(&closed, &old).unwrap();
    scan(); scan();
    let fired = reminders.list_recently_fired(60).unwrap();
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0].fired_event.as_ref().unwrap()["data"]["task_id"], "cas-remote");
    let rows = queue.peek_all(10).unwrap();
    assert_eq!(rows.len(), 2);
    let wake = rows.iter().find(|row| cas_store::parse_reminder_delivery_id(&row.prompt).is_some()).unwrap();
    assert!(FactoryDaemon::supervisor_wake_class(&super::WakeSender::Daemon, &owner.name, &wake.source, &wake.prompt).is_some());

    let mut cancelled = Task::new("cas-cancelled".into(), "cancelled wait".into());
    tasks.add(&cancelled).unwrap();
    let cancelled_id = reminders.create_with_scope(&owner.id, None, "wait for cancelled task",
        cas_store::ReminderTriggerType::Event, None, Some("task_completed"),
        Some(&serde_json::json!({"task_id": cancelled.id})), 0,
        Some("owner-session"), None, true, None).unwrap();
    let stale = reminders.list_pending(&owner.id).unwrap().into_iter()
        .find(|row| row.id == cancelled_id).unwrap();
    let old = cancelled.clone(); cancelled.status = TaskStatus::Cancelled;
    tasks.update_from_sync(&cancelled, &old).unwrap();
    scan(); scan();
    assert!(reminders.list_pending(&owner.id).unwrap().is_empty());
    let rows = queue.peek_all(20).unwrap();
    let notices: Vec<_> = rows.iter().filter(|row| row.prompt.contains("reminder_cancelled")).collect();
    assert_eq!(notices.len(), 1, "task cancellation must visibly end its wait once");
    assert_eq!(notices[0].target, owner.name);
    assert!(FactoryDaemon::supervisor_wake_class(&super::WakeSender::Daemon,
        &owner.name, &notices[0].source, &notices[0].prompt).is_some());
    // A concurrent pass can retain this same stale snapshot after another
    // daemon cancelled it: cancellation must be idempotent at that seam.
    super::cancel_task_reminder(reminders.as_ref(), &stale).unwrap();
}

// app-test #[test]
pub fn worker_reminders_end_silently_on_shutdown_or_terminal_task() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for (shutdown, terminal, suspended, watch_remote, retired_supervisor) in [
        (true, false, false, false, false), (true, false, true, false, false),
        (false, true, false, false, false), (false, true, true, false, false),
        (false, true, false, true, false), (false, true, true, true, false),
        (true, true, false, false, true), (true, true, false, true, true),
    ] {
        let root = tempfile::tempdir().unwrap();
        let cas = root.path();
        let agents = crate::store::open_agent_store(cas).unwrap();
        let (role, name) = if retired_supervisor {
            (cas_types::AgentRole::Supervisor, "retired-sup")
        } else {
            (cas_types::AgentRole::Worker, "worker")
        };
        let mut owner = cas_types::Agent::new_with_role("worker-id".into(), name.into(), role);
        owner.factory_session = Some("s".into());
        if shutdown { owner.status = cas_types::AgentStatus::Shutdown; }
        agents.register(&owner).unwrap();
        let mut supervisor = cas_types::Agent::new_with_role("sup-id".into(), "sup".into(), cas_types::AgentRole::Supervisor);
        supervisor.factory_session = Some("s".into());
        agents.register(&supervisor).unwrap();
        let tasks = crate::store::open_task_store(cas).unwrap();
        let mut task = Task::new("cas-wait".into(), "wait".into());
        if terminal { task.status = TaskStatus::Closed; }
        tasks.add(&task).unwrap();
        let reminders = crate::store::open_reminder_store(cas).unwrap();
        let filter = watch_remote.then(|| serde_json::json!({"task_id": "cas-watched"}));
        if watch_remote { tasks.add(&Task::new("cas-watched".into(), "remote work".into())).unwrap(); }
        reminders.create_with_scope(&owner.id, None, "retry task",
            if watch_remote { cas_store::ReminderTriggerType::Event } else { cas_store::ReminderTriggerType::Time },
            (!watch_remote).then(|| chrono::Utc::now() - chrono::Duration::hours(2)),
            watch_remote.then_some("task_completed"), filter.as_ref(), 60,
            Some("s"), Some("origin"), true, Some(&task.id)).unwrap();
        if suspended { reminders.suspend_pending_for_target(&owner.id).unwrap(); }
        for _ in 0..2 {
            super::run_reminder_scan(super::ReminderScanInput {
                cas_dir: cas.to_path_buf(), session_name: "s".into(), supervisor_name: "sup".into(),
                agent_id_to_name: HashMap::from([("sup-id".into(), "sup".into()), (owner.id.clone(), owner.name.clone())]),
                events: vec![], external_ready: vec![], ci_wakes: vec![],
            });
        }
        let ended = reminders.list_recently_ended(&owner.id, 86400).unwrap();
        assert_eq!(ended.len(), 1);
        assert_eq!(ended[0].status, cas_store::ReminderStatus::Cancelled,
            "worker wait must cancel before expiry can escalate: shutdown={shutdown}, terminal={terminal}");
        assert!(reminders.list_all_pending().unwrap().is_empty());
        assert!(crate::store::open_prompt_queue_store(cas).unwrap().peek_all(20).unwrap().is_empty(),
            "ended worker wait must not page anyone: shutdown={shutdown}, terminal={terminal}");
        assert!(reminders.list_recently_fired(60).unwrap().is_empty());
    }
}

/// cas-0f05: a pending `ci_completed` row is a watcher candidate, and its
/// satisfied wake fires once with the run conclusions.
// app-test #[test]
pub fn ci_completed_reminder_fires_once_with_run_conclusions() {
    let project = tempfile::TempDir::new().unwrap();
    // cas-be96: only a workflow the checkout defines is a watcher candidate.
    std::fs::create_dir_all(project.path().join(".github/workflows")).unwrap();
    std::fs::write(project.path().join(".github/workflows/ci.yml"), "name: CI\non: push\n").unwrap();
    let cas_dir = project.path().join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    let reminders: Arc<dyn cas_store::ReminderStore> =
        Arc::new(cas_store::SqliteReminderStore::open(cas_dir.as_path()).unwrap());
    reminders.init().unwrap();
    let sha = "fba7a3365eb0cb6403be9d708e8f03151fc42054";
    let filter = serde_json::json!({"sha": sha, "workflow": "CI"});
    let (event, scope) = (Some("ci_completed"), Some("factory-a"));
    let kind = cas_store::ReminderTriggerType::Event;
    let prompts = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let agents = HashMap::from([
        ("sup".to_string(), "supervisor".to_string()),
        ("peer".to_string(), "other".to_string()),
    ]);
    let run: super::super::ci_watch::CiRun = serde_json::from_value(serde_json::json!({"id": 1, "name": "CI",
        "head_branch": "main", "head_sha": sha, "html_url": "https://github.test/runs/1",
        "status": "completed", "conclusion": "failure", "event": "push"}))
    .unwrap();
    // Distinct rows across polls, including a delegated reminder and an
    // independent all-workflows subscription. Replay each stale scan too.
    for (target, condition, count) in [
        ("sup", filter.clone(), 1),
        ("sup", filter.clone(), 1),
        ("peer", filter, 2),
        ("sup", serde_json::json!({"sha": sha}), 3),
    ] {
        reminders.create_with_scope("sup", Some(target), "CI done", kind, None, event,
            Some(&condition), 0, scope, None, true, None).unwrap();
        let mut candidates = super::ci_completed_candidates(&cas_dir, "factory-a");
        assert_eq!(candidates.len(), 1);
        let (reminder, condition) = candidates.remove(0);
        let wake = super::super::ci_watch::CiWake { reminder, condition, runs: vec![run.clone()] };
        let context = super::ReminderTriggerContext::ci(&wake);
        for _ in 0..2 {
            super::fire_reminder(&wake.reminder, &reminders, &None, &Some(prompts.clone()),
                "factory-a", "supervisor", &agents, Some(&context), &cas_dir);
        }
        assert_eq!(prompts.peek_all(10).unwrap().len(), count);
    }

    let fired = reminders.list_recently_fired(60).unwrap();
    assert_eq!(fired.len(), 3);
    let event = fired[0].fired_event.as_ref().unwrap();
    assert_eq!(event["event_type"], "ci_completed");
    assert_eq!(event["data"]["outcome"], "failure");
    let expected = "CI completed for fba7a3365eb0: CI failure https://github.test/runs/1";
    assert_eq!(event["description"], expected);
    assert!(super::ci_completed_candidates(cas_dir.as_path(), "factory-a").is_empty());
}

/// cas-73b89: hold, the awaited event during the hold, release, and the
/// worker is woken with that event. Cancelling on hold left kind-hound-79
/// with no wake for about an hour.
// app-test #[test]
pub fn held_worker_reminder_wakes_worker_with_event_caught_during_hold() {
    let temp = tempfile::TempDir::new().unwrap();
    let reminders: Arc<dyn cas_store::ReminderStore> =
        Arc::new(cas_store::SqliteReminderStore::open(temp.path()).unwrap());
    reminders.init().unwrap();
    let prompts: Arc<dyn cas_store::PromptQueueStore> =
        Arc::new(cas_store::SqlitePromptQueueStore::open(temp.path()).unwrap());
    prompts.init().unwrap();
    let filter = serde_json::json!({"task_id": "cas-927a"});
    let id = reminders
        .create(
            "worker-id", None, "red run finished", cas_store::ReminderTriggerType::Event,
            None, Some("task_completed"), Some(&filter), 3600, Some("factory-a"),
        )
        .unwrap();
    let scan = |events| {
        super::run_reminder_scan(super::ReminderScanInput {
            cas_dir: temp.path().to_path_buf(),
            session_name: "factory-a".to_string(),
            supervisor_name: "supervisor".to_string(),
            agent_id_to_name: HashMap::from([("worker-id".to_string(), "kind-hound".to_string())]),
            events,
            external_ready: Vec::new(),
            ci_wakes: Vec::new(),
        })
    };

    assert_eq!(reminders.suspend_pending_for_target("worker-id").unwrap(), 1);
    scan(vec![crate::factory::director::DirectorEvent::TaskCompleted {
        task_id: "cas-927a".to_string(),
        task_title: "red run".to_string(),
        worker: "kind-hound".to_string(),
    }]);
    assert_eq!(prompts.peek_all(10).unwrap().len(), 0);

    assert_eq!(reminders.resume_suspended_for_target("worker-id").unwrap(), 1);
    scan(Vec::new());
    let woken = prompts.peek_all(10).unwrap();
    assert_eq!(woken.len(), 1);
    assert_eq!(woken[0].target, "kind-hound");
    assert_eq!(cas_store::parse_reminder_delivery_id(&woken[0].prompt), Some(id));
    let fired = reminders.list_recently_fired(60).unwrap();
    assert_eq!(fired[0].fired_event.as_ref().unwrap()["data"]["task_id"], "cas-927a");
}

/// cas-923c / GH #1015: a missing worker pane is not a delegation to the
/// supervisor. Only a retired supervisor's target can move to its successor.
// app-test #[test]
pub fn reminder_delivery_preserves_owner_and_target_across_retirement_cas_923c() {
    use cas_types::{Agent, AgentRole, AgentStatus};

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let mut mismatches = Vec::new();
    for role in [
        AgentRole::Worker,
        AgentRole::Standard,
        AgentRole::Director,
        AgentRole::Supervisor,
    ] {
        for delegated in [false, true] {
            for cross_session in [false, true] {
                let temp = tempfile::TempDir::new().unwrap();
                let reminders = crate::store::open_reminder_store(temp.path()).unwrap();
                let prompts = crate::store::open_prompt_queue_store(temp.path()).unwrap();
                let agents = crate::store::open_agent_store(temp.path()).unwrap();
                let mut target =
                    Agent::new_with_role("target-id".into(), "original-target".into(), role);
                target.factory_session = Some("origin-factory".into());
                agents.register(&target).unwrap();
                let owner_id = if delegated { "worker-id" } else { &target.id };
                if delegated {
                    let mut worker = Agent::new_with_role(
                        owner_id.into(),
                        "issuing-worker".into(),
                        AgentRole::Worker,
                    );
                    worker.factory_session = Some("origin-factory".into());
                    agents.register(&worker).unwrap();
                }
                let id = reminders
                    .create_with_scope(
                        owner_id,
                        delegated.then_some(target.id.as_str()),
                        "checkpoint",
                        cas_store::ReminderTriggerType::Time,
                        Some(chrono::Utc::now() - chrono::Duration::seconds(1)),
                        None,
                        None,
                        3600,
                        Some("origin-factory"),
                        Some("creator-session"),
                        cross_session,
                        None,
                    )
                    .unwrap();
                let scan = |session: &str, names| {
                    super::run_reminder_scan(super::ReminderScanInput {
                        cas_dir: temp.path().to_path_buf(),
                        session_name: session.into(),
                        supervisor_name: "replacement-supervisor".into(),
                        agent_id_to_name: names,
                        events: Vec::new(),
                        external_ready: Vec::new(),
                        ci_wakes: Vec::new(),
                    })
                };

                // A foreign factory cannot consume a still-active target's row,
                // even when the reminder explicitly survives its creator session.
                scan("foreign-factory", HashMap::new());
                assert!(prompts.peek_all(10).unwrap().is_empty());
                assert_eq!(reminders.list_pending(owner_id).unwrap().len(), 1);

                target.status = AgentStatus::Shutdown;
                agents.register(&target).unwrap();
                scan("origin-factory", HashMap::new());
                scan("origin-factory", HashMap::new());
                if role == AgentRole::Worker {
                    assert!(reminders.list_pending(owner_id).unwrap().is_empty());
                    assert_eq!(reminders.list_recently_ended(owner_id, 60).unwrap()[0].status, cas_store::ReminderStatus::Cancelled);
                    assert!(prompts.peek_all(10).unwrap().is_empty());
                    continue;
                }
                let rows = prompts.peek_all(10).unwrap();
                let observed: Vec<_> = rows
                    .iter()
                    .map(|row| (row.source.as_str(), row.target.as_str()))
                    .collect();
                let expected = if role == AgentRole::Supervisor {
                    vec![(
                        if delegated {
                            "issuing-worker"
                        } else {
                            "replacement-supervisor"
                        },
                        "replacement-supervisor",
                    )]
                } else {
                    Vec::new()
                };
                if observed != expected {
                    mismatches.push(format!("{role} delegated={delegated} cross_session={cross_session}: expected {expected:?}, got {observed:?}"));
                }
                if role != AgentRole::Supervisor && rows.is_empty() {
                    assert_eq!(reminders.list_pending(owner_id).unwrap().len(), 1);
                    // The original target returns: only it gets the reminder,
                    // retaining the issuer rather than impersonating a supervisor.
                    target.status = AgentStatus::Active;
                    agents.register(&target).unwrap();
                    scan(
                        "origin-factory",
                        HashMap::from([(target.id.clone(), target.name.clone())]),
                    );
                    let rows = prompts.peek_all(10).unwrap();
                    assert_eq!(rows.len(), 1);
                    assert_eq!(rows[0].target, "original-target");
                    assert_eq!(
                        rows[0].source,
                        if delegated {
                            "issuing-worker"
                        } else {
                            "original-target"
                        }
                    );
                    assert_eq!(
                        cas_store::parse_reminder_delivery_id(&rows[0].prompt),
                        Some(id)
                    );
                    assert_eq!(rows[0].origin, Some(cas_store::QueueOrigin::Daemon));
                }
                let fired = reminders.list_recently_fired(60).unwrap();
                assert_eq!(fired.len(), 1);
                assert_eq!(
                    fired[0].owner_id, owner_id,
                    "durable issuer stays unchanged"
                );
                assert_eq!(
                    fired[0].target_id, target.id,
                    "durable target stays unchanged"
                );
            }
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

/// cas-207e: a Commander ask's deadline reminder fires as a
/// Daemon-stamped blocker wake carrying the default to proceed with.
// app-test #[test]
pub fn operator_ask_deadline_fires_as_a_blocker_wake_cas_207e() {
    let temp = tempfile::TempDir::new().unwrap();
    let reminder_store: Arc<dyn cas_store::ReminderStore> =
        Arc::new(cas_store::SqliteReminderStore::open(temp.path()).unwrap());
    reminder_store.init().unwrap();
    let prompt_store: Arc<dyn cas_store::PromptQueueStore> =
        Arc::new(cas_store::SqlitePromptQueueStore::open(temp.path()).unwrap());
    prompt_store.init().unwrap();
    let id = reminder_store
        .create_with_scope(
            "owner-id",
            None,
            "Operator ask #7 reached its deadline unanswered. Proceed now with the default: cut 3.54.",
            cas_store::ReminderTriggerType::Time,
            Some(chrono::Utc::now() - chrono::Duration::seconds(1)),
            None,
            Some(&serde_json::json!({ "operator_ask": 7 })),
            0,
            Some("factory"),
            Some("creator-session"),
            false,
            None,
        )
        .unwrap();
    let reminder = reminder_store
        .get_due_time_reminders()
        .unwrap()
        .into_iter()
        .find(|reminder| reminder.id == id)
        .unwrap();
    super::fire_reminder(
        &reminder,
        &reminder_store,
        &None,
        &Some(Arc::clone(&prompt_store)),
        "factory",
        "young-swan-22",
        &HashMap::from([("owner-id".into(), "young-swan-22".into())]),
        None,
        temp.path(),
    );
    let prompts = prompt_store.peek_all(10).unwrap();
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0].target, "young-swan-22");
    assert!(
        prompts[0]
            .prompt
            .contains("Proceed now with the default: cut 3.54.")
    );
    assert_eq!(prompts[0].origin, Some(cas_store::QueueOrigin::Daemon));
    assert_eq!(
        FactoryDaemon::supervisor_wake_class(
            &super::WakeSender::Daemon,
            "young-swan-22",
            &prompts[0].source,
            &prompts[0].prompt
        ),
        Some(super::SupervisorWakeClass::Blocker)
    );
}

// -----------------------------------------------------------------------
// cas-fcd4: event remind session scoping
// -----------------------------------------------------------------------

// app-test #[test]
pub fn reminder_session_scope_blocks_foreign_factory_session() {
    assert!(
        !reminder_matches_factory_session(Some("session-a"), false, "session-b"),
        "session A remind must not fire in session B"
    );
    assert!(
        reminder_matches_factory_session(Some("session-a"), false, "session-a"),
        "same-session must match"
    );
}

// app-test #[test]
pub fn reminder_session_scope_legacy_none_matches_any_session() {
    // Single-session / pre-cas-fcd4 rows keep working.
    assert!(reminder_matches_factory_session(None, false, "session-a"));
    assert!(reminder_matches_factory_session(None, false, "session-b"));
    assert!(reminder_matches_factory_session(
        Some(""),
        false,
        "session-a"
    ));
    assert!(reminder_matches_factory_session(
        Some("  "),
        false,
        "session-b"
    ));
}

// app-test #[test]
pub fn cross_session_reminder_bypasses_the_factory_session_gate() {
    assert!(reminder_matches_factory_session(
        Some("factory-session-a"),
        true,
        "factory-session-b"
    ));
}

// app-test #[test]
pub fn matches_event_filter_task_id_still_works() {
    let reminder = cas_store::Reminder {
        id: 1,
        owner_id: "owner".into(),
        target_id: "owner".into(),
        message: "review".into(),
        trigger_type: cas_store::ReminderTriggerType::Event,
        trigger_at: None,
        trigger_event: Some("task_completed".into()),
        trigger_filter: Some(serde_json::json!({"task_id": "cas-keep"})),
        status: cas_store::ReminderStatus::Pending,
        ttl_secs: 3600,
        created_at: chrono::Utc::now(),
        fired_at: None,
        cancelled_at: None,
        fired_event: None,
        session_id: Some("session-a".into()),
        origin_session_id: Some("creator-session".into()),
        cross_session: false,
        task_id: None,
    };
    let match_event = DirectorEvent::TaskCompleted {
        task_id: "cas-keep".into(),
        task_title: "Keep".into(),
        worker: "worker-1".into(),
    };
    let other_event = DirectorEvent::TaskCompleted {
        task_id: "cas-other".into(),
        task_title: "Other".into(),
        worker: "worker-2".into(),
    };
    assert!(matches_event_filter(&reminder, &match_event));
    assert!(!matches_event_filter(&reminder, &other_event));
    // Session gate is separate: filter alone still matches; session blocks foreign.
    assert!(reminder_matches_factory_session(
        reminder.session_id.as_deref(),
        reminder.cross_session,
        "session-a"
    ));
    assert!(!reminder_matches_factory_session(
        reminder.session_id.as_deref(),
        reminder.cross_session,
        "session-b"
    ));
}
