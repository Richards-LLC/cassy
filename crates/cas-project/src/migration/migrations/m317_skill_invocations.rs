//! Migration: append-only skill invocation telemetry and session skill catalogs.

use crate::migration::{Migration, Subsystem};

pub const MIGRATION: Migration = Migration {
    id: 317,
    name: "skill_invocations",
    subsystem: Subsystem::Events,
    description: "Add append-only skill_invocations telemetry and session skill catalog tables (cas-6d70a)",
    up: cas_store::SKILL_INVOCATIONS_SCHEMA_STATEMENTS,
    detect: Some(
        "SELECT CASE WHEN
            (SELECT COUNT(*) FROM sqlite_master WHERE type = 'table'
                AND name IN ('skill_invocations', 'session_skill_catalogs', 'skill_catalog_members')) = 3
            AND (SELECT COUNT(*) FROM sqlite_master WHERE type = 'index'
                AND name IN (
                    'idx_skill_invocations_session',
                    'idx_skill_invocations_task',
                    'idx_skill_invocations_skill',
                    'idx_session_skill_catalogs_hash',
                    'idx_skill_catalog_members_skill'
                )) = 5
            AND (SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger'
                AND name IN ('skill_invocations_no_update', 'skill_invocations_no_delete')) = 2
         THEN 1 ELSE 0 END",
    ),
};

#[cfg(test)]
mod tests {
    use rusqlite::Connection;

    #[test]
    fn migration_creates_detects_and_reconciles_skill_invocations_schema() {
        let conn = Connection::open_in_memory().unwrap();
        let detect = super::MIGRATION.detect.unwrap();
        assert_eq!(
            conn.query_row(detect, [], |row| row.get::<_, i64>(0))
                .unwrap(),
            0
        );

        for statement in super::MIGRATION.up {
            conn.execute(statement, []).unwrap();
        }
        assert_eq!(
            conn.query_row(detect, [], |row| row.get::<_, i64>(0))
                .unwrap(),
            1
        );

        // Fresh init + drop + migration reconciliation path.
        let root = tempfile::tempdir().unwrap();
        let cas_dir = crate::store::init_cas_dir(root.path()).unwrap();
        let db = Connection::open(cas_dir.join("cas.db")).unwrap();
        assert_eq!(
            db.query_row(detect, [], |row| row.get::<_, i64>(0)).unwrap(),
            1
        );
        db.execute_batch(
            "DROP TABLE skill_invocations;
             DROP TABLE session_skill_catalogs;
             DROP TABLE skill_catalog_members;",
        )
        .unwrap();
        assert_eq!(
            db.query_row(detect, [], |row| row.get::<_, i64>(0)).unwrap(),
            0
        );
        crate::migration::run_migrations(&cas_dir, false).unwrap();
        assert_eq!(
            db.query_row(detect, [], |row| row.get::<_, i64>(0)).unwrap(),
            1
        );
        assert_eq!(
            crate::migration::run_migrations(&cas_dir, false)
                .unwrap()
                .applied_count,
            0
        );
    }
}
