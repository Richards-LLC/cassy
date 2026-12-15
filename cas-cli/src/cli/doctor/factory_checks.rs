//! Factory supervisor, hook, and prompt delivery diagnostics.

use std::collections::BTreeMap;
use std::path::Path;

use crate::store::PromptQueueStore;

use super::{Check, CheckStatus};

/// Report the routable supervisor population for every factory session that
/// still has at least one live registered agent. Stale historical supervisor
/// rows do not make an active session ambiguous.
pub(super) fn factory_supervisor_checks(agents: &[crate::types::Agent]) -> Vec<Check> {
    use crate::types::AgentRole;

    let mut sessions: BTreeMap<&str, Vec<&crate::types::Agent>> = BTreeMap::new();
    for agent in agents.iter().filter(|agent| agent.is_alive()) {
        if let Some(session) = agent.factory_session.as_deref() {
            sessions.entry(session).or_default().push(agent);
        }
    }

    sessions
        .into_iter()
        .map(|(session, members)| {
            let supervisors: Vec<_> = members
                .into_iter()
                .filter(|agent| agent.role == AgentRole::Supervisor)
                .collect();
            let count = supervisors.len();
            let status = if count == 1 {
                CheckStatus::Ok
            } else {
                CheckStatus::Warning
            };
            let detail = match count {
                0 => "expected exactly 1; `target=supervisor` cannot resolve in this session"
                    .to_string(),
                1 => format!("{} ({})", supervisors[0].name, supervisors[0].id),
                _ => format!(
                    "expected exactly 1; found {}",
                    supervisors
                        .iter()
                        .map(|agent| format!("{} ({})", agent.name, agent.id))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            };
            Check::new(
                format!("factory session {session}"),
                status,
                format!("supervisors: {count}; {detail}"),
            )
        })
        .collect()
}

pub(super) fn prompt_hook_check(cas_root: &Path) -> Check {
    let count = crate::hooks::turn_context::silent_prompt_count(cas_root);
    Check {
        name: "prompt hook".into(),
        status: if count == 0 { CheckStatus::Ok } else { CheckStatus::Warning },
        message: if count == 0 {
            "No recent observed UserPromptSubmit misses".into()
        } else {
            format!("UserPromptSubmit hook silent for {count} prompts; restart Claude")
        },
    }
}

/// Keep the protected supervisor guidance comfortably below the SessionStart
/// harness ceiling. Dynamic sections can compact, but guidance edits are
/// protected and therefore consume the budget permanently.
fn session_start_budget_check_for(guidance_bytes: usize) -> Check {
    let hard_ceiling = crate::builtins::SUPERVISOR_GUIDANCE_HARD_CEILING_BYTES;
    let headroom = hard_ceiling.saturating_sub(guidance_bytes);
    let minimum = crate::hooks::handlers::session_budget::SESSION_START_MIN_HEADROOM_BYTES;

    if guidance_bytes < hard_ceiling && headroom >= minimum {
        Check::new(
            "SessionStart budget",
            CheckStatus::Ok,
            format!(
                "supervisor guidance is {guidance_bytes}B; {headroom}B headroom below the {hard_ceiling}B protected ceiling"
            ),
        )
    } else {
        Check::new(
            "SessionStart budget",
            CheckStatus::Warning,
            format!(
                "supervisor guidance is {guidance_bytes}B; only {headroom}B headroom below the {hard_ceiling}B protected ceiling (need at least {minimum}B). Move detail into cas-supervisor/references/"
            ),
        )
    }
}

pub(super) fn session_start_budget_check() -> Check {
    session_start_budget_check_for(crate::builtins::supervisor_guidance().len())
}

// Queue diagnostics never initialize or migrate the database they inspect
// (cas-d6b9). A project that has never queued anything has no prompt_queue
// table yet: that is health, not a fault (cas-5b0b). A queue that exists but
// can't be read is still a warning, said in plain words without SQL text.

/// Whether the prompt queue has never been created, asked read-only. An
/// unreadable database answers `false`, so the caller reports the failure.
fn prompt_queue_absent(cas_root: &Path) -> bool {
    let Ok(conn) = rusqlite::Connection::open_with_flags(
        cas_root.join("cas.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    ) else {
        return false;
    };
    conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'prompt_queue'",
        [],
        |row| row.get::<_, i64>(0),
    )
    .map(|tables| tables == 0)
    .unwrap_or(false)
}

/// Why the prompt queue couldn't be read, in the operator's words.
fn prompt_queue_read_failure(error: &str) -> &'static str {
    let error = error.to_ascii_lowercase();
    // rusqlite appends ` in <SQL> at offset ...` to a preparation error.
    // Query/column names (e.g. awaiting_busy_recipient) are not its diagnosis.
    let diagnostic = error.split_once(" in ").map_or(error.as_str(), |(reason, _)| reason);
    if diagnostic.contains("no such table") || diagnostic.contains("no such column") {
        "the prompt queue is from an older cas; run 'cas update --schema-only'"
    } else if diagnostic.contains("locked") || diagnostic.contains("busy") {
        "the database is in use by another process; run cas doctor again in a moment"
    } else if diagnostic.contains("not a database") || diagnostic.contains("malformed") {
        "the database file looks damaged"
    } else if diagnostic.contains("unable to open") {
        "the database could not be opened"
    } else {
        "the prompt queue could not be read"
    }
}

