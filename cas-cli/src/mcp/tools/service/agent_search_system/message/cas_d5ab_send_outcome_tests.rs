use super::receipts::{daemon_accepts_notify, send_outcome_settled, wait_for_send_outcome};
use cas_store::PromptQueueStore as _;

#[test]
fn a_stale_notify_socket_is_not_a_listening_daemon() {
    let root = tempfile::tempdir().unwrap();
    assert!(!daemon_accepts_notify(root.path()), "no socket");
    let path = cas_factory::notify_socket_path(root.path());
    drop(std::os::unix::net::UnixDatagram::bind(&path).unwrap());
    assert!(path.exists());
    assert!(!daemon_accepts_notify(root.path()), "a killed daemon's socket refuses");
    let _listening = std::os::unix::net::UnixDatagram::bind({
        std::fs::remove_file(&path).unwrap();
        &path
    })
    .unwrap();
    assert!(daemon_accepts_notify(root.path()));
}

#[tokio::test(flavor = "current_thread")]
async fn a_row_the_daemon_set_aside_ends_the_wait_but_a_fresh_one_does_not() {
    let root = tempfile::tempdir().unwrap();
    let queue = cas_store::SqlitePromptQueueStore::open(root.path()).unwrap();
    queue.init().unwrap();
    let waiting = queue.enqueue_with_session("supervisor", "worker", "ping", "s").unwrap();
    queue
        .record_pending_reason(
            waiting,
            cas_store::PendingReason::AdapterRetryable,
            Some("transport busy; retrying"),
        )
        .unwrap();
    let started = std::time::Instant::now();
    let (report, timed_out) = wait_for_send_outcome(&queue, waiting).await;
    assert!(!timed_out && report.is_some());
    assert!(started.elapsed() < std::time::Duration::from_millis(200), "a stated wait settles at once");
    assert!(!send_outcome_settled(
        &queue
            .message_delivery_report(queue.enqueue_with_session("supervisor", "w", "fresh", "s").unwrap())
            .unwrap()
            .unwrap()
    ));
}
