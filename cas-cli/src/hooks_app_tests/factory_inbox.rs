//! Hook tests from `crates/cas-hooks/src/handlers/handlers_middle/factory_inbox.rs` that need the `cas` application.

use crate::hooks::handlers::handlers_middle::factory_inbox::wake_named_ids;
use crate::test_env_guard::TestEnvGuard;
use crate::ui::factory::daemon::runtime::delivery::pointer_wake_payload;

#[test]
fn wake_named_ids_reads_the_daemons_pointer_wake() {
    let _env = TestEnvGuard::temp_home();
    let wake = pointer_wake_payload("supervisor", Some(4182255));
    assert_eq!(wake_named_ids(&wake), vec![4182255]);
    assert_eq!(wake_named_ids(&format!("{wake}\n  {wake}")), vec![4182255]);
    let anonymous = pointer_wake_payload("supervisor", None);
    assert!(wake_named_ids(&anonymous).is_empty());
    assert!(wake_named_ids("please read CAS wake: message 7 later").is_empty());
    // cas-7aca: a typed wake line, as Claude wraps a pasted turn.
    let pasted = "<pasted_content id=\"1\">wake: status from w (msg 77) · state below</pasted_content>";
    assert_eq!(wake_named_ids(pasted), vec![77]);
    // cas-7a05: an operator quoting a handle mid-sentence names no wake.
    assert!(wake_named_ids("it said wake: status from w (msg 9) · state below").is_empty());
}
