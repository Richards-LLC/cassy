use super::queued_message_provenance_at;
use cas_store::{NotificationPriority, QueuedPrompt};

#[test]
fn provenance_marks_only_rows_past_the_operational_freshness_window() {
    let row = QueuedPrompt {
        reference_only: false,
        id: 74,
        source: "director".to_string(),
        target: "worker-1".to_string(),
        prompt: "assignment".to_string(),
        created_at: chrono::DateTime::parse_from_rfc3339("2026-08-18T20:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc),
        processed_at: None,
        factory_session: Some("factory-1".to_string()),
        summary: Some("Assigned task: cas-test".to_string()),
        priority: NotificationPriority::Normal,
        acked_at: None,
        urgent: false,
        origin: None,
        operator: None,
        recipient_device_id: None,
        kind: None,
        attachments: Vec::new(),
    };
    let observed_at = row.created_at + chrono::Duration::seconds(299);
    let provenance = queued_message_provenance_at(&row, observed_at);
    assert!(provenance.contains("299s"));
    assert!(provenance.contains("spawn-boilerplate"));
    assert!(provenance.contains("first"));
}

fn commander_row(origin: Option<cas_store::QueueOrigin>) -> QueuedPrompt {
    QueuedPrompt {
        reference_only: false,
        id: 75,
        source: "commander:Daniel@iphone-15".to_string(),
        target: "supervisor".to_string(),
        prompt: "Status please".to_string(),
        created_at: chrono::DateTime::parse_from_rfc3339("2026-09-10T16:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc),
        processed_at: None,
        factory_session: Some("factory-1".to_string()),
        summary: None,
        priority: NotificationPriority::High,
        acked_at: None,
        urgent: false,
        origin,
        operator: None,
        recipient_device_id: None,
        kind: None,
        attachments: Vec::new(),
    }
}

/// cas-7f81: a hub-stamped paired device renders as the operator class —
/// the one header the skills treat as user authority.
#[test]
fn verified_commander_rows_render_the_operator_header() {
    let row = commander_row(Some(cas_store::QueueOrigin::PairedDevice {
        device_id: "dev-42".into(),
    }));
    let observed_at = row.created_at + chrono::Duration::seconds(4);
    assert!(queued_message_provenance_at(&row, observed_at).starts_with("[cas #75 operator Daniel@iphone-15 verified 4s first]"));
    let mut replayed = row.clone();
    replayed.processed_at = Some(observed_at);
    assert!(queued_message_provenance_at(&replayed, observed_at).contains("4s replay]"));
}

/// cas-7f81: the `commander:` label alone never verifies. Unstamped,
/// unattributed, and even registered-agent stamps all render unverified —
/// only a paired-device stamp is the operator.
#[test]
fn commander_rows_without_a_device_stamp_render_unverified() {
    for origin in [
        None,
        Some(cas_store::QueueOrigin::Unattributed),
        Some(cas_store::QueueOrigin::Daemon),
        Some(cas_store::QueueOrigin::RegisteredAgent {
            agent_id: "agent-1".into(),
        }),
    ] {
        let row = commander_row(origin.clone());
        let observed_at = row.created_at + chrono::Duration::seconds(9);
        assert!(
            queued_message_provenance_at(&row, observed_at).starts_with("[cas #75 unverified:Daniel@iphone-15 9s first]"),
            "origin {origin:?} must not verify"
        );
    }
    let mut agent = commander_row(None);
    agent.source = "supervisor".into();
    assert_eq!(super::operator_class(&agent), None);
    assert!(queued_message_provenance_at(&agent, agent.created_at).contains("supervisor-authored"));
}

/// cas-e8df: once the daemon stamps the operator columns, the header
/// names the credential record, not the `commander:` label — so a label
/// that disagrees with the stamp cannot rename the operator.
#[test]
fn stamped_rows_take_operator_and_device_from_the_columns() {
    let mut row = commander_row(Some(cas_store::QueueOrigin::PairedDevice {
        device_id: "dev-42".into(),
    }));
    row.source = "commander:Mallory@spoofed".into();
    row.operator = Some(cas_store::OperatorStamp {
        operator: "Daniel".into(),
        device_id: "dev-42".into(),
        device_label: "iphone-15".into(),
        scopes: vec!["message:send".into()],
        verified: true,
    });
    assert!(queued_message_provenance_at(&row, row.created_at).starts_with("[cas #75 operator Daniel@iphone-15 verified 0s first]"));
    // An unverified stamp never upgrades an unattributed row.
    let mut unverified = commander_row(Some(cas_store::QueueOrigin::Unattributed));
    unverified.operator = Some(cas_store::OperatorStamp {
        operator: "Daniel".into(),
        device_id: String::new(),
        device_label: "phone".into(),
        scopes: Vec::new(),
        verified: false,
    });
    assert!(queued_message_provenance_at(&unverified, unverified.created_at).starts_with("[cas #75 unverified:Daniel@iphone-15 0s first]"));
    let mut agent = commander_row(None);
    agent.source = "supervisor".into();
    assert_eq!(super::operator_class(&agent), None);
    assert!(queued_message_provenance_at(&agent, agent.created_at).contains("supervisor-authored"));
}

/// The reported defect (GH #168): the emitter wrote to `supervisor_queue`
/// only, so 2,044 critical death alerts never entered a supervisor turn.
#[test]
fn a_death_lands_on_the_prompt_path_with_wake_semantics() {
    let fixture = cas_observe::test_support::Fixture::new();
    let worker = fixture.dead_worker("lost-worker", 900);
    fixture.emit(&worker);

    let relays = fixture.prompt_relays();
    assert_eq!(relays.len(), 1, "one death, one prompt relay: {relays:?}");
    let relay = &relays[0];
    assert_eq!(relay.target, "supervisor");
    assert!(
        super::is_lifecycle_wake_source(&relay.source),
        "the relay must be wake-eligible or it neither wakes an idle supervisor nor \
         surfaces as a lost relay. source={}",
        relay.source
    );
    // `is_dead_worker_source` drops rows sourced from a dead worker's name.
    assert!(!relay.source.contains(&worker.name));
    let envelope = crate::prompt_revalidation::parse_worker_died_envelope(&relay.prompt)
        .expect("the daemon must be able to classify what we wrote");
    assert_eq!(envelope.worker_name, "lost-worker");
    assert!(relay.prompt.contains("cas-held1"));
}
