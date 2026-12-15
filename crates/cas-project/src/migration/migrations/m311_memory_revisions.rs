//! Scoped snapshots and deletion fences for accepted memory revisions.

use crate::migration::{Migration, Subsystem};

pub const MIGRATION: Migration = Migration {
    id: 311,
    name: "memory_revisions",
    subsystem: Subsystem::Entries,
    description: "Store accepted memory revisions and deletion fences by scope",
    up: cas_store::MEMORY_REVISION_SCHEMA,
    detect: Some("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'memory_revisions')
                     AND (SELECT COUNT(*) FROM sqlite_schema WHERE type = 'index'
                          AND name IN ('idx_memory_revisions_effective', 'idx_memory_revisions_visibility')) = 2"),
};

#[cfg(test)]
mod tests {
    use cas_store::{MemoryIdentity, MemoryRevision, SqliteStore, Store, StoreError};
    use cas_types::Entry;
    use chrono::Duration;
    use rusqlite::Connection;
    use serde_json::json;

    use super::MIGRATION;
    use crate::migration::{check_migrations_read_only, run_migrations};

    #[test]
    fn cas_0b24_memory_revision_migrates_reopens_and_purges() {
        crate::test_env_guard::TestEnvGuard::run_with_temp_home(|home| {
            let identity = MemoryIdentity {
                owner_id: "u1".into(),
                project_canonical_id: "demo".into(),
                team_id: Some("t1".into()),
                entry_id: "e1".into(),
            };
            let seed: MemoryRevision = serde_json::from_value(json!({
                "author_id": "u1", "revision": "1", "data": {"content": "green"},
                "valid_from": "2027-01-01T00:00:00Z", "recorded_at": "2027-01-01T00:00:00Z"
            }))
            .unwrap();
            let replacement: MemoryRevision = serde_json::from_value(json!({
                "id": "e1", "author_id": "u1", "revision": "2", "supersedes_revision": "1",
                "recorded_at": "2027-01-18T00:00:00Z", "valid_from": "2027-02-01T00:00:00Z",
                "valid_until": "2027-03-01T00:00:00Z", "change_reason": "corrected colour",
                "source_ids": [], "data": {"content": "blue"}
            }))
            .unwrap();

            for scenario in ["fresh", "upgrade"] {
                let project = home.join(scenario);
                let root = crate::store::init_cas_dir(&project).unwrap();
                let conn = Connection::open(root.join("cas.db")).unwrap();
                let store = SqliteStore::open(&root).unwrap();
                // Use a same-ID legacy row to detect any accidental coupling.
                let legacy = Entry::new(identity.entry_id.clone(), "unrelated legacy notes".into());
                store.add(&legacy).unwrap();

                if scenario == "upgrade" {
                    // Restore both schema and ledger to the cut before m311.
                    conn.execute_batch(
                        "DROP TABLE memory_revisions;
                         DROP TABLE memory_recall_fts;
                         DROP TABLE memory_recall_docs;
                         DROP TABLE memory_sync_scopes;
                         DROP TABLE memory_sync_drafts;
                         DROP TABLE memory_unnumbered_deletions;
                         DELETE FROM cas_migrations WHERE id BETWEEN 311 AND 313;",
                    )
                    .unwrap();
                    let pending = check_migrations_read_only(&root).unwrap();
                    assert!(pending.pending.iter().any(|m| m.id == MIGRATION.id));
                    let upgrade = run_migrations(&root, false).unwrap();
                    assert!(upgrade.errors.is_empty(), "{upgrade:?}");
                    assert!(
                        upgrade
                            .applied_names
                            .iter()
                            .any(|name| name == MIGRATION.name)
                    );
                }
                assert!(!check_migrations_read_only(&root).unwrap().has_pending());
                assert!(store.accept_memory_revision(&identity, &seed).unwrap());
                assert!(
                    store
                        .accept_memory_revision(&identity, &replacement)
                        .unwrap()
                );
                drop(store);
                let store = SqliteStore::open(&root).unwrap();
                assert!(
                    !store
                        .accept_memory_revision(&identity, &replacement)
                        .unwrap()
                );
                let before = replacement.valid_from - Duration::nanoseconds(1);
                let previous = store
                    .memory_revision_at(&identity, before)
                    .unwrap()
                    .unwrap();
                assert_eq!(previous.snapshot, seed);
                assert_eq!(previous.effective_until, Some(replacement.valid_from));
                let effective = store
                    .memory_revision_at(&identity, replacement.valid_from)
                    .unwrap()
                    .unwrap();
                assert_eq!(effective.snapshot, replacement);
                assert!(
                    store
                        .memory_revision_at(&identity, replacement.valid_until.unwrap())
                        .unwrap()
                        .is_none()
                );

                if scenario == "upgrade" {
                    conn.execute("DROP INDEX idx_memory_revisions_effective", [])
                        .unwrap();
                    assert!(check_migrations_read_only(&root).unwrap().has_pending());
                    let repaired = run_migrations(&root, false).unwrap();
                    assert!(repaired.errors.is_empty(), "{repaired:?}");
                    assert!(!check_migrations_read_only(&root).unwrap().has_pending());
                    assert_eq!(conn.query_row(
                        "SELECT COUNT(*) FROM cas_migration_reconciliations WHERE migration_id = 311",
                        [], |row| row.get::<_, i64>(0),
                    ).unwrap(), 1);
                    assert_eq!(
                        store.memory_revision_history(&identity, 2).unwrap(),
                        [effective, previous]
                    );
                }

                assert!(store.delete_memory_revisions(&identity, "3").unwrap());
                drop(store);
                let store = SqliteStore::open(&root).unwrap();
                assert!(!store.delete_memory_revisions(&identity, "3").unwrap());
                assert!(matches!(
                    store.accept_memory_revision(&identity, &seed),
                    Err(StoreError::MemoryRevisionConflict {
                        current_revision: Some(3)
                    })
                ));
                assert!(
                    store
                        .memory_revision_at(&identity, before)
                        .unwrap()
                        .is_none()
                );
                assert!(
                    store
                        .memory_revision_history(&identity, 2)
                        .unwrap()
                        .is_empty()
                );
                assert_eq!(
                    conn.query_row(
                        "SELECT COUNT(*), COUNT(snapshot), MIN(revision) FROM memory_revisions",
                        [],
                        |row| Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, i64>(2)?
                        )),
                    )
                    .unwrap(),
                    (1, 0, 3)
                );
                assert_eq!(store.get(&legacy.id).unwrap().content, legacy.content);
            }
        });
    }
}
