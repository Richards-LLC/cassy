use super::*;
use cas_store::TaskStore;

/// cas-c202 (cas-0224, 2026-10-21 14:18-14:19 UTC): a supervisor
/// proof_scope_fix committed while a worker's close was between its task
/// snapshot and the pending_verification write; the close wrote its stale
/// snapshot back and silently undid the correction.
#[test]
fn close_flag_write_keeps_a_concurrent_proof_scope_fix_cas_c202() {
    let root = tempfile::tempdir().unwrap();
    let store = cas_store::SqliteTaskStore::open(root.path()).unwrap();
    store.init().unwrap();
    let mut parked = Task::new("cas-race".into(), "proof scope race".into());
    parked.status = TaskStatus::AwaitingMerge;
    parked.proof_targets = vec!["old admission".into()];
    store.add(&parked).unwrap();
    let close_snapshot = store.get("cas-race").unwrap();

    let mut corrected = close_snapshot.clone();
    corrected.status = TaskStatus::Open;
    corrected.proof_targets = vec!["pre_tool".into(), "pre_tool::shell_effects".into()];
    corrected.notes = "[2026-10-21 14:18] PROOF-SCOPE FIX widened".into();
    store.update_if_current(&corrected, &close_snapshot).unwrap();

    persist_close_flags(&store, &close_snapshot, |task| task.pending_verification = true)
        .unwrap();
    let shown = store.get("cas-race").unwrap();
    assert!(shown.pending_verification, "the close's own flag is recorded");
    assert_eq!(shown.status, TaskStatus::Open, "the correction's status survives");
    assert_eq!(shown.proof_targets, corrected.proof_targets, "widened proof targets survive");
    assert!(shown.notes.contains("PROOF-SCOPE FIX"), "the correction's audit note survives");
}
