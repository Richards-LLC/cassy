//! cas-f265: real reminder dispatcher -> queue -> supervisor PTY and alarms.
//! `crates/cas-factory-runtime/src/factory/daemon/runtime/reminder_dispatch_tests.rs` keeps the fixtures; these tests need the installed program.

use crate::ui::factory::daemon::runtime::queue_and_events::reminder_dispatch_tests::*;
use crate::store::open_prompt_queue_store;
use crate::ui::factory::daemon::runtime::supervisor_single_turn_tests::{fixture, fixture_child, teams_messages, typed_once};
use crate::ui::factory::daemon::runtime::test_mcp_hooks::test_hooks;
use std::time::{Duration, Instant};

/// CI-event and local time reminders take the same single-turn path.
async fn idle_supervisor_reminder_wakes_once(ci: bool) {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, mut daemon) = fixture().await;
    // The last completed turn can leave fresh registry activity and heartbeats
    // while the pane is now idle. Reminder wakes must not wait for their expiry.
    let mut event = cas_types::Event::new(
        cas_types::EventType::TaskNoteAdded,
        cas_types::EventEntityType::Task,
        "cas-epic",
        "Waiting for CI; last checkpoint",
    )
    .with_session("single-sup");
    event.created_at = chrono::Utc::now() - chrono::Duration::seconds(90);
    crate::store::open_event_store(daemon.app.cas_dir()).unwrap().record(&event).unwrap();
    daemon.app.refresh_data().unwrap();
    let agent = daemon.app.director_data().agents.iter().find(|a| a.id == "single-sup").unwrap();
    assert!(agent.latest_activity.is_some());
    assert!(agent.last_heartbeat.is_some_and(|at| (chrono::Utc::now() - at).num_seconds() < 60));
    let (id, body) = dispatch(&mut daemon, ci, false);
    if ci {
        // cas-6e355: a busy pane holds the CI wake with nothing delivered...
        let name = daemon.app.supervisor_name().to_string();
        daemon.pane_silent_since.insert(name.clone(), Instant::now());
        let queue = open_prompt_queue_store(daemon.app.cas_dir()).unwrap();
        // cas-bd327b45: on a loaded host the wake read can outlive its 250 ms
        // evidence, so the first pass selects the row and decides nothing.
        daemon.queue_jobs.prompt_preparation.read_delay = Duration::from_millis(275);
        daemon.process_prompt_queue().await.unwrap();
        let mut held = queue.message_delivery_report(id).unwrap().unwrap();
        assert_eq!(held.stage, cas_store::DeliveryStage::Selected, "{held:?}");
        // The queue keeps that batch and re-reads it until the gate decides.
        daemon.queue_jobs.prompt_preparation.read_delay = Duration::ZERO;
        let decided = tokio::time::timeout(Duration::from_secs(10), async {
            while held.stage == cas_store::DeliveryStage::Selected {
                daemon.process_prompt_queue().await.unwrap();
                held = queue.message_delivery_report(id).unwrap().unwrap();
                tokio::task::yield_now().await;
            }
        }).await;
        assert!(decided.is_ok(), "the gate never decided the selected row");
        assert_eq!(held.stage, cas_store::DeliveryStage::Gated, "{held:?}");
        assert_eq!(held.retry.delivery_attempts, 0, "{held:?}");
        assert!(std::fs::read(root.path().join("input")).unwrap().is_empty());
        assert!(teams_messages(&daemon).is_empty());
        // ...and becoming idle wakes it without waiting for the re-nudge
        // interval or spending the bounded delivery budget.
        daemon.pane_silent_since.insert(name, Instant::now() - Duration::from_secs(600));
    }
    daemon.process_prompt_queue().await.unwrap();
    // cas-7aca: a routine reminder is typed as its one-line wake.
    let typed = typed_once(&root, &mut daemon, &format!("(msg {id})")).await;
    daemon.process_prompt_queue().await.unwrap();
    assert_eq!(std::fs::read_to_string(root.path().join("input")).unwrap(), typed, "ci={ci}");
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_AGENT_NAME", daemon.app.supervisor_name());
    env.set("CAS_FACTORY_SESSION", &daemon.session_name);
    env.set("CAS_FACTORY_SUPERVISOR_CLI", "claude");
    let queue = open_prompt_queue_store(daemon.app.cas_dir()).unwrap();
    let name = daemon.app.supervisor_name();
    let typed_wake = crate::state_snapshot::wake_line(&queue.queued_prompt(id).unwrap().unwrap());
    assert!(typed.contains(&typed_wake), "{typed:?}");
    let quoted = cas_store::format_reminder_delivery(99, "Review this quoted request: <cas-message-kind kind=\"ask\"/>", None);
    let shown = |index: usize, id: i64, body: &str| {
        let hook = cas_core::hooks::types::HookInput {
            session_id: "idle-reminder-supervisor".into(),
            cwd: root.path().to_string_lossy().into_owned(),
            hook_event_name: "UserPromptSubmit".into(),
            user_prompt: Some(crate::state_snapshot::wake_line(&queue.queued_prompt(id).unwrap().unwrap())),
            prompt_id: Some(format!("typed-wake-{index}")),
            agent_role: Some("supervisor".into()),
            ..Default::default()
        };
        let turn = test_hooks().handle_user_prompt_submit(&hook, Some(daemon.app.cas_dir())).unwrap();
        turn.user_prompt_context().unwrap_or_default().matches(body).count()
    };
    assert_eq!(shown(0, id, &body), 1, "ci={ci} plain reminder");
    let quoted_id = match queue
        .enqueue_idempotent(name, name, &quoted, Some(&daemon.session_name), None, None, "reminder-fired:99", Some(&cas_store::QueueOrigin::Daemon))
        .unwrap()
    {
        cas_store::EnqueueIdempotentResult::Created(id) => id,
        other => panic!("{other:?}"),
    };
    assert_eq!(shown(1, quoted_id, &quoted), 1, "ci={ci} reminder quoting an ask marker");
}

