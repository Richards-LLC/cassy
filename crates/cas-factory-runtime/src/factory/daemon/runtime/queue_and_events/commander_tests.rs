use cas_store::DeliveryStage;
use cas_types::Task;
use std::sync::Arc;
use std::time::Duration;

/// cas-e829: a relay-watchdog alert reaches Commander as a notice that
/// names the relay it is about and whether that relay has since been
/// seen; a supervisor turn carries no notice.
#[test]
pub fn operator_notices_mark_daemon_alerts_and_follow_their_relay() {
    let temp = tempfile::TempDir::new().unwrap();
    let store = cas_store::SqlitePromptQueueStore::open(temp.path()).unwrap();
    cas_store::PromptQueueStore::init(&store).unwrap();
    let queue: &dyn cas_store::PromptQueueStore = &store;
    let payload = r#"{"schema_version":2,"reply_to":null,"message":"m","summary":"s","device_id":"*","kind":"blocker","attachments":[]}"#;
    let relay = queue
        .enqueue_with_session("lifecycle-wake:worker-died:9", "supervisor", "worker died", "acct-52")
        .unwrap();
    let cas_store::EnqueueIdempotentResult::Created(alert) = queue
        .enqueue_idempotent(
            "relay-watchdog",
            "operator",
            payload,
            Some("acct-52"),
            Some("s"),
            None,
            &format!("{}{relay}", cas_store::RELAY_OPERATOR_ESCALATION_DEDUPE_PREFIX),
            Some(&cas_store::QueueOrigin::Daemon),
        )
        .unwrap()
    else {
        panic!("alert not created");
    };
    let reply = queue
        .enqueue_urgent_with_outcome("supervisor", "operator", payload, Some("acct-52"), None, None, false, Some(&cas_store::QueueOrigin::Daemon))
        .unwrap()
        .id();
    let rows: Vec<_> = [alert, reply]
        .into_iter()
        .map(|id| queue.queued_prompt(id).unwrap().unwrap())
        .collect();
    let notices = super::commander::operator_notices(queue, "acct-52", &rows);
    assert_eq!(
        notices.get(&alert),
        Some(&crate::factory::OperatorNotice {
            source: "relay-watchdog".into(),
            subject: Some(relay),
            resolved: false,
        })
    );
    assert!(!notices.contains_key(&reply));
    queue.mark_transport_delivered(relay).unwrap();
    assert!(super::commander::operator_notices(queue, "acct-52", &rows)[&alert].resolved);
    let (_, replies) = super::commander::commander_history_turns(queue, rows, "acct-52", &notices).unwrap();
    assert_eq!(replies.iter().filter(|reply| reply.notice.is_some()).count(), 1);
}

/// cas-55a4: an earlier-session row keeps the session it was written in,
/// and a row with no session never borrows the session asking for history.
#[test]
pub fn commander_history_turns_keep_each_rows_own_session() {
    let temp = tempfile::TempDir::new().unwrap();
    let store = cas_store::SqlitePromptQueueStore::open(temp.path()).unwrap();
    cas_store::PromptQueueStore::init(&store).unwrap();
    let reply = |message: &str| {
        format!(
            r#"{{"schema_version":2,"reply_to":null,"message":"{message}","summary":"","device_id":"*","kind":"status","attachments":[]}}"#
        )
    };
    let queue: &dyn cas_store::PromptQueueStore = &store;
    queue
        .enqueue_with_session("supervisor", "operator", &reply("old"), "acct-wise-lion-31")
        .unwrap();
    // A legacy row written before the store required a session
    // (cas-e829 refuses new ones), seeded directly.
    rusqlite::Connection::open(temp.path().join("cas.db"))
        .unwrap()
        .execute(
            "INSERT INTO prompt_queue (source, target, prompt, created_at)
                 VALUES ('relay-watchdog', 'operator', ?1, ?2)",
            rusqlite::params![reply("unbound"), chrono::Utc::now().to_rfc3339()],
        )
        .unwrap();
    queue
        .record_terminal_operator_turn("acct-wise-lion-31", "typed")
        .unwrap();
    let mut rows = queue
        .earlier_session_history("acct-rapid-gazelle-52", "phone", 10)
        .unwrap();
    rows.reverse();
    let (messages, replies) =
        super::commander::commander_history_turns(queue, rows, "", &std::collections::HashMap::new()).unwrap();
    assert_eq!(
        replies
            .iter()
            .map(|reply| (reply.message.as_str(), reply.session.as_str()))
            .collect::<Vec<_>>(),
        vec![("old", "acct-wise-lion-31"), ("unbound", "")]
    );
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].session, "acct-wise-lion-31");
    assert_eq!(messages[0].operator_label.as_deref(), Some("Terminal"));
}

pub fn answer_ask(root: &std::path::Path, session: &str, ask: i64, text: &str) {
    super::super::delivery::enqueue_commander_message(
        root, session, "supervisor", text, None, false, Some(ask),
        &crate::factory::MessageAttribution { operator_verified: true, device_id: Some("phone".into()),
            credential_id: Some("fixture".into()), ..Default::default() },
    ).unwrap();
}
