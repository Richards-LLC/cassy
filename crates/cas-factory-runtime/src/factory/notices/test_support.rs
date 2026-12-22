//! Inbox fixtures shared by these tests and the daemon's.

/// Write one native `SendMessage` inbox file under `team_dir`.
pub fn write_native_rows(team_dir: &std::path::Path, inbox: &str, rows: serde_json::Value) {
    std::fs::write(
        team_dir.join("inboxes").join(format!("{inbox}.json")),
        serde_json::to_string_pretty(&rows).expect("serialize"),
    )
    .expect("write inbox");
}

/// Every row of one inbox file under `team_dir`.
pub fn read_rows(team_dir: &std::path::Path, inbox: &str) -> Vec<serde_json::Value> {
    let content =
        std::fs::read_to_string(team_dir.join("inboxes").join(format!("{inbox}.json")))
            .expect("read inbox");
    serde_json::from_str(&content).expect("parse inbox")
}

/// A row as Claude Code's own `SendMessage` writes it.
pub fn native_row(from: &str, text: &str, read: bool) -> serde_json::Value {
    serde_json::json!({
        "from": from,
        "text": text,
        "summary": "s",
        "timestamp": "2026-08-08T01:05:35.531Z",
        "color": "magenta",
        "msgV": 1,
        "msg_id": "f73987b4-7acb-41a9-91b2-47acd433f109",
        "type": "message",
        "read": read,
    })
}
