use crate::migration::{Migration, Subsystem};

pub const MIGRATION: Migration = Migration {
    id: 316,
    name: "commander_turn_receipts",
    subsystem: Subsystem::Tasks,
    description: "Track Commander body renders and inputs answered by existing explicit replies",
    up: cas_store::COMMANDER_TURN_SCHEMA_STATEMENTS,
    detect: Some(
        "SELECT (SELECT count(*) FROM sqlite_master WHERE type='table'
            AND name IN ('commander_body_renders','commander_explicit_answers')) = 2
         AND EXISTS (SELECT 1 FROM sqlite_master WHERE type='index' AND name='idx_commander_body_renders')",
    ),
};

#[test]
fn fresh_and_upgraded_queues_keep_the_same_render_receipts() {
    use cas_store::{PromptQueueStore, SqlitePromptQueueStore, SqliteStore, SqliteTaskStore, Store, TaskStore};
    let root = tempfile::tempdir().unwrap();
    SqliteStore::open(root.path()).unwrap().init().unwrap();
    SqliteTaskStore::open(root.path()).unwrap().init().unwrap();
    SqlitePromptQueueStore::open(root.path()).unwrap().init().unwrap();
    let conn = rusqlite::Connection::open(root.path().join("cas.db")).unwrap();
    let present = || conn.query_row(MIGRATION.detect.unwrap(), [], |row| row.get::<_, bool>(0)).unwrap();
    assert!(present());
    conn.execute_batch("DROP TABLE commander_body_renders; DROP TABLE commander_explicit_answers;").unwrap();
    assert!(!present());
    crate::migration::run_migrations(root.path(), false).unwrap();
    assert!(present());
    assert_eq!(crate::migration::run_migrations(root.path(), false).unwrap().applied_count, 0);
}
