//! MCP tests from `crates/cas-mcp-server/src/tools/service/agent_search_system/message/provenance_tests.rs` that need the `cas` application.

use cas_store::{NotificationPriority, QueuedPrompt};

use crate::cli::coordination::message_test_hooks::MessageTestHooks;
use crate::mcp::tools::service::Application;
use crate::mcp::tools::service::agent_search_system::message::queued_message_provenance_at;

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
    const TEST: &str = "mcp_app_tests::message_provenance::delayed_messages_and_wakes_show_the_host_clock_cas_06eb";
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
