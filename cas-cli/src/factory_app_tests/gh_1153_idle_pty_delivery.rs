//! `crates/cas-factory-runtime/src/factory/daemon/runtime/queue_and_events/gh_1153_idle_pty_delivery_tests.rs` keeps the fixtures; these tests need the installed program.

use crate::ui::factory::daemon::runtime::queue_and_events::gh_1153_idle_pty_delivery_tests::*;
use crate::ui::factory::daemon::runtime::queue_and_events::subdir_test_hooks::subdir_hooks;
use std::time::{Duration, Instant};

#[tokio::test]
async fn idle_pty_recipient_without_a_turn_is_nudged_then_reported_not_delivered() {
    let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[(
        "CAS_FACTORY_SESSION",
        "provision-test",
    )]);
    let Fixture {
        _tmp,
        mut daemon,
        queue,
        row,
        ..
    } = deliver_to_idle_worker().await;

    daemon.resolve_normal_delivery_probes(queue.as_ref()).await;
    let report = queue.message_delivery_report(row).unwrap().unwrap();
    assert_eq!(
        report.wake_attempt,
        cas_store::WakeAttempt::Fired,
        "echo growth must not retire the watchdog: no turn started, so one normal \
         nudge is owed (detail: {:?})",
        report.wake_attempt_detail
    );
    assert!(report.wake_attempt_detail.is_some());
    let probe = daemon
        .normal_delivery_probes
        .get(&row)
        .expect("the probe stays open after the nudge");
    assert!(probe.nudge_sent_at.is_some());

    assert_eq!(probe.nudges, 1);

    // cas-badb: every nudge lands only as echo until they run out.
    drain_for(&mut daemon, Duration::from_millis(800)).await;

    // cas-765e: a repeat with nothing changed since that nudge types
    // nothing; it is one inbox-only state row, not a second wake.
    let nudged_at = report.wake_attempt_at;
    daemon.normal_delivery_probes.get_mut(&row).unwrap().next_check_at =
        Instant::now().checked_sub(Duration::from_secs(1));
    daemon.resolve_normal_delivery_probes(queue.as_ref()).await;
    let report = queue.message_delivery_report(row).unwrap().unwrap();
    assert_eq!(report.wake_attempt_at, nudged_at, "an unchanged repeat types no second nudge");
    let unchanged: Vec<_> = queue
        .peek_all(30)
        .unwrap()
        .into_iter()
        .filter(|queued| queued.source == "delivery-watchdog-unchanged")
        .collect();
    assert_eq!(unchanged.len(), 1, "the repeat is recorded as state");
    assert_eq!(unchanged[0].target, WORKER);
    assert_eq!(
        queue.queued_prompt(unchanged[0].id).unwrap().unwrap().kind.as_deref(),
        Some("state:delivery-watchdog-unchanged"),
        "inbox-only: it must not wake the recipient"
    );
    assert_eq!(daemon.normal_delivery_probes.get(&row).unwrap().nudges, 2);

    let probe = daemon.normal_delivery_probes.get_mut(&row).unwrap();
    probe.nudges = crate::ui::factory::daemon::runtime::queue_and_events::delivery_probes::NORMAL_DELIVERY_MAX_NUDGES;
    probe.next_check_at = Instant::now().checked_sub(Duration::from_secs(1));
    daemon.resolve_normal_delivery_probes(queue.as_ref()).await;

    let report = queue.message_delivery_report(row).unwrap().unwrap();
    assert_eq!(report.wake_attempt, cas_store::WakeAttempt::Failed);
    assert_eq!(report.wake, cas_store::ObservationStatus::Unobserved);
    assert_eq!(
        report.wake_attempt_detail,
        Some(crate::ui::factory::daemon::runtime::queue_and_events::delivery_probes::normal_delivery_watchdog_flag_detail(crate::ui::factory::daemon::runtime::queue_and_events::NormalDeliveryTurnEvidence::NoTurn, false, true, true)),
        "the flag after a typed nudge says it followed that nudge"
    );
    let narrative = subdir_hooks().wake_attempt_narrative(report.wake_attempt, report.wake);
    assert!(
        narrative.contains("FAILED wake")
            && narrative.contains("no message-specific turn receipt is recorded")
            && !narrative.contains("was injected into a turn"),
        "message_status must report the failed wake without inventing a recipient turn: {narrative}"
    );
    assert!(!daemon.normal_delivery_probes.contains_key(&row));
    let relays = queue.peek_all(20).unwrap();
    assert_eq!(
        relays
            .iter()
            .filter(|queued| queued.prompt.contains("worker_delivery_stalled"))
            .count(),
        1,
        "a genuinely idle worker still reaches the supervisor"
    );
    assert!(
        relays
            .iter()
            .all(|queued| queued.source != "delivery-watchdog"),
        "the durable incident must not create a redundant system notice"
    );
}
