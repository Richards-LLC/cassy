use super::enqueue_stall_nudge_prompt;
use crate::factory::daemon::imports::*;

// app-test #[tokio::test]
pub async fn director_supervisor_wakes_are_queued_attributed_and_draft_gated() {
    use super::super::supervisor_single_turn_tests::{fixture_child, fixture_for, typed_once};
    if !fixture_child(&format!("ui::{}", concat!(module_path!(), "::director_supervisor_wakes_are_queued_attributed_and_draft_gated").split_once("::").unwrap().1)) {
        return;
    }
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for cli in [cas_mux::SupervisorCli::Claude, cas_mux::SupervisorCli::Codex] {
        let (root, mut daemon) = fixture_for(cli).await;
        let name = daemon.app.supervisor_name().to_string();
        let prompt = crate::factory::director::Prompt {
            target: "supervisor".into(), text: "Director: review the waiting worker".into(),
            merge_ready: false, merge_alert: None, stall_nudge_task: None,
            retract_worker: None, retract_task: None, retract_epic: None,
            drop_if_worker_assigned: None, durable_retry: false,
        };
        let store_worker = super::super::store_worker::global();
        daemon.inject_director_prompt(prompt.clone(), &[], Instant::now(), store_worker, None).await;
        assert!(store_worker.wait_idle(Duration::from_secs(5)));
        let queue = crate::store::open_prompt_queue_store(daemon.app.cas_dir()).unwrap();
        let rows = queue.peek_all(10).unwrap();
        assert_eq!(rows.len(), 1, "every director wake needs a durable row, including ready panes");
        let row = &rows[0];
        // pin: the persisted director channel is the turn ledger's attribution contract.
        assert_eq!(row.source, "director");
        assert_eq!(row.origin, Some(cas_store::QueueOrigin::Daemon));
        assert_eq!(row.factory_session.as_deref(), Some(daemon.session_name.as_str()));
        assert!(!row.urgent, "director wakes must honour the normal gate");
        use super::super::queue_and_events::WakeSender;
        assert!(FactoryDaemon::supervisor_wake_class(&WakeSender::Daemon, &name, &row.source, &row.prompt).is_some());
        assert!(FactoryDaemon::supervisor_wake_class(&WakeSender::Unstamped, &name, &row.source, &row.prompt).is_none());

        daemon.app.mux.get(&name).unwrap().deliver_user_input(b"draft", cas_mux::UserInputKind::KeyStream).await.unwrap();
        daemon.process_prompt_queue().await.unwrap();
        super::super::supervisor_single_turn_tests::settle_injected_writes(&mut daemon).await;
        assert!(queue.queued_prompt(row.id).unwrap().unwrap().processed_at.is_none(), "protected draft holds the wake");
        assert!(daemon.app.mux.get(&name).unwrap().is_composer_dirty());
        daemon.app.mux.get(&name).unwrap().deliver_user_input(b"\x15", cas_mux::UserInputKind::KeyStream).await.unwrap();
        // cas-7aca: the one-line wake carries the queue id for attribution.
        typed_once(&root, &mut daemon, &format!("(msg {})", row.id)).await;
        assert!(queue.message_delivery_report(row.id).unwrap().unwrap().delivered_at.is_some());

        // A delay may outlive an idle-worker premise. The same queue
        // selection must withdraw it rather than waking on stale state.
        let mut stale = prompt;
        stale.text = "Director: taskless worker needs an assignment".into();
        stale.drop_if_worker_assigned = Some("assigned-worker".into());
        daemon.inject_director_prompt(stale, &[], Instant::now(), store_worker, None).await;
        assert!(store_worker.wait_idle(Duration::from_secs(5)));
        let pending = queue.peek_all(10).unwrap();
        assert_eq!(pending.len(), 1);
        let mut task = cas_types::Task::new("cas-9fb4-test".into(), "assigned during queue delay".into());
        task.status = cas_types::TaskStatus::InProgress;
        task.assignee = Some("assigned-worker".into());
        crate::store::open_task_store_local(daemon.app.cas_dir()).unwrap().add(&task).unwrap();
        daemon.process_prompt_queue().await.unwrap();
        super::super::supervisor_single_turn_tests::settle_injected_writes(&mut daemon).await;
        let report = queue.message_delivery_report(pending[0].id).unwrap().unwrap();
        assert_eq!(report.pending_reason, Some(cas_store::PendingReason::SupersededStale));
        assert!(report.delivered_at.is_none());
    }
}

// app-test #[test]
pub fn stalled_nudge_lifecycle_routes_missing_episode_durably_and_ignores_other_prompts() {
    let root = tempfile::tempdir().unwrap();
    let cas_dir = crate::store::init_cas_dir(root.path()).unwrap();
    let mut prompt = crate::factory::director::Prompt {
        merge_ready: false, merge_alert: None,
        target: "worker".into(), text: "quiet".into(), stall_nudge_task: Some("cas-unknown".into()),
        retract_worker: None, retract_task: None, retract_epic: None,
        drop_if_worker_assigned: None, durable_retry: true,
    };
    let first = enqueue_stall_nudge_prompt(&cas_dir, "session", &prompt, None).unwrap().unwrap();
    assert_eq!(enqueue_stall_nudge_prompt(&cas_dir, "session", &prompt, None).unwrap(), Some(first));
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    assert_eq!(queue.queued_prompt(first).unwrap().unwrap().kind.as_deref(), Some("worker_stall_nudge"));
    prompt.stall_nudge_task = None;
    assert_eq!(enqueue_stall_nudge_prompt(&cas_dir, "session", &prompt, Some(chrono::Utc::now())).unwrap(), None);
    assert_eq!(queue.peek_all(10).unwrap().len(), 1);
}
