//! Migration: local supervisor/session publication authority for artifacts.

use crate::migration::{Migration, Subsystem};

pub const MIGRATION: Migration = Migration {
    id: 318,
    name: "artifact_session_publications",
    subsystem: Subsystem::Tasks,
    description: "Record verified supervisor and factory session authority for local artifact publications",
    up: cas_store::ARTIFACT_SESSION_PUBLICATION_SCHEMA,
    detect: Some(
        "SELECT CASE WHEN
            EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'artifact_session_publications')
            AND EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = 'idx_artifact_session_publications_session')
         THEN 1 ELSE 0 END",
    ),
};

#[cfg(test)]
mod tests {
    use rusqlite::Connection;

    #[test]
    fn migration_creates_detects_and_reconciles_artifact_session_publications_schema() {
        let conn = Connection::open_in_memory().unwrap();
        for statement in cas_store::ARTIFACT_SCHEMA_STATEMENTS {
            conn.execute(statement, []).unwrap();
        }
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
            db.query_row(detect, [], |row| row.get::<_, i64>(0))
                .unwrap(),
            1
        );
        db.execute_batch("DROP TABLE artifact_session_publications;")
            .unwrap();
        assert_eq!(
            db.query_row(detect, [], |row| row.get::<_, i64>(0))
                .unwrap(),
            0
        );
        crate::migration::run_migrations(&cas_dir, false).unwrap();
        assert_eq!(
            db.query_row(detect, [], |row| row.get::<_, i64>(0))
                .unwrap(),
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
