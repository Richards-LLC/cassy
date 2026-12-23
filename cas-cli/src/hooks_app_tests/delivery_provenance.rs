//! The factory runtime writes a prompt envelope and `cas-hooks` consumes it.
//! Only this crate depends on both.

use std::fs;

use cas_hooks::delivery_provenance::consume;
use uuid::Uuid;

use crate::ui::factory::daemon::runtime::delivery::register_pty_machine_payload as register;

#[test]
fn duplicate_payloads_are_consumed_one_at_a_time() {
    let root = tempfile::tempdir().unwrap();
    register(
        root.path(),
        "worker-a",
        "same payload",
        "supervisor",
        Some(41),
    );
    register(
        root.path(),
        "worker-a",
        "same payload",
        "lifecycle-wake:worker-idle",
        Some(42),
    );

    assert!(
        consume(root.path(), "worker-b", "same payload").is_none(),
        "a pending relay for another worker cannot suppress this worker's operator text"
    );
    let first = consume(root.path(), "worker-a", "same payload").unwrap();
    let second = consume(root.path(), "worker-a", "same payload").unwrap();
    assert_ne!(first.notification_id, second.notification_id);
    assert!(consume(root.path(), "worker-a", "same payload").is_none());
}

#[test]
fn a_record_not_named_for_its_nonce_is_not_consumed() {
    let root = tempfile::tempdir().unwrap();
    for source in [
        "director",
        "lifecycle-wake:worker-idle",
    ] {
        register(root.path(), "worker-a", "payload", source, None);
    }
    let directory = root.path().join("hook-delivery-provenance");
    let mut written = fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().path());
    let (renamed, stripped) = (written.next().unwrap(), written.next().unwrap());
    fs::rename(&renamed, directory.join(format!("{}.json", Uuid::new_v4()))).unwrap();
    let mut record: serde_json::Value =
        serde_json::from_slice(&fs::read(&stripped).unwrap()).unwrap();
    record.as_object_mut().unwrap().remove("nonce");
    fs::write(&stripped, record.to_string()).unwrap();

    assert!(consume(root.path(), "worker-a", "payload").is_none());
}
