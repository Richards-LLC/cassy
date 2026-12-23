//! Factory loop v2 C3 gate tests (cas-d2a2, spec-4c5b §7).
// Drives `cas_factory_runtime::factory::daemon::runtime::prompt_queue_jobs` through hosts only this application installs.

use crate::ui::factory::daemon::runtime::prompt_queue_jobs::tests::*;
use crate::ui::factory::daemon::runtime::prompt_queue_jobs::*;
use cas_store::PromptQueueStore;
use crate::ui::factory::daemon::runtime::queue_and_events::{QUEUE_SELECT_REPLIES_HOP, QUEUE_SELECT_ROWS_HOP};
use std::path::Path;

/// cas-1d2a (soundwave gabber, Nov 21): with Commander connected every
/// selection took a second QueueSelect writer hop to read operator replies and
/// adopt notices (two uncached store opens), whether or not any existed. An
/// idle selection takes one hop; a pending notice brings the second back.
#[test]
fn an_idle_selection_with_commander_connected_skips_the_operator_writer_hop_cas_1d2a() {
    let (_root, cas_dir) = project();
    let writer = TestWriter::start(false);
    let mut jobs = jobs_on(&writer);
    let connected = |cas_dir: &Path| QueueSelectRequest {
        operator_replies: true,
        adopt_operator_notices: true,
        ..request(cas_dir)
    };
    let hops = |writer: &TestWriter| writer.ran().iter().map(|(label, _)| *label).collect::<Vec<_>>();

    jobs.submit_select(connected(&cas_dir), crate::ui::factory::daemon::runtime::queue_and_events::run_queue_select);
    settle(&mut jobs, |jobs| !jobs.select_in_flight());
    jobs.take_selection().expect("the idle selection lands");
    assert_eq!(hops(&writer), [QUEUE_SELECT_ROWS_HOP], "nothing to read or adopt: no operator hop");

    crate::store::open_supervisor_queue_store(&cas_dir).unwrap()
        .notify(
            "operator",
            "supervisor_notice",
            r#"{"kind":"blocker","detail":"a PR was ejected","summary":"PR ejected"}"#,
            cas_store::NotificationPriority::High,
        )
        .unwrap();
    jobs.submit_select(connected(&cas_dir), crate::ui::factory::daemon::runtime::queue_and_events::run_queue_select);
    settle(&mut jobs, |jobs| !jobs.select_in_flight());
    jobs.take_selection().expect("the selection with a pending notice lands");
    assert_eq!(
        hops(&writer),
        [QUEUE_SELECT_ROWS_HOP, QUEUE_SELECT_ROWS_HOP, QUEUE_SELECT_REPLIES_HOP],
        "a pending notice brings the operator hop back"
    );
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    assert!(queue.peek_all(10).unwrap().iter().any(|row| row.target == "operator"), "the notice was adopted");
}
