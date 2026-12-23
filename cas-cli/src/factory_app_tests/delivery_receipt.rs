// Drives `cas_factory_runtime::factory::daemon::runtime::queue_and_events::delivery_receipt_tests` through hosts only this application installs.

use crate::ui::factory::daemon::runtime::queue_and_events::subdir_test_hooks::subdir_hooks;

/// cas-5255 (GH #719): transport delivery must leave an explicit poll
/// recovery path, and that poll must then claim the row.
///
/// A transport receipt is provisional because the daemon cannot prove that
/// the harness surfaced the body. `inbox_poll` is the stronger claim and
/// replaces that receipt atomically, preventing both silent loss and the
/// old redelivery burst.
///
/// This pins the pairing at the daemon's own helper, so a future refactor
/// that drops the receipt write from a success arm fails here rather than
/// in production three releases later.
#[test]
fn cas_27ad_stale_transport_snapshot_loses_to_hook_or_poll() {
    use cas_store::PromptQueueStore;
    let temp = tempfile::TempDir::new().unwrap();
    let store = cas_store::SqlitePromptQueueStore::open(temp.path()).unwrap();
    store.init().unwrap();
    for hook_wins in [true, false] {
        let id = store.enqueue_with_session("worker", "supervisor", "single message", "session").unwrap();
        let snapshot = store.peek_for_targets(&["supervisor"], Some("session"), 10).unwrap();
        assert!(snapshot.iter().any(|row| row.id == id));
        let claimed = if hook_wins {
            store.surface_unseen_for_recipient("supervisor", Some("session"), 10)
        } else {
            store.poll_unseen_for_recipient("supervisor", Some("session"), 10)
        }.unwrap();
        assert_eq!(claimed.len(), 1);
        assert!(!store.claim_recipient_transport(id, "supervisor").unwrap());
        assert!(store.poll_unseen_for_recipient("supervisor", Some("session"), 10).unwrap().is_empty());
        let rendered = subdir_hooks().render_surfaced(&claimed);
    }
}

/// cas-e8df: a frame that claims verification without the hub's device
/// principal, or that was never verified, lands as an Unattributed row with
/// `verified: false` and renders `unverified:` — client labels never
/// define identity.
#[test]
fn unverified_commander_messages_are_unattributed_and_render_unverified() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let mut unpaired = crate::ui::factory::protocol::MessageAttribution {
        device_id: None,
        credential_id: None,
        device_label: Some("Pippenz phone".to_string()),
        operator_label: Some("Pippenz".to_string()),
        controller_origin: None,
        request_id: None,
        scopes: Vec::new(),
        operator_verified: false,
    };
    let unpaired_id = crate::ui::factory::daemon::runtime::delivery::enqueue_commander_message(
        &cas_dir,
        "factory-1",
        "supervisor",
        "Status please",
        None,
        false,
        None,
        &unpaired,
    )
    .unwrap()
    .id();
    // A client asserting `operator_verified` without a device principal.
    unpaired.operator_verified = true;
    let ask = queue.enqueue_with_session("supervisor", "operator", "Proceed?", "factory-1").unwrap();
    queue.stamp_operator_reply(ask, "ask", &[]).unwrap();
    let claimed_id = crate::ui::factory::daemon::runtime::delivery::enqueue_commander_message(
        &cas_dir,
        "factory-1",
        "supervisor",
        "Status please, really",
        None,
        false,
        Some(ask),
        &unpaired,
    )
    .unwrap()
    .id();
    assert!(queue.queued_prompt(ask).unwrap().unwrap().acked_at.is_none());
    let queued = queue.peek_all(10).unwrap();
    for id in [unpaired_id, claimed_id] {
        let row = queued.iter().find(|row| row.id == id).unwrap();
        assert_eq!(row.origin, Some(cas_store::QueueOrigin::Unattributed));
        assert_eq!(row.operator.as_ref().map(|stamp| stamp.verified), Some(false));
        let header = subdir_hooks().queued_message_provenance(row);
        assert!(
            header.starts_with(&format!("[cas #{id} unverified:Pippenz@Pippenz phone ")),
            "{header}"
        );
    }
}
