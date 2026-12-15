//! Project store schema and maintenance diagnostics.

use std::path::Path;

use crate::migration::detector::SchemaSummary;

use super::{Check, CheckStatus};

// A missing history table is not an empty index. Each table below is created
// unconditionally by the current migration chain, so its absence means the
// store is behind on schema and doctor must say so. In particular, older
// installs without the symbol or epoch migrations should warn until their
// migrations are applied; silently accepting them would make unsupported
// history queries look merely quiet.
const EXPECTED_TABLES: &[&str] = &[
    "entries",
    "tasks",
    "rules",
    "skills",
    "agents",
    "task_leases",
    "history_commits",
    "history_commit_files",
    "history_index_state",
    "history_docs",
    "history_commit_symbols",
    "history_epochs",
    "code_vector_queue",
    "code_index_state",
];

/// Pure schema verdict so the missing-table path is exercised directly in
/// tests rather than inferred from a source-code string.
pub(super) fn schema_tables_check(summary: &SchemaSummary) -> Check {
    let table_count = summary.tables.len();
    let total_columns: usize = summary.tables.iter().map(|t| t.columns.len()).sum();
    let total_rows: i64 = summary.tables.iter().map(|t| t.row_count).sum();
    let missing_tables: Vec<&str> = EXPECTED_TABLES
        .iter()
        .filter(|table| !summary.tables.iter().any(|found| found.name == **table))
        .copied()
        .collect();

    if missing_tables.is_empty() {
        Check::new(
            "tables",
            CheckStatus::Ok,
            format!("{table_count} tables, {total_columns} columns, {total_rows} rows total"),
        )
    } else {
        Check::new(
            "tables",
            CheckStatus::Warning,
            format!(
                "{} tables ({} missing: {})",
                table_count,
                missing_tables.len(),
                missing_tables.join(", ")
            ),
        )
    }
}

pub(super) fn memory_decay_check(cas_root: &Path) -> Check {
    let message = crate::daemon::MemoryDecayStatus::read(cas_root)
        .map(|status| {
            format!(
                "Memory decay (last cycle): protected={} promoted_on_access={} recorded_at={}",
                status.curated_entries_protected,
                status.promoted_on_access,
                status.recorded_at.to_rfc3339()
            )
        })
        .unwrap_or_else(|_| {
            "Memory decay (last cycle): unavailable (no completed decay cycle recorded)".to_string()
        });
    Check::new("memory decay", CheckStatus::Ok, message)
}

