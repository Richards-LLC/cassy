//! `crates/cas-factory-runtime/src/factory/daemon/runtime/queue_and_events/reminder_lifecycle_tests.rs` keeps the fixtures; these tests need the installed program.

use cas_types::{Task, TaskStatus};
use crate::ui::factory::daemon::FactoryDaemon;
use crate::ui::factory::daemon::runtime::queue_and_events::subdir_test_hooks::subdir_hooks;
use std::collections::HashMap;

#[tokio::test]
async fn bound_task_reminder_survives_phase_and_observes_remote_close_cas_d8a1() {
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
    let scan = || crate::ui::factory::daemon::runtime::queue_and_events::reminders::run_reminder_scan(crate::ui::factory::daemon::runtime::queue_and_events::reminders::ReminderScanInput {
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
        &crate::ui::factory::daemon::runtime::queue_and_events::WakeSender::Daemon, &owner.name, &notices[0].source, &notices[0].prompt).is_some());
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
    assert!(FactoryDaemon::supervisor_wake_class(&crate::ui::factory::daemon::runtime::queue_and_events::WakeSender::Daemon, &owner.name, &wake.source, &wake.prompt).is_some());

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
    assert!(FactoryDaemon::supervisor_wake_class(&crate::ui::factory::daemon::runtime::queue_and_events::WakeSender::Daemon,
        &owner.name, &notices[0].source, &notices[0].prompt).is_some());
    // A concurrent pass can retain this same stale snapshot after another
    // daemon cancelled it: cancellation must be idempotent at that seam.
    crate::ui::factory::daemon::runtime::queue_and_events::reminders::cancel_task_reminder(reminders.as_ref(), &stale).unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn process_exit_wakes_idle_codex_once() {
    use crate::ui::factory::daemon::runtime::queue_and_events::reminders::{ReminderScanInput, run_reminder_scan};
    use crate::ui::factory::daemon::runtime::supervisor_single_turn_tests::{fixture_child, fixture_for, typed_once};
    use std::process::{Command, Stdio};

    if !fixture_child("factory_app_tests::reminder_lifecycle::process_exit_wakes_idle_codex_once") { return; }
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, mut daemon) = fixture_for(cas_mux::SupervisorCli::Codex).await;
    env.set("CAS_FACTORY_SESSION", &daemon.session_name);
    let cas = daemon.app.cas_dir().to_owned();
    let owner = crate::store::open_agent_store(&cas).unwrap().get("single-sup").unwrap();
    let service = subdir_hooks().service_for_owner(&cas, &owner);
    let mut job = Command::new("cat").stdin(Stdio::piped()).spawn().unwrap();
    let pid = job.id();
    let body = "Read the completed job log";
    service.coordination(serde_json::json!({
        "action": "remind", "remind_event": "process_exit", "remind_message": body,
        "remind_filter": serde_json::json!({"pid": pid}).to_string()
    })).await;
    let scan = || run_reminder_scan(ReminderScanInput {
        cas_dir: cas.clone(), session_name: daemon.session_name.clone(), supervisor_name: owner.name.clone(),
        agent_id_to_name: HashMap::from([(owner.id.clone(), owner.name.clone())]),
        events: vec![], external_ready: vec![], ci_wakes: vec![],
    });
    scan();
    let reminders = crate::store::open_reminder_store(&cas).unwrap();
    assert_eq!(reminders.list_pending(&owner.id).unwrap().len(), 1);
    let queue = crate::store::open_prompt_queue_store(&cas).unwrap();
    assert!(queue.peek_all(10).unwrap().is_empty());
    drop(job.stdin.take());
    assert!(job.wait().unwrap().success());
    scan();
    scan();
    let fired = reminders.list_recently_fired(60).unwrap();
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0].fired_event.as_ref().unwrap()["data"]["pid"], pid);
    let wakes = queue.peek_all(10).unwrap();
    assert_eq!(wakes.len(), 1);
    assert!(wakes[0].prompt.contains(body));
    typed_once(&root, &mut daemon, &format!("(msg {})", wakes[0].id)).await;
}
