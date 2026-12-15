use super::queued_message_provenance_at;
use crate::mcp::tools::service::Application;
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

/// cas-06eb: an old reminder, wake or peer row needs the clock at render,
/// not its enqueue time or an inferred elapsed number of turns.
#[test]
fn delayed_messages_and_wakes_show_the_host_clock_cas_06eb() {
    const TEST: &str = "mcp::tools::service::agent_search_system::message::provenance_tests::delayed_messages_and_wakes_show_the_host_clock_cas_06eb";
    const CHILD: &str = "CAS_CLOCK_TEST_CHILD";
    let Ok(zone) = std::env::var(CHILD) else {
        for zone in ["America/New_York", "UTC"] {
            let output = crate::bounded_process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST, "--nocapture"])
                .env(CHILD, zone)
                .env("TZ", zone)
                .output()
                .unwrap();
            assert!(output.status.success(), "{zone}: {}\n{}",
                String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            crate::test_child::assert_passed(&String::from_utf8_lossy(&output.stdout), TEST);
        }
        return;
    };
    let cases = if zone == "America/New_York" {
        vec![
            ("2026-11-06T11:36:00Z", "6:36 AM ET"),
            ("2026-07-06T10:36:00Z", "6:36 AM ET"),
            ("2026-11-06T17:00:00Z", "12:00 PM ET"),
            ("2026-11-07T05:00:00Z", "12:00 AM ET"),
            ("2026-11-01T05:30:00Z", "1:30 AM ET"),
            ("2026-11-01T06:30:00Z", "1:30 AM ET"),
        ]
    } else {
        vec![("2026-11-06T11:36:00Z", "11:36 AM UTC")]
    };
    for (instant, expected) in cases {
        let now = chrono::DateTime::parse_from_rfc3339(instant).unwrap().with_timezone(&chrono::Utc);
        let mut row = commander_row(Some(cas_store::QueueOrigin::PairedDevice { device_id: "dev".into() }));
        row.created_at = now - chrono::Duration::minutes(5);
        for source in [
            "commander:Daniel@iphone-15",
            "supervisor",
            "director",
            "reminder",
            "peer",
        ] {
            row.source = source.into();
            let rendered = queued_message_provenance_at(&row, now);
            assert!(rendered.contains("300s first]"), "identity/age/delivery lost: {rendered}");
            assert!(rendered.ends_with(&format!("[{expected}]")), "{source}: {rendered}");
        }
        row.processed_at = Some(now);
        let replay = queued_message_provenance_at(&row, now);
        assert!(replay.contains("300s replay]"), "{replay}");
        assert!(replay.ends_with(&format!("[{expected}]")), "{replay}");
        use crate::cloud::peer_mailbox::{PeerEnvelope, PeerScope, render_envelope};
        row.origin = Some(cas_store::QueueOrigin::Daemon);
        row.prompt = render_envelope(&PeerEnvelope {
            id: "pm_clock".into(), sender_name: "peer-supervisor".into(),
            sender_agent_id: "remote".into(), machine: "soundwave".into(),
            session: None, repo: "repo".into(), in_reply_to: None,
            kind: None, scope: PeerScope::Project, user: None,
        });
        let peer = queued_message_provenance_at(&row, now);
        assert!(peer.contains("peer-supervisor peer-supervisor@soundwave via-cloud 300s replay]"), "{peer}");
        assert!(peer.ends_with(&format!("[{expected}]")), "{peer}");
        for id in [Some(row.id), None] {
            let wake = Application::pointer_wake_payload_at("supervisor", id, now);
            assert!(wake.ends_with(&format!("[{expected}]")), "{wake}");
            assert_eq!(wake.lines().count(), 1);
        }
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