pub(super) fn supervisor_relay_check(cas_root: &Path) -> Check {
    if prompt_queue_absent(cas_root) {
        return Check {
            name: "supervisor relay".to_string(),
            status: CheckStatus::Ok,
            message: "no relays yet".to_string(),
        };
    }
    match crate::store::SqlitePromptQueueStore::open_read_only(cas_root)
        .map_err(|e| e.to_string())
        .and_then(|queue| {
            queue
                .list_undelivered_lifecycle_relays(50)
                .map_err(|e| e.to_string())
        }) {
        Ok(relays) if relays.is_empty() => Check {
            name: "supervisor relay".to_string(),
            status: CheckStatus::Ok,
            message: "no undelivered lifecycle relays".to_string(),
        },
        Ok(relays) => {
            let sample = relays
                .iter()
                .take(3)
                .filter_map(|relay| relay.summary.as_deref())
                .collect::<Vec<_>>()
                .join(", ");
            Check {
                name: "supervisor relay".to_string(),
                status: CheckStatus::Warning,
                message: format!(
                    "{} lifecycle relay(s) expired without ever reaching the supervisor{}{}. \
                     Those lanes may still be waiting — open each task directly.",
                    relays.len(),
                    if sample.is_empty() { "" } else { ": " },
                    sample
                ),
            }
        }
        // Fail loud rather than silently reporting health: this check
        // exists precisely because an unreadable failure signal reads as
        // success.
        Err(e) => Check {
            name: "supervisor relay".to_string(),
            status: CheckStatus::Warning,
            message: format!(
                "cannot check undelivered lifecycle relays: {}",
                prompt_queue_read_failure(&e)
            ),
        },
    }
}

