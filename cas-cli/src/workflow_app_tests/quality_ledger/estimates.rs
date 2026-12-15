//! `quality_ledger::estimates` through the `cas` application: the historical
//! backfill also runs the application's quality-turn backfill.

use cas_store::QualityPayload;
use chrono::Utc;

fn fixture() -> (
    tempfile::TempDir,
    std::path::PathBuf,
    crate::test_env_guard::TestEnvGuard,
) {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    env.set("CAS_ROOT", &root);
    (temp, root, env)
}

#[test]
fn historical_task_backfill_is_idempotent_and_never_invents_promises() {
    let (_temp, root, _env) = fixture();
    let mut task = cas_types::Task::new("closed".into(), "Historical task".into());
    task.status = cas_types::TaskStatus::Closed;
    task.created_at = Utc::now() - chrono::Duration::minutes(40);
    task.closed_at = Some(Utc::now() - chrono::Duration::minutes(10));
    crate::store::open_task_store(&root)
        .unwrap()
        .add(&task)
        .unwrap();
    let since = Utc::now() - chrono::Duration::days(1);
    assert_eq!(crate::quality_ledger::backfill(&root, since).unwrap(), 1);
    assert_eq!(crate::quality_ledger::backfill(&root, since).unwrap(), 0);
    let events = cas_store::quality_events_between(&root, None, None).unwrap();
    assert_eq!(events.len(), 1);
    assert!(
        matches!(events[0].payload,QualityPayload::CheckRun { minutes:Some(m),..} if m==30.0)
    );
}
