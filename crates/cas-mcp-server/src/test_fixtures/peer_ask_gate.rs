//! Fixtures shared by `mcp_tests::peer_ask_gate` and `cas-cli/src/delivery_app_tests/peer_ask_gate.rs`.


pub fn sent_ask(conn: &rusqlite::Connection, cloud_id: &str, body: &str) {
    sent_ask_from(conn, "sup-soundwave", cloud_id, body);
}

pub fn sent_ask_from(conn: &rusqlite::Connection, sender: &str, cloud_id: &str, body: &str) {
    sent_message_from(conn, sender, cloud_id, body, Some("ask"));
}

pub fn sent_message_from(conn: &rusqlite::Connection, sender: &str, cloud_id: &str, body: &str, kind: Option<&str>) {
    let payload = serde_json::json!({
        "body": crate::cloud::peer_mailbox::attach_message_intent(body, kind, false).unwrap(),
        "recipient_agent_id": "p",
    });
    conn.execute(
        "INSERT INTO peer_message_outbox (sender_agent_id, sender_name, recipient, payload, state, created_at, next_attempt_at, cloud_id)
         VALUES (?3, 'cosmic-shark-29', 'lively-cheetah-57@prowl', ?1, 'sent', strftime('%s','now') - 60, 0, ?2)",
        rusqlite::params![payload.to_string(), cloud_id, sender],
    )
    .unwrap();
}

pub fn fixture() -> (crate::test_env_guard::TestEnvGuard, tempfile::TempDir, std::path::PathBuf, rusqlite::Connection) {
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    crate::store::open_prompt_queue_store(&root).unwrap();
    let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    (env, temp, root, conn)
}
