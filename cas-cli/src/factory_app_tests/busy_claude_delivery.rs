//! cas-a1ed: a supervisor message to a busy Claude Teams worker.
//!
//! The pane-silence gate decides only whether the daemon types a PTY nudge.
//! The Teams inbox write, and the row's visibility at the worker's next tool
//! boundary, must not wait on it.
// Drives `cas_factory_runtime::factory::daemon::runtime::busy_claude_delivery_tests` through hosts only this application installs.

use crate::ui::factory::daemon::runtime::busy_claude_delivery_tests::*;
use cas_store::PromptQueueStore;
use crate::ui::factory::daemon::runtime::test_mcp_hooks::test_hooks;
use std::time::Duration;

/// cas-d5ab (communication contract v2, P1.6): a send to a busy recipient
/// returns the deferral reason in one line, through the real daemon's stamps.
/// In session cassy-swift-gazelle-77, 102 of 183 supervisor→worker messages
/// were deferred within 0.05 s of the send, yet every send result read
/// "queued … (enqueued)".
#[tokio::test(flavor = "current_thread")]
async fn ct2_p1_send_returns_named_outcome() {
    use rmcp::handler::server::wrapper::Parameters;
    let mut factory = BusyWorkerFactory::new(&[
        ("CAS_AGENT_ROLE", Some("supervisor")),
        ("CAS_AGENT_NAME", Some("supervisor")),
        ("CAS_FACTORY_SESSION", Some(SESSION)),
    ])
    .await;
    factory.tool_call_in_flight();
    // Review N1: unread rows elsewhere in the project (other sessions, other
    // recipients) never stop the send from waiting for its own decision.
    let queue = factory.queue();
    for n in 0..15 {
        queue
            .enqueue_with_session("supervisor", &format!("other-{n}"), "elsewhere", "another-session")
            .unwrap();
        queue.enqueue_with_session("supervisor", "unregistered", "backlog", SESSION).unwrap();
    }
    assert!(queue.pending_count().unwrap() > 10);
    let service = test_hooks().service_for(&factory.cas_dir, "supervisor-id".into());
    // The running daemon listens on its notify socket.
    let _socket = cas_factory::DaemonNotifier::bind(&factory.cas_dir).unwrap();
    let request: cas_mcp::types::CoordinationRequest = serde_json::from_value(serde_json::json!({
        "action": "message",
        "target": WORKER,
        "summary": "decision",
        "message": "Decision: ONE daemon JobRuntime. Drop FactoryJobs.",
    }))
    .unwrap();

    let send = service.coordination(Parameters(request));
    let daemon = &mut factory.daemon;
    let passes = async {
        for _ in 0..200 {
            daemon.process_prompt_queue().await.unwrap();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::pin!(send);
    tokio::pin!(passes);
    let result = tokio::select! {
        result = &mut send => result,
        _ = &mut passes => panic!("the send never returned"),
    };
    let text: String = result
        .unwrap()
        .content
        .into_iter()
        .filter_map(|content| match content {
            rmcp::model::ContentBlock::Text(text) => Some(text.text),
            _ => None,
        })
        .collect();
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(text.starts_with("deferred #"), "{text}");
    assert!(
        text.ends_with("recipient mid tool call; surfaces at its next tool call or turn start"),
        "{text}"
    );
}

/// cas-5463 (GH #2275, notification 2597724): an urgent send to a Claude
/// worker mid tool call is held by design for that call (cas-73f7), reported
/// as stage=gated, nudge_not_attempted. The send must say it is held and
/// when Cassy interrupts, not fail as an unconfirmed interrupt.
#[tokio::test(flavor = "current_thread")]
async fn urgent_send_to_a_worker_mid_tool_call_reports_the_hold_gh2275() {
    use rmcp::handler::server::wrapper::Parameters;
    let mut factory = BusyWorkerFactory::new(&[
        ("CAS_AGENT_ROLE", Some("supervisor")),
        ("CAS_AGENT_NAME", Some("supervisor")),
        ("CAS_FACTORY_SESSION", Some(SESSION)),
    ])
    .await;
    factory.tool_call_in_flight();
    let service = test_hooks().service_for(&factory.cas_dir, "supervisor-id".into());
    let _socket = cas_factory::DaemonNotifier::bind(&factory.cas_dir).unwrap();
    let request: cas_mcp::types::CoordinationRequest = serde_json::from_value(serde_json::json!({
        "action": "message",
        "target": WORKER,
        "summary": "stop",
        "message": "Stop and rebase onto the train tip.",
        "urgent": true,
    }))
    .unwrap();
    let queue = factory.queue();
    let send = service.coordination(Parameters(request));
    let daemon = &mut factory.daemon;
    let passes = async {
        for _ in 0..1500 {
            daemon.process_prompt_queue().await.unwrap();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::pin!(send);
    tokio::pin!(passes);
    let result = tokio::select! {
        result = &mut send => result,
        _ = &mut passes => panic!("the send never returned"),
    };
    let text: String = result
        .unwrap_or_else(|error| panic!("a held interrupt is not a failed send: {error:?}"))
        .content
        .into_iter()
        .filter_map(|content| match content {
            rmcp::model::ContentBlock::Text(text) => Some(text.text),
            _ => None,
        })
        .collect();
    assert!(text.starts_with("held #"), "{text}");
    let id: i64 = text["held #".len()..].split(' ').next().unwrap().parse().unwrap();
    let report = queue.message_delivery_report(id).unwrap().unwrap();
    assert_eq!(report.pending_reason, Some(cas_store::PendingReason::AwaitingBusyRecipient), "{report:?}");
    assert!(report.recipient_transport_at.is_none(), "nothing was typed into the call: {report:?}");
}
