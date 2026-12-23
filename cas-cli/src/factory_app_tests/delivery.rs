// Drives `cas_factory_runtime::factory::daemon::runtime::delivery` through hosts only this application installs.

use crate::ui::factory::daemon::runtime::delivery::tests::*;
use crate::ui::factory::daemon::runtime::delivery::*;
use cas_mux::SupervisorCli;
use cas_notices::director_prompt::DirectorPromptContext;
use cas_store::PromptQueueStore;
use crate::ui::factory::daemon::runtime::queue_and_events::subdir_test_hooks::subdir_hooks;

/// cas-8cbe: the screenshot's two floods — a task_started relay and a
/// peer copy — reach a pane-typed supervisor as two-line cards that keep
/// the id and the command that reads the row whole.
#[test]
fn routine_supervisor_rows_become_cards_with_their_read_command() {
    let worker = cas_store::QueueOrigin::RegisteredAgent { agent_id: "a-1".into() };
    let started = supervisor_row(
        4196665,
        "lifecycle:19821",
        &lifecycle_body("task_started", "in_progress"),
        cas_store::QueueOrigin::Daemon,
    );
    let started_card = compact_routine_supervisor_body(&started).unwrap();
    assert!(started_card.contains(&started.id.to_string()));
    assert!(started_card.contains("cas-f9b7"));
    assert!(started_card.lines().count() <= 4);
    assert!(
        subdir_hooks().queued_message_provenance(&started).contains(" lifecycle-relay "),
        "a CAS progress relay is not agent-authored"
    );
    let body = "cas-f9b7 assesses Accounting retained dependencies read-only alongside\n\
                    rocketship invalid_json_nul repair. I will not mutate Accounting stores.";
    let copy = cas_workflow::mail_text::peer_copy_text(
        "tender-phoenix-59",
        "swift-panther-65",
        body,
    );
    let (_temp, queue) = peer_queue();
    let ids = queue
        .enqueue_worker_peer_with_supervisor_copy(
            "tender-phoenix-59",
            "swift-panther-65",
            "true-leopard-45",
            body,
            &copy,
            "factory-1",
            Some("collision warning"),
            None,
            false,
            Some(&worker),
        )
        .unwrap();
    let mut peer = queue.queued_prompt(ids.supervisor_copy_id).unwrap().unwrap();
    peer.id = 4196667;
    assert!(compact_routine_supervisor_body(&peer).is_none());
    let named = queue.poll_named_for_recipient("true-leopard-45", Some("factory-1"), &[ids.supervisor_copy_id]).unwrap();
    assert_eq!(named.len(), 1);
    assert_eq!(named[0].prompt, copy);
}

/// cas-cdf9: the PTY wake is registered against the REAL notification id.
/// It used to pass `None`, so `delivery_provenance::register` synthesised a
/// timestamp id and nothing downstream could tie the typed turn back to the
/// row it came from.
#[test]
fn pty_wake_provenance_carries_the_real_notification_id() {
    let temp = tempfile::TempDir::new().expect("temp cas root");
    let payload = prepare_pty_machine_delivery(
        temp.path(),
        "rapid-leopard-25",
        SupervisorCli::Claude,
        "supervisor",
        &pointer_wake_payload("supervisor", Some(24535)),
        Some(24535),
    );

    let provenance = subdir_hooks().consume_provenance(
        temp.path(),
        "rapid-leopard-25",
        &payload,
    )
    .expect("the wake must register provenance the hook can consume");
    assert_eq!(
        provenance.notification_id, 24535,
        "a synthesised id cannot be traced back to the queued row"
    );
}
