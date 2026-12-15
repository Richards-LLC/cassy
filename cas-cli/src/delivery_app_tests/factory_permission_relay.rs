//! `factory_permission_relay` through the `cas` application: request
//! excerpts are redacted, and inboxes locked and replaced, by the host.

use serde_json::{Value, json};

use crate::factory_permission_relay::*;

fn lead_row(worker: &str, request_id: &str, tool_use_id: &str, seconds_ago: i64) -> Value {
    let timestamp = (chrono::Utc::now() - chrono::Duration::seconds(seconds_ago))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    json!({
        "from": worker,
        "timestamp": timestamp,
        "color": "green",
        "msgV": 1,
        "msg_id": "keep-me",
        "type": "message",
        "read": false,
        "text": json!({
            "type": "permission_request",
            "request_id": request_id,
            "agent_id": worker,
            "tool_name": "Bash",
            "tool_use_id": tool_use_id,
            "description": "edit the journey",
            "input": {"command": "cd hub-web && python3 - <<'EOF'\nprint('x')\nEOF"},
            "permission_suggestions": [],
        })
        .to_string(),
    })
}

#[test]
fn unread_requests_parse_the_lead_inbox_and_skip_forged_senders() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let mut forged = lead_row("mallory", "perm-3", "toolu_3", 10);
    let text = forged["text"].as_str().unwrap().replace(
        "\"agent_id\":\"mallory\"",
        "\"agent_id\":\"happy-gazelle-77\"",
    );
    forged["text"] = json!(text);
    let mut answered = lead_row("happy-gazelle-77", "perm-2", "toolu_2", 50);
    answered["read"] = json!(true);
    let inbox = json!([
        lead_row("happy-gazelle-77", "perm-1", "toolu_1", 2656),
        answered,
        forged,
    ]);
    let requests = unread_requests(&inbox, chrono::Utc::now());
    assert_eq!(requests.len(), 1, "{requests:?}");
    let request = &requests[0];
    assert_eq!(request.request_id, "perm-1");
    assert_eq!(request.worker, "happy-gazelle-77");
    assert_eq!(request.tool_use_id.as_deref(), Some("toolu_1"));
    assert!(request.age_secs >= 2650, "{}", request.age_secs);
    assert!(
        request
            .command_excerpt
            .starts_with("cd hub-web && python3 - <<'EOF'")
    );
}

#[test]
fn answering_writes_a_lead_response_and_marks_the_request_read() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let config = tempfile::tempdir().unwrap();
    let lead = inbox_path(config.path(), "sess", TEAM_LEAD);
    std::fs::create_dir_all(lead.parent().unwrap()).unwrap();
    std::fs::write(
        &lead,
        json!([lead_row("w1", "perm-1", "toolu_1", 300)]).to_string(),
    )
    .unwrap();
    let request = pending_requests(config.path(), "sess").remove(0);

    answer_request(config.path(), "sess", &request, true, "").unwrap();

    let worker: Vec<Value> = serde_json::from_str(
        &std::fs::read_to_string(inbox_path(config.path(), "sess", "w1")).unwrap(),
    )
    .unwrap();
    assert_eq!(worker.len(), 1);
    assert_eq!(
        worker[0]["from"], TEAM_LEAD,
        "Claude only accepts the lead as sender"
    );
    assert_eq!(worker[0]["read"], false);
    let frame: Value = serde_json::from_str(worker[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(frame["type"], "permission_response");
    assert_eq!(frame["request_id"], "perm-1");
    assert_eq!(frame["subtype"], "success");
    assert_eq!(frame["tool_use_id"], "toolu_1");
    assert!(frame.get("approved_request").is_none());

    let lead_rows: Vec<Value> =
        serde_json::from_str(&std::fs::read_to_string(&lead).unwrap()).unwrap();
    assert_eq!(lead_rows[0]["read"], true);
    assert_eq!(lead_rows[0]["msg_id"], "keep-me", "unknown fields survive");
    assert!(pending_requests(config.path(), "sess").is_empty());
}
