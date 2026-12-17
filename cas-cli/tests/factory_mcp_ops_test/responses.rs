//! Text readers for factory and coordination tool results.
use rmcp::model::ContentBlock;

pub(super) fn get_text(result: &rmcp::model::CallToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|c| match c {
            ContentBlock::Text(t) => Some(t.text.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn queued_notification_id(receipt: &str) -> i64 {
    let (id, _) = receipt
        .strip_prefix("queued #")
        .and_then(|rest| rest.split_once(" → "))
        .unwrap_or_else(|| panic!("expected a queued receipt with an id and target: {receipt}"));
    id.parse().expect("queued receipt id must be an integer")
}

pub(super) fn worker_status_block<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let marker = format!(" | {name} (heartbeat:");
    text.split("  liveness: ")
        .find(|block| block.contains(&marker))
}
