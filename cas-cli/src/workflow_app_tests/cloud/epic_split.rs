//! `cloud::epic_split` through the `cas` application: the split list
//! truncates reasons with the application's text helper.

use crate::cloud::epic_split::*;
use cas_store::{EpicSplit, SplitDirection, SplitState};
use chrono::Utc;

#[test]
fn the_split_list_fits_the_peers_view_width() {
    let now = Utc::now();
    let many: Vec<String> = (0..12).map(|i| format!("cas-{i:04x}")).collect();
    let split = EpicSplit {
        id: "split-0a1b2c3d".into(),
        epic_id: "cas-e100".into(),
        local_agent_id: "a".into(),
        peer_agent_id: "b".into(),
        peer_name: "a-rather-long-supervisor-name".into(),
        peer_machine: "a-long-hostname.example.internal".into(),
        direction: SplitDirection::Outgoing,
        mine: many.clone(),
        theirs: many,
        state: SplitState::Cancelled,
        reason: Some("the operator reassigned this supervisor to another epic for the rest of the week".into()),
        message_id: None,
        expires_at: now,
        created_at: now,
        decided_at: Some(now),
        decided_by: None,
        cleanup_pending: false,
        expiry_notice_pending: false,
    };
    let text = render_split_list(&[split], now);
    assert!(text.starts_with("Epic splits:\n  split-0a1b2c3d [cancelled, outgoing] epic cas-e100\n"), "{text}");
    for line in text.lines() {
        assert!(line.chars().count() <= 72, "{line:?} is {} columns", line.chars().count());
    }
    assert!(text.contains("    mine cas-0000,"), "{text}");
    assert!(text.contains("    theirs cas-0000,"), "{text}");
    assert!(render_split_list(&[], now).is_empty());
}