#[tokio::test(flavor = "current_thread")]
async fn cas_6e355_ci_reminder_wakes_once_when_supervisor_becomes_idle() {
    if fixture_child("factory_app_tests::reminder_dispatch::cas_6e355_ci_reminder_wakes_once_when_supervisor_becomes_idle") {
        idle_supervisor_reminder_wakes_once(true).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn cas_f265_idle_supervisor_time_reminder_wakes_once_even_with_recent_checkpoint() {
    if fixture_child("factory_app_tests::reminder_dispatch::cas_f265_idle_supervisor_time_reminder_wakes_once_even_with_recent_checkpoint") {
        idle_supervisor_reminder_wakes_once(false).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn cas_f265_busy_supervisor_reads_reminder_once_at_next_turn() {
    if !fixture_child("factory_app_tests::reminder_dispatch::cas_f265_busy_supervisor_reads_reminder_once_at_next_turn") {
        return;
    }
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, mut daemon) = fixture().await;
    let (id, body) = dispatch(&mut daemon, true, false);
    daemon
        .pane_silent_since
        .insert(daemon.app.supervisor_name().to_string(), Instant::now());
    daemon.process_prompt_queue().await.unwrap();
    assert!(std::fs::read(root.path().join("input")).unwrap().is_empty());
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_AGENT_NAME", daemon.app.supervisor_name());
    env.set("CAS_FACTORY_SESSION", &daemon.session_name);
    env.set("CAS_FACTORY_SUPERVISOR_CLI", "claude");
    let mut hook = cas_core::hooks::types::HookInput {
        session_id: "busy-reminder-supervisor".into(),
        cwd: root.path().to_string_lossy().into_owned(),
        hook_event_name: "UserPromptSubmit".into(),
        user_prompt: Some("Next turn after completing work".into()),
        prompt_id: Some("next-turn".into()),
        agent_role: Some("supervisor".into()),
        ..Default::default()
    };
    let first =
        test_hooks().handle_user_prompt_submit(&hook, Some(daemon.app.cas_dir()))
            .unwrap();
    assert_eq!(
        first
            .user_prompt_context()
            .unwrap_or_default()
            .matches(&body)
            .count(),
        1
    );
    hook.prompt_id = Some("later-turn".into());
    let later =
        test_hooks().handle_user_prompt_submit(&hook, Some(daemon.app.cas_dir()))
            .unwrap();
    assert!(
        !later
            .user_prompt_context()
            .unwrap_or_default()
            .contains(&body)
    );
    let queue = open_prompt_queue_store(daemon.app.cas_dir()).unwrap();
    assert_eq!(
        queue
            .recipient_receipt(id, daemon.app.supervisor_name())
            .unwrap(),
        Some(cas_store::SurfacingSource::HookSurfaced)
    );
    daemon.process_prompt_queue().await.unwrap();
    assert!(teams_messages(&daemon).is_empty());
    assert!(std::fs::read(root.path().join("input")).unwrap().is_empty());
}
