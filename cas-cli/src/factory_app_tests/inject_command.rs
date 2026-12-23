//! Factory loop v2 C4a (cas-786a6, spec §4.3 and §7): an urgent inject is a
//! command on the loop. Its 1.2 s settle is a per-pane state, so no control
//! pass waits for it.
//! `crates/cas-factory-runtime/src/factory/daemon/runtime/inject_command_tests.rs` keeps the fixtures; these tests need the installed program.

use crate::ui::factory::daemon::runtime::test_mcp_hooks::test_hooks;
use std::time::Duration;

/// cas-786a6 review M5 / round 2 L1: on a daemon lane the provenance envelope
/// is written off the lane, and the pane's next submit CR is held until it
/// is, so the hook that reads it at submit always finds it.
#[test]
fn provenance_is_written_off_the_lane_before_the_submit() {
    use cas_store::lane_guard::Lane;
    let root = tempfile::tempdir().unwrap();
    let payload = {
        let _lane = crate::ui::factory::daemon::runtime::loop_watchdog::enforce_test_lane(Lane::Control);
        crate::ui::factory::daemon::runtime::delivery::prepare_pty_machine_delivery(
            root.path(),
            "gated-worker",
            cas_mux::SupervisorCli::Claude,
            "supervisor",
            "redirect C4A-PROVENANCE",
            Some(4242),
        )
    };
    let gate = cas_mux::submit_gate::pending_submit_gate("gated-worker")
        .expect("the next submit on this pane is held for the envelope");
    assert!(gate.wait(Duration::from_secs(5)), "the envelope write opens the gate");
    let provenance =
        test_hooks().consume_provenance(root.path(), "gated-worker", &payload)
            .expect("the envelope is written before the submit is let go");
    assert_eq!(provenance.notification_id, 4242);
}