pub(super) fn delivery_retries_check(cas_root: &Path) -> Check {
    const RETRY_WARN_THRESHOLD: u32 = 3;
    if prompt_queue_absent(cas_root) {
        return Check {
            name: "delivery retries".to_string(),
            status: CheckStatus::Ok,
            message: "none queued".to_string(),
        };
    }
    match crate::store::SqlitePromptQueueStore::open_read_only(cas_root)
        .map_err(|e| e.to_string())
        .and_then(|queue| {
            queue
                .list_most_retried_pending(RETRY_WARN_THRESHOLD, 5)
                .map_err(|e| e.to_string())
        }) {
        Ok(rows) if rows.is_empty() => Check {
            name: "delivery retries".to_string(),
            status: CheckStatus::Ok,
            message: format!("no pending message has spent {RETRY_WARN_THRESHOLD}+ attempts"),
        },
        Ok(rows) => {
            let worst = rows
                .iter()
                .take(3)
                .map(|row| {
                    format!(
                        "#{} -> {} ({} attempts{})",
                        row.prompt_id,
                        row.target,
                        row.delivery_attempts,
                        row.reason.map(|r| format!(", {r}")).unwrap_or_default()
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            Check {
                name: "delivery retries".to_string(),
                status: CheckStatus::Warning,
                message: format!(
                    "{} pending message(s) have spent {RETRY_WARN_THRESHOLD}+ transport \
                     attempts: {worst}. The recipient is likely unreachable — check the \
                     pane before the row exhausts its budget.",
                    rows.len()
                ),
            }
        }
        Err(e) => Check {
            name: "delivery retries".to_string(),
            status: CheckStatus::Warning,
            message: format!(
                "cannot check delivery retry counts: {}",
                prompt_queue_read_failure(&e)
            ),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    use crate::migration::detector::get_schema_summary;
    use crate::migration::run_migrations;

    use super::super::store_checks::schema_check;

    #[test]
    fn doctor_queue_checks_read_an_absent_queue_as_healthy_without_creating_it_cas_5b0b() {
        // cas-5b0b: a project that has never queued anything has no
        // prompt_queue table. That reads as healthy, and doctor still creates
        // nothing in the database it inspects (cas-d6b9).
        let temp = TempDir::new().unwrap();
        let db = temp.path().join("cas.db");
        rusqlite::Connection::open(&db)
            .unwrap()
            .execute_batch(
                "CREATE TABLE sentinel(value TEXT); INSERT INTO sentinel VALUES ('retained');",
            )
            .unwrap();
        let before = fs::read(&db).unwrap();
        let relay = supervisor_relay_check(temp.path());
        assert!(matches!(relay.status, CheckStatus::Ok), "{}", relay.message);

        let retries = delivery_retries_check(temp.path());
        assert!(
            matches!(retries.status, CheckStatus::Ok),
            "{}",
            retries.message
        );

        assert_eq!(fs::read(&db).unwrap(), before);
    }

    #[test]
    fn doctor_queue_checks_warn_in_plain_words_when_the_queue_cannot_be_read_cas_5b0b() {
        // A queue that exists but can't be read is still a warning, said
        // without SQL error text: here an older queue missing the columns the
        // checks read.
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let project = env.home().join("legacy");
        fs::create_dir_all(&project).unwrap();
        let root = crate::store::init_cas_dir(&project).unwrap();
        let db = root.join("cas.db");
        for primary in ["database is locked", "database is busy"] {
            let rendered = format!("{primary} in SELECT 'no such column: missing' FROM awaiting_busy_recipient at offset 0");
            assert_eq!(prompt_queue_read_failure(&rendered), prompt_queue_read_failure(primary),
                "query text must not replace the primary error diagnosis");
        }
        // A complete numbered ledger must not conceal an old lazy queue.
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE prompt_queue (
                    id INTEGER PRIMARY KEY, source TEXT NOT NULL, target TEXT NOT NULL,
                    prompt TEXT NOT NULL, created_at TEXT NOT NULL, processed_at TEXT,
                    factory_session TEXT, summary TEXT, acked_at TEXT, acked_via TEXT
                );
                INSERT INTO prompt_queue VALUES
                  (91,'supervisor','worker','retained message','2026-01-01',NULL,
                   'legacy-session','retained summary','2026-01-02','inferred_from_reply');
            INSERT INTO prompt_queue VALUES
              (92,'supervisor','worker','legacy processed','2026-07-21T12:00:00Z',
               '2026-07-21T12:00:01Z','legacy-session',NULL,NULL,NULL);
            INSERT INTO prompt_queue VALUES
              (93,'supervisor','worker','changed processed time','2026-07-21T12:00:00Z',
               '2026-07-21T12:00:01Z','legacy-session',NULL,NULL,NULL);
            INSERT INTO prompt_queue VALUES
              (94,'supervisor','worker','advanced lifecycle','2026-07-21T12:00:00Z',
               '2026-07-21T12:00:01Z','legacy-session',NULL,NULL,NULL);
                CREATE INDEX legacy_queue_source ON prompt_queue(source);
                CREATE TRIGGER legacy_queue_preserve BEFORE DELETE ON prompt_queue
                  BEGIN SELECT RAISE(IGNORE); END;",
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO operator_delivery_outbox
                    (event_id,prompt_id,payload_snapshot,created_at)
                    VALUES ('retained-event',9001,'retained outbox bytes','2026-01-01');",
        )
        .unwrap();
        let before = get_schema_summary(&root)
            .unwrap()
            .tables
            .into_iter()
            .map(|t| (t.name, t.columns, t.row_count))
            .collect::<Vec<_>>();
        let schema = schema_check(&root);
        assert!(
            matches!(schema.status, CheckStatus::Warning),
            "{}",
            schema.message
        );
        for column in ["kind", "highest_stage", "delivery_attempts"] {
            assert!(
                schema.message.contains(column),
                "missing {column}: {}",
                schema.message
            );
        }

        for check in [supervisor_relay_check(&root), delivery_retries_check(&root)] {
            assert!(
                matches!(check.status, CheckStatus::Warning),
                "{}",
                check.message
            );

            for sql in ["no such", "database error", "SELECT", "sqlite"] {
                assert!(!check.message.contains(sql), "{}", check.message);
            }
        }
        assert_eq!(
            get_schema_summary(&root)
                .unwrap()
                .tables
                .into_iter()
                .map(|t| (t.name, t.columns, t.row_count))
                .collect::<Vec<_>>(),
            before
        );
        // Repair is explicit and runs the actual numbered migration path.
        conn.execute("DELETE FROM cas_migrations WHERE id=279", [])
            .unwrap();
        // Reserved snapshot collisions are refused without overwriting data.
        conn.execute_batch(
            "CREATE TABLE cas_prompt_queue_legacy_processed(unrelated TEXT);
                INSERT INTO cas_prompt_queue_legacy_processed VALUES ('retain collision');",
        )
        .unwrap();
        assert!(crate::migration::run_migrations(&root, false).is_err());
        assert_eq!(
            conn.query_row(
                "SELECT unrelated FROM cas_prompt_queue_legacy_processed",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "retain collision"
        );
        assert!(!crate::migration::detector::column_exists(
            &conn,
            "prompt_queue",
            "highest_stage"
        ));
        conn.execute_batch(
            "DROP TABLE cas_prompt_queue_legacy_processed;
                CREATE TRIGGER refuse_snapshot_commit BEFORE INSERT ON cas_migrations
                WHEN NEW.id=279 BEGIN SELECT RAISE(ABORT,'fixture refusal'); END;",
        )
        .unwrap();
        assert!(crate::migration::run_migrations(&root, false).is_err());
        assert!(!crate::migration::detector::table_exists(
            &conn,
            "cas_prompt_queue_legacy_processed"
        ));
        assert!(!crate::migration::detector::column_exists(
            &conn,
            "prompt_queue",
            "highest_stage"
        ));
        conn.execute_batch("DROP TRIGGER refuse_snapshot_commit")
            .unwrap();
        let result = crate::migration::run_migrations(&root, false).unwrap();
        assert!(result.errors.is_empty(), "{result:?}");
        assert!(matches!(schema_check(&root).status, CheckStatus::Ok));
        for check in [supervisor_relay_check(&root), delivery_retries_check(&root)] {
            assert!(matches!(check.status, CheckStatus::Ok), "{}", check.message);
        }
        cas_store::communication_slo::read_session(&root, "legacy-session", chrono::Utc::now())
            .expect("communication query must measure after supported repair");
        let row: (String, Option<String>, Option<String>, Option<String>) = conn
            .query_row(
                "SELECT prompt,acked_at,acked_via,highest_stage FROM prompt_queue WHERE id=91",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(
            row,
            (
                "retained message".into(),
                Some("2026-01-02".into()),
                Some("inferred_from_reply".into()),
                None
            ),
            "repair must not demote historical receipts"
        );
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE name IN ('legacy_queue_source','legacy_queue_preserve')", [], |r|r.get::<_,i64>(0)).unwrap(),2);
        assert_eq!(
            conn.query_row(
                "SELECT payload_snapshot FROM operator_delivery_outbox WHERE event_id='retained-event'",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "retained outbox bytes"
        );
        assert_eq!(
            crate::migration::run_migrations(&root, false)
                .unwrap()
                .applied_count,
            0
        );
        // Explicit schema repair must not consume runtime's legacy delivery
        // compatibility sentinel. Later mark_processed calls remain distinct.
        let queue = crate::store::SqlitePromptQueueStore::open(&root).unwrap();
        let later = queue
            .enqueue("supervisor", "worker", "post-repair drain")
            .unwrap();
        queue.mark_processed(later).unwrap();
        conn.execute_batch(
            "UPDATE prompt_queue SET processed_at='2026-07-21T12:00:02Z' WHERE id=93;
                UPDATE prompt_queue SET highest_stage='selected' WHERE id=94;",
        )
        .unwrap();
        // Runtime consumes neither changed timestamps nor advanced stages.
        queue.init().unwrap();
        let legacy = queue.message_delivery_report(92).unwrap().unwrap();
        assert_eq!(
            legacy.stage,
            cas_store::DeliveryStage::Delivered,
            "migration before runtime init must retain legacy delivery compatibility"
        );
        assert_eq!(
            legacy.delivered_at.unwrap().to_rfc3339(),
            "2026-07-21T12:00:01+00:00"
        );
        assert!(legacy.confirmed_at.is_none());
        assert_eq!(
            queue.message_delivery_report(later).unwrap().unwrap().stage,
            cas_store::DeliveryStage::Enqueued,
            "new mark_processed is not transport evidence"
        );
        assert_eq!(
            queue.message_delivery_report(93).unwrap().unwrap().stage,
            cas_store::DeliveryStage::Enqueued
        );
        assert_eq!(
            queue.message_delivery_report(94).unwrap().unwrap().stage,
            cas_store::DeliveryStage::Selected
        );
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM cas_prompt_queue_legacy_processed",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
        conn.execute_batch("UPDATE prompt_queue SET processed_at='2026-07-21T12:00:01Z' WHERE id=93;")
            .unwrap();
        queue.init().unwrap();
        assert!(
            queue
                .message_delivery_report(93)
                .unwrap()
                .unwrap()
                .delivered_at
                .is_none(),
            "consumed stale evidence must not reactivate after timestamp reversal"
        );
        assert!(
            queue
                .message_delivery_report(later)
                .unwrap()
                .unwrap()
                .delivered_at
                .is_none()
        );

        // A previously recorded repair is replayable, and failure to record
        // its receipt rolls back the DDL in the same owned transaction.
        conn.execute_batch(
            "ALTER TABLE prompt_queue DROP COLUMN first_attempt_at;
                    CREATE TRIGGER refuse_repair_receipt BEFORE INSERT ON cas_migration_reconciliations
                    WHEN NEW.migration_id=279 BEGIN SELECT RAISE(ABORT,'fixture refusal'); END;",
        )
        .unwrap();
        assert!(crate::migration::run_migrations(&root, false).is_err());
        assert!(!crate::migration::detector::column_exists(
            &conn,
            "prompt_queue",
            "first_attempt_at"
        ));
        conn.execute_batch("DROP TRIGGER refuse_repair_receipt")
            .unwrap();
        crate::migration::run_migrations(&root, false).unwrap();
        assert!(matches!(schema_check(&root).status, CheckStatus::Ok));
        // A detected-but-unrecorded row is computed, never written by doctor.
        conn.execute("DELETE FROM cas_migrations WHERE id=279", [])
            .unwrap();
        assert!(matches!(schema_check(&root).status, CheckStatus::Ok));
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM cas_migrations WHERE id=279",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
        let unreadable = env.home().join("unreadable");
        fs::create_dir_all(&unreadable).unwrap();
        fs::write(unreadable.join("cas.db"), b"not a database").unwrap();
        let unknown = schema_check(&unreadable);
        assert!(matches!(unknown.status, CheckStatus::Warning));

        assert_eq!(
            prompt_queue_read_failure("database is locked"),
            "the database is in use by another process; run cas doctor again in a moment"
        );
        assert_eq!(
            prompt_queue_read_failure("file is not a database"),
            "the database file looks damaged"
        );
    }

    #[test]
    fn doctor_queue_checks_keep_relay_and_retry_health_cas_d6b9() {
        use crate::store::SqlitePromptQueueStore;
        use cas_store::PendingReason;
        let temp = TempDir::new().unwrap();
        let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
        queue.init().unwrap();
        assert!(matches!(
            supervisor_relay_check(temp.path()).status,
            CheckStatus::Ok
        ));
        assert!(matches!(
            delivery_retries_check(temp.path()).status,
            CheckStatus::Ok
        ));
        let lost = queue
            .enqueue_with_summary(
                "lifecycle-wake:42",
                "supervisor",
                "lost relay",
                None,
                Some("cas-d6b9"),
            )
            .unwrap();
        queue.park_for_busy_recipient(lost, Some("recipient has a tool call in flight"),
            chrono::Utc::now() + chrono::Duration::seconds(120)).unwrap();
        assert!(matches!(supervisor_relay_check(temp.path()).status, CheckStatus::Ok),
            "fresh readiness holds must not warn before the sixty-second grace");
        queue
            .mark_undelivered_lifecycle_relay(lost, Some("recipient unavailable"))
            .unwrap();
        let retry = queue.enqueue("supervisor", "worker", "pending").unwrap();
        for _ in 0..3 {
            queue
                .record_pending_reason(retry, PendingReason::TargetUnavailable, None)
                .unwrap();
        }
        let relay_check = supervisor_relay_check(temp.path());
        assert!(matches!(relay_check.status, CheckStatus::Warning));

        assert!(relay_check.message.contains("cas-d6b9"));
        let retry_check = delivery_retries_check(temp.path());
        assert!(matches!(retry_check.status, CheckStatus::Warning));

        assert_eq!(queue.list_most_retried_pending(3, 10).unwrap().len(), 1);
    }

    fn factory_agent(
        id: &str,
        name: &str,
        session: &str,
        role: crate::types::AgentRole,
    ) -> crate::types::Agent {
        let mut agent = crate::types::Agent::new(id.to_string(), name.to_string());
        agent.factory_session = Some(session.to_string());
        agent.role = role;
        agent
    }

    #[test]
    fn factory_supervisor_check_reports_one_per_active_session() {
        use crate::types::AgentRole;
        let agents = vec![
            factory_agent("sup-a", "supervisor-a", "factory-a", AgentRole::Supervisor),
            factory_agent("worker-a", "worker-a", "factory-a", AgentRole::Worker),
        ];
        let checks = factory_supervisor_checks(&agents);
        assert_eq!(checks.len(), 1);
        assert!(matches!(checks[0].status, CheckStatus::Ok));
        assert_eq!(checks[0].name, "factory session factory-a");

        assert!(checks[0].message.contains("supervisor-a"));
    }

    #[test]
    fn factory_supervisor_check_flags_zero_and_multiple() {
        use crate::types::AgentRole;
        let agents = vec![
            factory_agent("worker-a", "worker-a", "factory-zero", AgentRole::Worker),
            factory_agent(
                "sup-b1",
                "supervisor-b1",
                "factory-many",
                AgentRole::Supervisor,
            ),
            factory_agent(
                "sup-b2",
                "supervisor-b2",
                "factory-many",
                AgentRole::Supervisor,
            ),
        ];
        let checks = factory_supervisor_checks(&agents);
        assert_eq!(checks.len(), 2);
        assert!(matches!(checks[0].status, CheckStatus::Warning));

        assert!(matches!(checks[1].status, CheckStatus::Warning));
    }

    #[test]
    fn factory_supervisor_check_ignores_stale_historical_rows() {
        use crate::types::{AgentRole, AgentStatus};
        let current = factory_agent(
            "sup-current",
            "supervisor-current",
            "factory-restarted",
            AgentRole::Supervisor,
        );
        let mut predecessor = factory_agent(
            "sup-old",
            "supervisor-old",
            "factory-restarted",
            AgentRole::Supervisor,
        );
        predecessor.status = AgentStatus::Stale;
        let checks = factory_supervisor_checks(&[current, predecessor]);
        assert_eq!(checks.len(), 1);
        assert!(matches!(checks[0].status, CheckStatus::Ok));
    }

    #[test]
    fn two_live_supervisor_sessions_add_an_overlap_warning_beside_green_session_checks() {
        use crate::types::AgentRole;
        let agents = vec![
            factory_agent(
                "sup-incumbent",
                "noble-koala-5",
                "gabber-gentle-hawk-71",
                AgentRole::Supervisor,
            ),
            factory_agent(
                "sup-newcomer",
                "gentle-falcon-66",
                "gabber-witty-panda-98",
                AgentRole::Supervisor,
            ),
        ];

        let checks = factory_supervisor_checks(&agents);
        assert_eq!(checks.len(), 2);
        let rendered: Vec<String> = checks
            .iter()
            .map(|check| format!("{}: {}", check.name, check.message))
            .collect();
        assert!(
            checks.iter().all(|c| matches!(c.status, CheckStatus::Ok)),
            "each session alone is well-formed: {rendered:?}"
        );

        let warning = crate::factory_supervisor_overlap::shared_clone_warning(
            &agents,
            Path::new("/home/pippenz/Petrastella/gabber-studio/.cas"),
            chrono::Utc::now(),
        )
        .expect("two live supervisor sessions on one clone must warn");

        assert!(warning.contains("/home/pippenz/Petrastella/gabber-studio"));
        assert!(warning.contains("gabber-gentle-hawk-71/noble-koala-5"));
        assert!(warning.contains("gabber-witty-panda-98/gentle-falcon-66"));
    }

    #[test]
    fn one_live_supervisor_session_adds_no_overlap_warning() {
        use crate::types::AgentRole;
        let agents = vec![
            factory_agent("sup-a", "supervisor-a", "factory-a", AgentRole::Supervisor),
            factory_agent("worker-a", "worker-a", "factory-a", AgentRole::Worker),
        ];
        assert!(
            crate::factory_supervisor_overlap::shared_clone_warning(
                &agents,
                Path::new("/repo/.cas"),
                chrono::Utc::now(),
            )
            .is_none()
        );
    }

    #[test]
    fn session_start_budget_row_requires_512_bytes_of_headroom() {
        let hard_ceiling = crate::builtins::SUPERVISOR_GUIDANCE_HARD_CEILING_BYTES;
        let minimum = crate::hooks::handlers::session_budget::SESSION_START_MIN_HEADROOM_BYTES;

        let at_floor = session_start_budget_check_for(hard_ceiling - minimum);
        assert!(matches!(at_floor.status, CheckStatus::Ok));

        let below_floor = session_start_budget_check_for(hard_ceiling - minimum + 1);
        assert!(matches!(below_floor.status, CheckStatus::Warning));
    }

    #[test]
    fn prompt_hook_row_reports_observed_silence_and_ignores_old_sessions() {
        let temp = tempfile::tempdir().unwrap();
        assert!(matches!(prompt_hook_check(temp.path()).status, CheckStatus::Ok));
        let directory = temp.path().join("turn-context");
        fs::create_dir(&directory).unwrap();
        let now = chrono::Utc::now().timestamp();
        for (name, count, timestamp) in [("recent", 3, now), ("expired", 9, now - 90_000)] {
            fs::write(directory.join(format!("{name}.json")), serde_json::json!({"delivered": [], "silent_prompts": count, "updated_at": timestamp}).to_string()).unwrap();
        }
        let check = prompt_hook_check(temp.path());
        assert!(matches!(check.status, CheckStatus::Warning));
    }
}
