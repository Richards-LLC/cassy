//! `operator_delivery` tests that need nothing from the `cas` application.

use cas_types::{Agent, AgentRole};
use crate::CasService;
use crate::tools::service::agent_search_system::message::response_text;
use crate::tools::service::AgentRequest;
use crate::test_env_guard::TestEnvGuard;

/// cas-e829: a supervisor with no session of its own cannot borrow the
/// answered row's session; the answer is refused rather than queued to a
/// session it was not sent from.
#[tokio::test(flavor = "current_thread")]
async fn sessionless_supervisor_answer_does_not_borrow_the_answered_session() {
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_ROLE", None),
        ("CAS_AGENT_NAME", None),
        ("CAS_FACTORY_SESSION", None),
        ("CAS_SUPERVISOR_NAME", None),
    ]);
    let temp = tempfile::tempdir().expect("temporary Cassy root");
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).expect("Cassy root");
    let agents = crate::store::open_agent_store(&cas_root).expect("agent store");
    let mut supervisor = Agent::new("supervisor-id".to_string(), "supervisor".to_string());
    supervisor.role = AgentRole::Supervisor;
    supervisor.factory_session = None;
    agents.register(&supervisor).expect("register supervisor");

    let queue = crate::store::open_prompt_queue_store(&cas_root).expect("prompt queue");
    let asked = queue
        .enqueue_urgent_with_outcome(
            "commander:Daniel@phone-7",
            "supervisor",
            "Status?",
            Some("factory-elsewhere"),
            Some("status"),
            Some(cas_store::NotificationPriority::Normal),
            false,
            Some(&cas_store::QueueOrigin::PairedDevice {
                device_id: "phone-7".to_string(),
            }),
        )
        .expect("queue Commander message")
        .id();

    let core = crate::CasCore::with_daemon(cas_root.clone(), None, None);
    core.set_agent_id_for_testing(supervisor.id);
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let request: AgentRequest = serde_json::from_value(serde_json::json!({
        "action": "message",
        "target": "operator",
        "in_reply_to": asked,
        "summary": "status",
        "message": "All green.",
    }))
    .expect("operator reply request");
    let error = service
        .message_send(request)
        .await
        .expect_err("a sessionless answer is refused");

    assert!(
        queue
            .peek_operator_replies("factory-elsewhere", 10)
            .expect("answered session replies")
            .is_empty()
    );
}

/// cas-207e: an ask with a deadline and a default schedules the
/// supervisor's proceed wake; half a deadline is refused before any write.
#[tokio::test(flavor = "current_thread")]
async fn operator_ask_with_deadline_schedules_the_proceed_wake_cas_207e() {
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_ROLE", None),
        ("CAS_AGENT_NAME", None),
        ("CAS_FACTORY_SESSION", None),
        ("CAS_SUPERVISOR_NAME", None),
    ]);
    let temp = tempfile::tempdir().expect("temporary Cassy root");
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).expect("Cassy root");
    let agents = crate::store::open_agent_store(&cas_root).expect("agent store");
    let mut supervisor = Agent::new("supervisor-id".to_string(), "supervisor".to_string());
    supervisor.role = AgentRole::Supervisor;
    supervisor.factory_session = Some("factory-ask-deadline".to_string());
    agents.register(&supervisor).expect("register supervisor");
    let core = crate::CasCore::with_daemon(cas_root.clone(), None, None);
    core.set_agent_id_for_testing(supervisor.id);
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    let ask = |extra: serde_json::Value| -> AgentRequest {
        let mut request = serde_json::json!({
            "action": "message",
            "target": "operator",
            "kind": "ask",
            "summary": "approve the cut",
            "message": "Cut 3.54 now?",
        });
        request
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        serde_json::from_value(request).expect("operator ask request")
    };

    let refused = service
        .message_send(ask(serde_json::json!({ "remind_delay_secs": 900 })))
        .await
        .expect_err("a deadline without a default is refused");
    assert!(refused.message.contains("remind_message"), "{refused:?}");

    let default_instruction = "cut 3.54 from release-flow/d-354";
    let response = response_text(
        service
            .message_send(ask(serde_json::json!({
                "remind_delay_secs": 900,
                "remind_message": default_instruction,
            })))
            .await
            .expect("ask with a deadline queues"),
    );

    let reminders = crate::store::open_reminder_store(&cas_root)
        .expect("reminder store")
        .list_pending("supervisor-id")
        .expect("pending reminders");
    assert_eq!(reminders.len(), 1);
    let reminder = &reminders[0];
    assert_eq!(reminder.trigger_type, cas_store::ReminderTriggerType::Time);
    assert!(reminder.message.contains(default_instruction));
    assert!(
        reminder
            .trigger_filter
            .as_ref()
            .is_some_and(|f| f.get("operator_ask").is_some())
    );
    let due_in = reminder.trigger_at.unwrap() - chrono::Utc::now();
    assert!(
        due_in > chrono::Duration::seconds(890) && due_in <= chrono::Duration::seconds(900)
    );
}
