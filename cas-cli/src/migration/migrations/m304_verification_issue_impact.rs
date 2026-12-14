use crate::migration::{Migration, Subsystem};

pub const MIGRATION: Migration = Migration {
    id: 304,
    name: "verification_issue_impact",
    subsystem: Subsystem::Verification,
    description: "Persist review finding impact while preserving legacy severity",
    up: &[cas_store::VERIFICATION_ISSUE_IMPACT_STATEMENT],
    detect: Some("SELECT EXISTS (SELECT 1 FROM pragma_table_info('verification_issues') WHERE name = 'impact')"),
};

#[cfg(test)]
mod tests {
    use cas_store::VerificationStore;

    #[test]
    fn legacy_impact_repair_preserves_findings_cas_8e19() {
        crate::test_env_guard::TestEnvGuard::run_with_temp_home(|home| {
            let project = home.join("project");
            std::fs::create_dir_all(&project).unwrap();
            let root = crate::store::init_cas_dir(&project).unwrap();
            let store = cas_store::SqliteVerificationStore::open(&root).unwrap();
            let old = cas_types::Verification::rejected("ver-old".into(), "cas-old".into(),
                "Legacy finding".into(), vec![cas_types::VerificationIssue::new("src/save.rs".into(),
                    "correctness".into(), "Wrong result".into())]);
            store.add(&old).unwrap();
            let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
            conn.execute_batch("ALTER TABLE verification_issues DROP COLUMN impact; DELETE FROM cas_migrations WHERE id = 304;").unwrap();
            let repaired = cas_store::SqliteVerificationStore::open(&root).unwrap();
            let restored = repaired.get(&old.id).unwrap();
            assert!(restored.issues[0].impact.is_none());
            assert_eq!(restored.issues[0].severity, old.issues[0].severity);
            assert_eq!(restored.issues[0].problem, old.issues[0].problem);
            crate::migration::check_migrations(&root).unwrap();
            assert_eq!(conn.query_row("SELECT applied_at FROM cas_migrations WHERE id=304", [],
                |row| row.get::<_, String>(0)).unwrap(), "DETECTED");
            cas_store::SqliteVerificationStore::open(&root).unwrap();
        });
    }
}