pub(super) fn schema_check(cas_root: &Path) -> Check {
    let shape = rusqlite::Connection::open_with_flags(
        cas_root.join("cas.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .map_err(|e| e.to_string())
    .and_then(|conn| cas_store::missing_prompt_queue_columns(&conn).map_err(|e| e.to_string()));
    match shape {
        Ok(missing) if !missing.is_empty() => {
            return Check {
                name: "schema".into(),
                status: CheckStatus::Warning,
                message: format!(
                    "prompt_queue is missing columns: {}; Run `cas update --schema-only`, then `cas doctor`",
                    missing.join(", ")
                ),
            };
        }
        Err(error) => {
            return Check {
                name: "schema".into(),
                status: CheckStatus::Warning,
                message: format!("UNKNOWN prompt_queue schema: {error}"),
            };
        }
        Ok(_) => {}
    }
    match crate::migration::check_migrations_read_only(cas_root) {
        Ok(status) => {
            if status.has_pending() {
                Check {
                    name: "schema".to_string(),
                    status: CheckStatus::Warning,
                    message: format!(
                        "v{} ({} migration(s) pending). Run 'cas update --schema-only'",
                        status.current_version,
                        status.pending_count()
                    ),
                }
            } else {
                Check {
                    name: "schema".to_string(),
                    status: CheckStatus::Ok,
                    message: format!("v{} (up to date)", status.current_version),
                }
            }
        }
        Err(e) => Check {
            name: "schema".to_string(),
            status: CheckStatus::Error,
            message: format!("Cannot check migrations: {e}"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    use crate::cli::Cli;
    use crate::migration::detector::get_schema_summary;

    use super::super::execute;

    #[test]
    fn review_dispatch_schema_bootstrap_and_reconciliation_gh1908() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = TempDir::new().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        crate::migration::run_migrations(&root, false).unwrap();
        assert!(matches!(schema_check(&root).status, CheckStatus::Ok));
        let tasks = crate::store::open_task_store(&root).unwrap();
        let legacy = cas_types::Task::new("cas-legacy-review".into(), "legacy".into());
        tasks.add(&legacy).unwrap();
        let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        conn.execute_batch("ALTER TABLE tasks DROP COLUMN review_dispatch_id;
            DELETE FROM cas_migrations WHERE id=299;").unwrap();
        assert!(matches!(schema_check(&root).status, CheckStatus::Warning));
        crate::migration::run_migrations(&root, false).unwrap();
        assert!(matches!(schema_check(&root).status, CheckStatus::Ok));
        assert_eq!(tasks.get(&legacy.id).unwrap().review_dispatch_id, None);
        // A recorded-but-missing additive column is repaired, with its
        // reconciliation receipt, rather than trusted from the ledger alone.
        // The migration wrote through a different connection; use a fresh
        // DDL connection rather than its pre-migration cached schema.
        let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        conn.execute_batch("ALTER TABLE tasks DROP COLUMN review_dispatch_id;").unwrap();
        assert!(matches!(schema_check(&root).status, CheckStatus::Warning));
        crate::migration::run_migrations(&root, false).unwrap();
        assert!(matches!(schema_check(&root).status, CheckStatus::Ok));
        assert_eq!(tasks.get(&legacy.id).unwrap().title, legacy.title);
        assert_eq!(conn.query_row(
            "SELECT count(*) FROM cas_migration_reconciliations WHERE migration_id=299",
            [], |row| row.get::<_, i64>(0),
        ).unwrap(), 1);
    }

    #[test]
    fn doctor_preserves_database_schema_without_prompt_queue_cas_d6b9() {
        use clap::Parser;
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let project = env.home().join("project");
        fs::create_dir_all(&project).unwrap();
        let root = crate::store::init_cas_dir(&project).unwrap();
        env.set_current_dir(&project);
        let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        conn.execute_batch(
            "DROP TABLE IF EXISTS prompt_queue_recipient_seen;
                     DROP TABLE IF EXISTS prompt_queue_recipient_transport;
                     DROP TABLE IF EXISTS prompt_queue;",
        )
        .unwrap();
        let schema = || {
            let mut stmt = conn
                .prepare("SELECT type, name, tbl_name, sql FROM sqlite_master ORDER BY type, name")
                .unwrap();
            stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
        };
        let counts = || {
            get_schema_summary(&root)
                .unwrap()
                .tables
                .into_iter()
                .map(|table| (table.name, table.columns, table.row_count))
                .collect::<Vec<_>>()
        };
        crate::migration::run_migrations(&root, false).unwrap();
        assert!(!crate::migration::detector::table_exists(&conn,"prompt_queue"));
        assert!(matches!(schema_check(&root).status, CheckStatus::Ok));
        let before = schema();
        let counts_before = counts();
        let cli = Cli::parse_from(["cas", "--json", "doctor"]);
        let Some(crate::cli::Commands::Doctor(args)) = &cli.command else {
            panic!("doctor arguments");
        };
        // Findings may make the command return an error. Diagnosing them may
        // not change the database whose health is being reported.
        let result = execute(args, &cli, Some(&root));
        assert_eq!(schema(), before, "doctor result: {result:?}");
        assert_eq!(
            counts(),
            counts_before,
            "doctor must preserve table, column and row counts"
        );
    }

    #[test]
    fn doctor_reports_memory_decay_counters_from_the_last_cycle() {
        let temp = TempDir::new().unwrap();
        let cas_root = temp.path().join(".cas");
        fs::create_dir_all(&cas_root).unwrap();

        crate::daemon::MemoryDecayStatus::write(&cas_root, 4, 2).unwrap();

        let check = memory_decay_check(&cas_root);
        assert_eq!(check.name, "memory decay");
        assert!(matches!(check.status, CheckStatus::Ok));
        assert!(check.message.contains("protected=4"), "{}", check.message);
        assert!(
            check.message.contains("promoted_on_access=2"),
            "{}",
            check.message
        );
    }

    /// The table guard must actually warn, not merely contain the right names
    /// in a source literal. Exercise the two history migrations most likely to
    /// be absent on an older install, one at a time.
    #[test]
    fn missing_history_tables_produce_a_warning_that_names_each_table() {
        use crate::migration::detector::TableInfo;

        for missing in [
            "history_commit_symbols",
            "history_epochs",
            "code_vector_queue",
            "code_index_state",
        ] {
            let summary = SchemaSummary {
                tables: EXPECTED_TABLES
                    .iter()
                    .filter(|table| **table != missing)
                    .map(|table| TableInfo {
                        name: (*table).to_string(),
                        columns: vec![],
                        row_count: 0,
                    })
                    .collect(),
            };

            let check = schema_tables_check(&summary);
            assert!(
                matches!(check.status, CheckStatus::Warning),
                "omitting {missing} did not warn: {}",
                check.message
            );
            assert!(
                check.message.contains(missing),
                "warning did not name {missing}: {}",
                check.message
            );
        }
    }
}
