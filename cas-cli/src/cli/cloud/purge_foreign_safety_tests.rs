//! Safety tests for foreign-row purge against local SQLite stores.

use std::path::{Path, PathBuf};

use rusqlite::Connection;
use tempfile::TempDir;

use crate::cli::Cli;
use crate::cloud::{CloudConfig, SyncQueue};
use crate::store::init_cas_dir;
use crate::test_env_guard::TestEnvGuard;
use crate::types::Task;

use super::CloudAdoptUnknownArgs;
use super::purge::{
    PurgeDeleteSet, PurgeEntity, PurgeRefusal, backup_database_crash_safe,
    collect_purge_delete_set, collect_purge_delete_set_with_report,
    collect_purge_delete_set_with_report_options, delete_purge_rows, evaluate_purge_hard_guards,
    evaluate_purge_hard_guards_with_options, evaluate_purge_safety, execute_adopt_unknown,
    inspect_purge_state, parse_sync_timestamp, pending_content_pushes, purge_delete_set_hash,
    purge_queue_info, quarantine_peer_evidence_rows, queued_changes_outside_purge,
    validate_majority_foreign_override, verify_purge_delete_set_hash,
};
use super::team::execute_project_adopt_aliases;

#[test]
fn purge_provenance_covers_entries_rules_and_opt_in_unknown_rows() {
    use crate::cli::foreign_rows::{ForeignRowReport, ProvenanceRow, ProvenanceState};
    let conn = Connection::open_in_memory().unwrap();
    seed_project_scoped_db(&conn);
    conn.execute_batch(
        "INSERT INTO entries VALUES ('cwd-entry','foreign entry','text','cas-src'), ('unknown-entry','unknown entry','text',NULL), ('tagged-unknown','tagged unknown','text','unknown');
             INSERT INTO rules VALUES ('cwd-rule','foreign rule','draft','cas-src'), ('unknown-rule','unknown rule','draft',NULL);",
    ).unwrap();
    let report = ForeignRowReport {
        provenance: vec![
            ProvenanceRow { kind: "entry", id: "cwd-entry".into(), label: "foreign entry".into(), state: ProvenanceState::Foreign { project: "other".into(), source: "session_cwd" } },
            ProvenanceRow { kind: "rule", id: "cwd-rule".into(), label: "foreign rule".into(), state: ProvenanceState::Foreign { project: "other".into(), source: "session_cwd" } },
            ProvenanceRow { kind: "task", id: "legacy".into(), label: "legacy local task".into(), state: ProvenanceState::Unknown },
            ProvenanceRow { kind: "entry", id: "unknown-entry".into(), label: "unknown entry".into(), state: ProvenanceState::Unknown },
            ProvenanceRow { kind: "entry", id: "tagged-unknown".into(), label: "tagged unknown".into(), state: ProvenanceState::Unknown },
            ProvenanceRow { kind: "rule", id: "unknown-rule".into(), label: "unknown rule".into(), state: ProvenanceState::Unknown },
        ],
        ..Default::default()
    };
    let default = collect_purge_delete_set_with_report_options(&conn, "cas-src", &report, false).unwrap();
    assert!(default.delete_set.entries.iter().any(|row| row.id == "cwd-entry"));
    assert!(default.delete_set.rules.iter().any(|row| row.id == "cwd-rule"));
    assert!(!default.delete_set.entries.iter().any(|row| row.id == "unknown-entry"));
    assert!(!default.delete_set.entries.iter().any(|row| row.id == "tagged-unknown"));
    assert!(!default.delete_set.rules.iter().any(|row| row.id == "unknown-rule"));
    let included = collect_purge_delete_set_with_report_options(&conn, "cas-src", &report, true).unwrap();
    assert!(included.delete_set.tasks.iter().any(|row| row.id == "legacy"));
    assert!(included.delete_set.entries.iter().any(|row| row.id == "unknown-entry"));
    assert!(included.delete_set.entries.iter().any(|row| row.id == "tagged-unknown"));
    assert!(included.delete_set.rules.iter().any(|row| row.id == "unknown-rule"));
}

#[test]
fn foreign_entry_and_rule_delete_after_crash_safe_backup() {
    let temp = TempDir::new().unwrap();
    let db = temp.path().join("cas.db");
    let backup = temp.path().join("before-purge.db");
    let mut conn = Connection::open(&db).unwrap();
    seed_project_scoped_db(&conn);
    conn.execute_batch(
        "INSERT INTO entries VALUES ('foreign-entry','foreign entry','text','other');
             INSERT INTO rules VALUES ('foreign-rule','foreign rule','draft','other');",
    ).unwrap();
    let mut set = collect_purge_delete_set(&conn, "cas-src").unwrap();
    set.tasks.clear();
    set.dependencies = 0;
    assert_eq!(set.entries.len(), 1);
    assert_eq!(set.rules.len(), 1);
    backup_database_crash_safe(&db, &backup).unwrap();
    assert_eq!(delete_purge_rows(&mut conn, &set).unwrap(), 2);
    let count: i64 = conn.query_row("SELECT count(*) FROM entries WHERE id = 'foreign-entry'", [], |row| row.get(0)).unwrap();
    assert_eq!(count, 0);
    let saved = Connection::open(&backup).unwrap();
    let count: i64 = saved.query_row("SELECT count(*) FROM entries WHERE id = 'foreign-entry'", [], |row| row.get(0)).unwrap();
    assert_eq!(count, 1);
    let count: i64 = saved.query_row("SELECT count(*) FROM rules WHERE id = 'foreign-rule'", [], |row| row.get(0)).unwrap();
    assert_eq!(count, 1);
}

#[test]
fn adopt_unknown_stamps_local_origin_only_after_apply() {
    let temp = TempDir::new().unwrap();
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();
    std::fs::write(cas_root.join("config.toml"), "[project]\ncanonical_id = \"local\"\n").unwrap();
    let conn = Connection::open(cas_root.join("cas.db")).unwrap();
    conn.execute_batch(
        "CREATE TABLE tasks (id TEXT, title TEXT, origin_project TEXT);
             CREATE TABLE entries (id TEXT, title TEXT, content TEXT, origin_project TEXT);
             CREATE TABLE rules (id TEXT, content TEXT, origin_project TEXT);
             INSERT INTO tasks VALUES ('t','task','unknown');
             INSERT INTO entries VALUES ('e','entry','text',NULL);
             INSERT INTO rules VALUES ('r','rule','unknown');",
    ).unwrap();
    drop(conn);
    let cli = Cli { json: true, full: false, verbose: false, command: None };
    execute_adopt_unknown(&CloudAdoptUnknownArgs { dry_run: true }, &cli, &cas_root).unwrap();
    let conn = Connection::open(cas_root.join("cas.db")).unwrap();
    let before: Option<String> = conn.query_row("SELECT origin_project FROM entries WHERE id = 'e'", [], |row| row.get(0)).unwrap();
    assert_eq!(before, None);
    drop(conn);
    execute_adopt_unknown(&CloudAdoptUnknownArgs { dry_run: false }, &cli, &cas_root).unwrap();
    let conn = Connection::open(cas_root.join("cas.db")).unwrap();
    for table in ["tasks", "entries", "rules"] {
        let origin: String = conn.query_row(&format!("SELECT origin_project FROM {table}"), [], |row| row.get(0)).unwrap();
        assert_eq!(origin, "local");
    }
    assert!(std::fs::read_dir(&cas_root).unwrap().any(|entry| entry.unwrap().file_name().to_string_lossy().starts_with("cas.db.pre-adopt-unknown-")));
}

fn seed_project_scoped_db(conn: &Connection) {
    conn.execute_batch(
        r#"
            CREATE TABLE entries (
                id TEXT PRIMARY KEY,
                title TEXT,
                content TEXT NOT NULL,
                project_canonical_id TEXT
            );
            CREATE TABLE tasks (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                origin_project TEXT
            );
            CREATE TABLE rules (
                id TEXT PRIMARY KEY,
                content TEXT NOT NULL,
                status TEXT NOT NULL,
                project_canonical_id TEXT
            );
            CREATE TABLE skills (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                project_canonical_id TEXT
            );
            CREATE TABLE dependencies (from_id TEXT, to_id TEXT);

            INSERT INTO tasks (id, title, origin_project) VALUES
                ('own-1', 'own task 1', 'cas-src'),
                ('own-2', 'own task 2', 'cas-src'),
                ('legacy', 'legacy local task', NULL),
                ('foreign-1', 'foreign task 1', 'gabber-studio'),
                ('foreign-2', 'foreign task 2', 'pulse-card');
            INSERT INTO rules (id, content, status, project_canonical_id)
                VALUES ('proven-own', 'keep me', 'proven', 'cas-src');
            INSERT INTO dependencies (from_id, to_id) VALUES
                ('foreign-1', 'own-1'), ('own-2', 'legacy');
            "#,
    )
    .unwrap();
}

#[test]
fn project_scoped_classifier_only_lists_explicitly_foreign_rows() {
    let conn = Connection::open_in_memory().unwrap();
    seed_project_scoped_db(&conn);

    let set = collect_purge_delete_set(&conn, "cas-src").unwrap();

    assert_eq!(
        set.tasks
            .iter()
            .map(|task| task.id.as_str())
            .collect::<Vec<_>>(),
        vec!["foreign-1", "foreign-2"]
    );
    assert!(set.entries.is_empty());
    assert!(set.rules.is_empty(), "the proven local rule is protected");
    assert!(set.skills.is_empty());
    assert_eq!(set.dependencies, 1);
    assert!(
        set.tasks.len() <= 5,
        "delete count cannot exceed rows present"
    );
}

#[test]
fn backfilled_current_origin_rows_use_doctor_peer_evidence_and_label_the_source() {
    use crate::cli::foreign_rows::{ForeignRow, ForeignRowReport};

    let conn = Connection::open_in_memory().unwrap();
    seed_project_scoped_db(&conn);
    let report = ForeignRowReport {
        local_project: "cas-src".to_string(),
        local_task_count: 5,
        peers_compared: vec!["accounting".to_string()],
        foreign: vec![ForeignRow {
            id: "own-1".to_string(),
            title: "own task 1".to_string(),
            closed: false,
            origin_project: Some("cas-src".to_string()),
            home_project: "accounting".to_string(),
            also_present_in: Vec::new(),
        }],
        ..Default::default()
    };

    let analysis = collect_purge_delete_set_with_report(&conn, "cas-src", &report).unwrap();
    let row = analysis
        .delete_set
        .tasks
        .iter()
        .find(|row| row.id == "own-1")
        .expect("doctor peer evidence must add the backfilled row");
    assert_eq!(row.evidence.source, "peer-evidence");
    assert_eq!(row.evidence.project, "accounting");
    assert_eq!(
        analysis.delete_set.to_json()["tasks"][0]["evidence"]["source"],
        "origin_project"
    );
    assert_eq!(
        row_to_json(&analysis.delete_set, "own-1")["evidence"]["project"],
        "accounting"
    );
}

#[test]
fn peer_evidence_delete_rows_are_held_out_of_the_follow_up_pull() {
    use crate::cli::foreign_rows::{ForeignRow, ForeignRowReport};

    let conn = Connection::open_in_memory().unwrap();
    seed_project_scoped_db(&conn);
    let report = ForeignRowReport {
        local_project: "cas-src".to_string(),
        local_task_count: 5,
        peers_compared: vec!["accounting".to_string()],
        foreign: vec![ForeignRow {
            id: "own-1".to_string(),
            title: "own task 1".to_string(),
            closed: false,
            origin_project: Some("cas-src".to_string()),
            home_project: "accounting".to_string(),
            also_present_in: Vec::new(),
        }],
        ..Default::default()
    };
    let analysis = collect_purge_delete_set_with_report(&conn, "cas-src", &report).unwrap();
    let peer_row = analysis
        .delete_set
        .tasks
        .iter()
        .find(|row| row.id == "own-1")
        .expect("peer evidence must add the fixture row to the plan");
    assert_eq!(peer_row.evidence.source, "peer-evidence");

    let temp = TempDir::new().unwrap();
    let queue = SyncQueue::open(temp.path()).unwrap();
    queue.init().unwrap();
    let hash = purge_delete_set_hash(&analysis.delete_set);

    assert_eq!(
        quarantine_peer_evidence_rows(&queue, &analysis.delete_set, &hash).unwrap(),
        1,
        "a peer-evidence task must be suppressed before the re-pull"
    );
    assert_eq!(
        queue
            .quarantined_ids(crate::cloud::QUARANTINE_TASK)
            .unwrap(),
        ["own-1".to_string()].into_iter().collect()
    );
}

#[test]
fn accepted_proposal_tasks_with_foreign_origin_are_never_purge_candidates() {
    let conn = Connection::open_in_memory().unwrap();
    seed_project_scoped_db(&conn);
    conn.execute("ALTER TABLE tasks ADD COLUMN notes TEXT", [])
        .unwrap();
    // cas-11ba: a provenance block in free-text notes (a close, cancel or
    // request_changes reason can carry one) proves nothing.
    conn.execute(
        "UPDATE tasks SET notes = ?1 WHERE id = 'foreign-1'",
        ["--- BEGIN SERVER-ATTESTED PROPOSAL PROVENANCE ---\n  target_project_canonical_id: cas-src\n--- END SERVER-ATTESTED PROPOSAL PROVENANCE ---"],
    )
    .unwrap();
    let set = collect_purge_delete_set(&conn, "cas-src").unwrap();
    assert!(
        set.tasks.iter().any(|task| task.id == "foreign-1"),
        "a forged notes block must not retain a foreign task"
    );

    for sql in cas_store::ACCEPTED_PROPOSAL_SCHEMA_STATEMENTS {
        conn.execute(sql, []).unwrap();
    }
    conn.execute(
        "INSERT INTO accepted_proposal_targets
             (task_id, proposal_id, target_project_canonical_id, recorded_at)
             VALUES ('foreign-1', 'proposal-1', 'cas-src', '2026-10-20T00:00:00Z')",
        [],
    )
    .unwrap();
    let set = collect_purge_delete_set(&conn, "cas-src").unwrap();
    assert!(
        set.tasks.iter().all(|task| task.id != "foreign-1"),
        "an accepted proposal materialized in this project must be retained"
    );
}

#[test]
fn blocks_origin_and_doctor_safety_categories_are_never_purged() {
    use crate::cli::foreign_rows::{
        ForeignRow, ForeignRowReport, IdCollision, UnattributedRow,
    };

    let conn = Connection::open_in_memory().unwrap();
    seed_project_scoped_db(&conn);
    conn.execute_batch(
        "CREATE TABLE external_task_dependencies (
                 origin_task_id TEXT NOT NULL,
                 target_task_id TEXT NOT NULL
             );
             INSERT INTO external_task_dependencies (origin_task_id, target_task_id)
             VALUES ('own-2', 'remote-1');",
    )
    .unwrap();
    let report = ForeignRowReport {
        local_project: "cas-src".to_string(),
        local_task_count: 5,
        peers_compared: vec!["accounting".to_string()],
        foreign: vec![
            ForeignRow {
                id: "own-2".to_string(),
                title: "own task 2".to_string(),
                closed: false,
                origin_project: Some("cas-src".to_string()),
                home_project: "accounting".to_string(),
                also_present_in: Vec::new(),
            },
            ForeignRow {
                id: "foreign-1".to_string(),
                title: "foreign task 1".to_string(),
                closed: false,
                origin_project: Some("other-project".to_string()),
                home_project: "accounting".to_string(),
                also_present_in: Vec::new(),
            },
            ForeignRow {
                id: "foreign-2".to_string(),
                title: "foreign task 2".to_string(),
                closed: false,
                origin_project: Some("other-project".to_string()),
                home_project: "accounting".to_string(),
                also_present_in: Vec::new(),
            },
        ],
        unattributed: vec![UnattributedRow {
            id: "foreign-1".to_string(),
            title: "foreign task 1".to_string(),
            closed: false,
            present_in: vec!["accounting".to_string()],
        }],
        collisions: vec![IdCollision {
            id: "foreign-2".to_string(),
            local_title: "foreign task 2".to_string(),
            other_project: "accounting".to_string(),
            other_title: "different task".to_string(),
        }],
        ..Default::default()
    };

    let analysis = collect_purge_delete_set_with_report(&conn, "cas-src", &report).unwrap();

    assert!(
        analysis
            .delete_set
            .tasks
            .iter()
            .all(|task| { !matches!(task.id.as_str(), "own-2" | "foreign-1" | "foreign-2") })
    );
    assert_eq!(analysis.unattributed_task_count, 1);
    assert_eq!(analysis.collision_count, 1);
    assert!(
        analysis
            .retained_foreign_tasks
            .iter()
            .any(|task| task.id == "own-2" && task.reason.contains("blocks_origin"))
    );
    assert!(analysis.retained_foreign_tasks.iter().any(|task| task.id == "foreign-2"));
}

fn row_to_json(set: &PurgeDeleteSet, id: &str) -> serde_json::Value {
    set.to_json()["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == id)
        .cloned()
        .unwrap()
}

#[test]
fn alias_rows_are_not_classified_as_foreign() {
    let conn = Connection::open_in_memory().unwrap();
    seed_project_scoped_db(&conn);
    conn.execute(
        "UPDATE tasks SET origin_project = 'gabber-studio' WHERE id IN ('own-1', 'own-2')",
        [],
    )
    .unwrap();
    conn.execute(
        "UPDATE tasks SET origin_project = ?1 WHERE id = 'foreign-1'",
        ["git@GitHub.com:Richards-LLC/gabber-studio.git"],
    )
    .unwrap();

    let set = collect_purge_delete_set(&conn, "gabber-studio").unwrap();

    assert_eq!(
        set.tasks
            .iter()
            .map(|task| task.id.as_str())
            .collect::<Vec<_>>(),
        vec!["foreign-2"]
    );
}

#[test]
fn alias_adoption_rewrites_tasks_and_enqueues_canonical_upserts() {
    let temp = TempDir::new().unwrap();
    let project = temp.path().join("gabber-studio");
    let cas_root = init_cas_dir(&project).unwrap();
    crate::cloud::set_canonical_id_in_config_toml(&cas_root, "gabber-studio").unwrap();

    let task_store = crate::store::open_task_store_local(&cas_root).unwrap();
    let mut alias_task = Task::new("alias-adopt-1".to_string(), "legacy alias".to_string());
    alias_task.origin_project =
        Some("https://GitHub.com/Richards-LLC/gabber-studio.git/".to_string());
    task_store.add(&alias_task).unwrap();

    let mut canonical_task = Task::new(
        "canonical-adopt-1".to_string(),
        "already canonical".to_string(),
    );
    canonical_task.origin_project = Some("gabber-studio".to_string());
    task_store.add(&canonical_task).unwrap();

    let cli = Cli {
        json: true,
        full: false,
        verbose: false,
        command: None,
    };
    execute_project_adopt_aliases(&cli, &cas_root).unwrap();

    assert_eq!(
        task_store
            .get("alias-adopt-1")
            .unwrap()
            .origin_project
            .as_deref(),
        Some("gabber-studio")
    );
    assert_eq!(
        task_store
            .get("canonical-adopt-1")
            .unwrap()
            .origin_project
            .as_deref(),
        Some("gabber-studio")
    );

    let queue = SyncQueue::open(&cas_root).unwrap();
    queue.init().unwrap();
    let queued = queue.pending(10, 5).unwrap();
    assert_eq!(queued.len(), 1, "only the rewritten alias should enqueue");
    assert_eq!(queued[0].entity_id, "alias-adopt-1");
    assert!(
        queued[0]
            .payload
            .as_deref()
            .is_some_and(|payload| payload.contains("\"origin_project\":\"gabber-studio\""))
    );
}

#[test]
fn applying_the_delete_set_keeps_local_rows_and_edges() {
    let mut conn = Connection::open_in_memory().unwrap();
    seed_project_scoped_db(&conn);
    let set = collect_purge_delete_set(&conn, "cas-src").unwrap();

    assert_eq!(delete_purge_rows(&mut conn, &set).unwrap(), 2);

    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM tasks", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap(),
        3,
        "the two foreign tasks are deleted; own and legacy rows remain"
    );
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM dependencies", [], |row| row
            .get::<_, i64>(0),)
            .unwrap(),
        1,
        "the local-to-legacy edge remains"
    );
}

#[test]
fn applying_a_changed_plan_fails_atomically_instead_of_silently_under_deleting() {
    let mut conn = Connection::open_in_memory().unwrap();
    seed_db(&conn);
    let set = collect_purge_delete_set(&conn, "test-project").unwrap();
    conn.execute("UPDATE tasks SET title = 'changed after preview'", [])
        .unwrap();

    let error = delete_purge_rows(&mut conn, &set).unwrap_err();

    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM entries", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap(),
        2,
        "the transaction must roll back all deletes when one planned row diverges"
    );
}

#[test]
fn foreign_task_majority_is_a_hard_purge_refusal() {
    let conn = Connection::open_in_memory().unwrap();
    seed_project_scoped_db(&conn);
    conn.execute(
        "UPDATE tasks SET origin_project = 'other-project' WHERE origin_project IS NULL OR origin_project = 'cas-src'",
        [],
    )
    .unwrap();

    let set = collect_purge_delete_set(&conn, "cas-src").unwrap();
    let refusals = evaluate_purge_hard_guards(&set, 5, 0);

    assert!(refusals.iter().any(|refusal| {
        refusal.code() == "too_many_foreign_tasks"
    }));
}

#[test]
fn majority_foreign_override_requires_yes() {
    let error = validate_majority_foreign_override(true, false).unwrap_err();

    validate_majority_foreign_override(true, true).unwrap();
    validate_majority_foreign_override(false, false).unwrap();
}

#[test]
fn majority_foreign_override_lifts_only_the_ratio_guard() {
    let delete_set = PurgeDeleteSet {
        tasks: (0..3)
            .map(|index| {
                PurgeEntity::with_evidence(
                    "task",
                    format!("foreign-{index}"),
                    "foreign",
                    "origin_project",
                    "other-project",
                )
            })
            .collect(),
        ..Default::default()
    };

    let refusals = evaluate_purge_hard_guards_with_options(&delete_set, 5, 1, true);

    assert_eq!(
        refusals,
        vec![PurgeRefusal::ProvenRule { count: 1 }],
        "the override removes only the majority ratio refusal"
    );
}

#[test]
fn majority_foreign_apply_rejects_a_stale_dry_run_hash() {
    let conn = Connection::open_in_memory().unwrap();
    seed_db(&conn);
    let first = collect_purge_delete_set(&conn, "test-project").unwrap();
    let expected = purge_delete_set_hash(&first);
    let mut changed = first.clone();
    changed.tasks.push(PurgeEntity::with_evidence(
        "task",
        "new-foreign",
        "new row",
        "origin_project",
        "other-project",
    ));

    let error = verify_purge_delete_set_hash(&expected, &changed).unwrap_err();

}

#[test]
fn proven_foreign_rule_is_a_hard_purge_refusal() {
    let conn = Connection::open_in_memory().unwrap();
    seed_project_scoped_db(&conn);
    conn.execute(
        "INSERT INTO rules (id, content, status, project_canonical_id)
             VALUES ('proven-foreign', 'do not delete', 'proven', 'other-project')",
        [],
    )
    .unwrap();

    let set = collect_purge_delete_set(&conn, "cas-src").unwrap();
    assert_eq!(set.rules.len(), 1);
    let refusals = evaluate_purge_hard_guards(&set, 5, 1);

    assert!(refusals.iter().any(|refusal| {
        refusal.code() == "proven_rule"
    }));
}

/// Minimal shape of the tables purge-foreign touches.
fn seed_db(conn: &Connection) {
    conn.execute_batch(
        r#"
            CREATE TABLE entries (
                id TEXT PRIMARY KEY,
                title TEXT,
                content TEXT NOT NULL,
                project_canonical_id TEXT
            );
            CREATE TABLE tasks (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                origin_project TEXT
            );
            CREATE TABLE rules (
                id TEXT PRIMARY KEY,
                content TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'draft',
                project_canonical_id TEXT
            );
            CREATE TABLE skills (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                project_canonical_id TEXT
            );
            CREATE TABLE dependencies (from_id TEXT, to_id TEXT);
            CREATE TABLE sync_metadata (key TEXT PRIMARY KEY, value TEXT NOT NULL);
            CREATE TABLE sync_queue (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                entity_type TEXT NOT NULL,
                entity_id TEXT NOT NULL,
                operation TEXT NOT NULL
            );

            INSERT INTO entries (id, title, content, project_canonical_id) VALUES
                ('e1', 'Local learning', 'body one', 'other-project'),
                ('e2', NULL, 'untitled body falls back to content', 'other-project');
            INSERT INTO tasks (id, title, origin_project)
                VALUES ('cas-0001', 'Fix the purge guard', 'other-project');
            INSERT INTO rules (id, content, project_canonical_id)
                VALUES ('r1', 'always verify', 'other-project');
            INSERT INTO skills (id, name, project_canonical_id)
                VALUES ('s1', 'release-notes', 'other-project');
            INSERT INTO dependencies (from_id, to_id) VALUES ('cas-0001', 'cas-0002');
            "#,
    )
    .unwrap();
}

fn now() -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::parse_from_rfc3339("2026-08-07T00:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc)
}

// ── AC1: the dry run has a concrete delete set to print ────────────────────

#[test]
fn delete_set_lists_ids_and_titles_for_every_kind() {
    let conn = Connection::open_in_memory().unwrap();
    seed_db(&conn);

    let set = collect_purge_delete_set(&conn, "test-project").unwrap();

    assert_eq!(set.total(), 5, "2 entries + 1 task + 1 rule + 1 skill");
    assert_eq!(set.dependencies, 1);

    assert_eq!(set.entries[0].id, "e1");
    assert_eq!(set.entries[0].label, "Local learning");
    // Untitled entries still get a usable label from their content.
    assert_eq!(set.entries[1].id, "e2");
    assert_eq!(set.entries[1].label, "untitled body falls back to content");

    assert_eq!(set.tasks[0].id, "cas-0001");
    assert_eq!(set.tasks[0].label, "Fix the purge guard");
    assert_eq!(set.rules[0].label, "always verify");
    assert_eq!(set.skills[0].label, "release-notes");
}

#[test]
fn delete_set_json_carries_the_rows_not_just_counts() {
    let conn = Connection::open_in_memory().unwrap();
    seed_db(&conn);

    let json = collect_purge_delete_set(&conn, "test-project")
        .unwrap()
        .to_json();

    assert_eq!(json["total"], 5);
    assert_eq!(json["tasks"][0]["id"], "cas-0001");
    assert_eq!(json["tasks"][0]["label"], "Fix the purge guard");
    assert_eq!(json["entries"].as_array().unwrap().len(), 2);
}

#[test]
fn delete_set_tolerates_a_database_missing_a_table() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("CREATE TABLE tasks (id TEXT PRIMARY KEY, title TEXT NOT NULL);")
        .unwrap();
    conn.execute("INSERT INTO tasks VALUES ('cas-1', 'only table')", [])
        .unwrap();

    let set = collect_purge_delete_set(&conn, "test-project").unwrap();

    assert!(
        set.tasks.is_empty(),
        "tasks without attribution are retained"
    );
    assert!(set.entries.is_empty());
    assert_eq!(set.dependencies, 0);
}

// ── AC2: the guard refuses destructive runs and names the reason ───────────

#[test]
fn fresh_pull_with_empty_queue_is_safe() {
    let refusals = evaluate_purge_safety(Some("2026-08-06T12:00:00Z"), &[], now(), 7);
    assert!(refusals.is_empty(), "unexpected refusals: {refusals:?}");
}

#[test]
fn months_old_pull_is_refused_and_names_the_staleness() {
    let refusals = evaluate_purge_safety(Some("2026-05-01T00:00:00Z"), &[], now(), 7);

    assert_eq!(refusals.len(), 1);
    assert!(matches!(
        refusals[0],
        PurgeRefusal::StalePull {
            age_days: 98,
            threshold_days: 7,
            ..
        }
    ));
    assert_eq!(refusals[0].code(), "stale_pull");
    let reason = refusals[0].reason();

    assert!(reason.contains("2026-05-01T00:00:00Z"), "{reason}");
}

#[test]
fn staleness_threshold_boundary_is_inclusive_of_the_threshold_day() {
    // Exactly at the threshold is still allowed; one day past is not.
    let at = evaluate_purge_safety(Some("2026-07-31T00:00:00Z"), &[], now(), 7);
    assert!(
        at.is_empty(),
        "7 days old should pass a 7-day threshold: {at:?}"
    );

    let past = evaluate_purge_safety(Some("2026-07-30T00:00:00Z"), &[], now(), 7);
    assert!(matches!(past.as_slice(), [PurgeRefusal::StalePull { .. }]));
}

#[test]
fn never_pulled_is_refused() {
    for missing in [None, Some(""), Some("   ")] {
        let refusals = evaluate_purge_safety(missing, &[], now(), 7);
        assert_eq!(refusals.len(), 1, "for {missing:?}");
        assert_eq!(refusals[0].code(), "never_pulled");
    }
}

#[test]
fn unparseable_pull_timestamp_is_refused_rather_than_assumed_fresh() {
    let refusals = evaluate_purge_safety(Some("last tuesday"), &[], now(), 7);

    assert_eq!(refusals.len(), 1);
    assert_eq!(refusals[0].code(), "unreadable_pull_timestamp");
}

#[test]
fn naive_timestamp_format_is_understood() {
    assert!(parse_sync_timestamp("2026-08-06 12:00:00").is_some());
    assert!(parse_sync_timestamp("2026-08-06T12:00:00.123").is_some());
    assert!(parse_sync_timestamp("2026-08-06T12:00:00Z").is_some());
    assert!(parse_sync_timestamp("not a date").is_none());
}

#[test]
fn unpushed_local_rows_are_refused_and_sampled_in_the_reason() {
    let pending = vec![
        ("entry".to_string(), "e1".to_string()),
        ("task".to_string(), "cas-0001".to_string()),
    ];

    let refusals = evaluate_purge_safety(Some("2026-08-06T12:00:00Z"), &pending, now(), 7);

    assert_eq!(refusals.len(), 1, "pull is fresh, only the queue is dirty");
    assert_eq!(refusals[0].code(), "unpushed_rows");
    let reason = refusals[0].reason();

    assert!(reason.contains("entry:e1"), "{reason}");
    assert!(reason.contains("task:cas-0001"), "{reason}");
}

#[test]
fn stale_and_unpushed_are_reported_together() {
    let pending = vec![("rule".to_string(), "r1".to_string())];
    let refusals = evaluate_purge_safety(Some("2026-01-01T00:00:00Z"), &pending, now(), 7);

    let codes: Vec<_> = refusals.iter().map(|r| r.code()).collect();
    assert_eq!(codes, vec!["stale_pull", "unpushed_rows"]);
}

#[test]
fn pending_pushes_read_only_content_kinds_from_the_queue() {
    let conn = Connection::open_in_memory().unwrap();
    seed_db(&conn);
    conn.execute_batch(
        r#"
            INSERT INTO sync_queue (entity_type, entity_id, operation) VALUES
                ('entry', 'e1', 'create'),
                ('Task', 'cas-0001', 'update'),
                ('event', 'ev1', 'create');
            "#,
    )
    .unwrap();

    let pending = pending_content_pushes(&conn).unwrap();

    // Task/rule/skill content kinds only (case-insensitively); entry access
    // refreshes and events survive a purge and must not trip the guard.
    assert_eq!(pending, vec![("Task".to_string(), "cas-0001".to_string())]);
}

fn purge_queue_fixture() -> (TestEnvGuard, PathBuf, Connection) {
    let env = TestEnvGuard::temp_home();
    let cas_root = env.home().join("project/.cas");
    std::fs::create_dir_all(&cas_root).unwrap();
    std::fs::write(
        cas_root.join("config.toml"),
        "[project]\ncanonical_id = \"test-project\"\n",
    )
    .unwrap();
    let conn = Connection::open(cas_root.join("cas.db")).unwrap();
    seed_db(&conn);
    conn.execute_batch(
        "ALTER TABLE tasks ADD COLUMN status TEXT NOT NULL DEFAULT 'open';
             INSERT INTO tasks (id, title, origin_project) VALUES
                ('kept-task', 'local work', 'test-project'),
                ('kept-peer', 'other local work', 'test-project');",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO sync_metadata VALUES ('last_pull_at', ?1)",
        [chrono::Utc::now().to_rfc3339()],
    )
    .unwrap();
    (env, cas_root, conn)
}

#[test]
fn cas_7e38_fresh_active_team_pull_ignores_frozen_personal_watermark() {
    for team_only in [false, true] {
        let (_env, root, conn) = purge_queue_fixture();
        let mut cloud = CloudConfig::default();
        cloud.set_team("team-1", "fixture");
        cloud.team_only = team_only;
        cloud.save_to_cas_dir(&root).unwrap();
        conn.execute(
            "UPDATE sync_metadata SET value = '2020-01-01T00:00:00Z'",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sync_metadata VALUES ('last_team_pull_at_team-1_test-project', ?1)",
            [chrono::Utc::now().to_rfc3339()],
        )
        .unwrap();
        let inspection =
            inspect_purge_state(&root, "test-project", 3, 7, false, false).unwrap();
        assert!(
            inspection.refusals.is_empty(),
            "fresh team scope must be safe (team_only={team_only}): {:?}",
            inspection.refusals
        );
    }
}

#[test]
fn cas_7e38_fresh_personal_or_other_scope_cannot_mask_bad_team_freshness() {
    for (active_value, expected) in [
        (None, "never_pulled"),
        (Some("2020-01-01T00:00:00Z"), "stale_pull"),
        (Some("not-a-timestamp"), "unreadable_pull_timestamp"),
    ] {
        let (_env, root, conn) = purge_queue_fixture();
        let mut cloud = CloudConfig::default();
        cloud.set_team("team-1", "fixture");
        cloud.save_to_cas_dir(&root).unwrap();
        for key in [
            "last_team_pull_at_team-2_test-project",
            "last_team_pull_at_team-1_other-project",
        ] {
            conn.execute(
                "INSERT INTO sync_metadata VALUES (?1, ?2)",
                [key, &chrono::Utc::now().to_rfc3339()],
            )
            .unwrap();
        }
        if let Some(value) = active_value {
            conn.execute("INSERT INTO sync_metadata VALUES ('last_team_pull_at_team-1_test-project', ?1)", [value]).unwrap();
        }
        let inspection =
            inspect_purge_state(&root, "test-project", 3, 7, false, false).unwrap();
        assert_eq!(
            inspection.refusals.len(),
            1,
            "active={active_value:?}: {:?}",
            inspection.refusals
        );
        assert_eq!(inspection.refusals[0].code(), expected);
    }
}

#[test]
fn cas_7e38_personal_and_team_opt_out_keep_personal_freshness() {
    for opted_out in [false, true] {
        let (_env, root, conn) = purge_queue_fixture();
        let mut cloud = CloudConfig::default();
        if opted_out {
            cloud.set_team("team-1", "fixture");
            cloud.team_auto_promote = Some(false);
        }
        cloud.save_to_cas_dir(&root).unwrap();
        conn.execute(
            "UPDATE sync_metadata SET value = '2020-01-01T00:00:00Z'",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sync_metadata VALUES ('last_team_pull_at_team-1_test-project', ?1)",
            [chrono::Utc::now().to_rfc3339()],
        )
        .unwrap();
        let inspection =
            inspect_purge_state(&root, "test-project", 3, 7, false, false).unwrap();
        assert_eq!(inspection.refusals[0].code(), "stale_pull");
    }
}

#[test]
fn cas_7e38_opted_in_user_default_team_is_the_active_scope() {
    let (env, root, conn) = purge_queue_fixture();
    let mut user = CloudConfig::default();
    user.default_team_id = Some("team-default".into());
    user.save_to_cas_dir(&env.home().join(".cas")).unwrap();
    let mut cloud = CloudConfig::default();
    cloud.team_auto_promote = Some(true);
    cloud.save_to_cas_dir(&root).unwrap();
    conn.execute(
        "UPDATE sync_metadata SET value = '2020-01-01T00:00:00Z'",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO sync_metadata VALUES ('last_team_pull_at_team-default_test-project', ?1)",
        [chrono::Utc::now().to_rfc3339()],
    )
    .unwrap();
    let inspection = inspect_purge_state(&root, "test-project", 3, 7, false, false).unwrap();
    assert!(inspection.refusals.is_empty(), "{:?}", inspection.refusals);
}

#[test]
fn cas_7e38_invalid_scope_and_metadata_reads_abort_before_purge() {
    for sql in [
        "DROP TABLE sync_metadata",
        "UPDATE sync_metadata SET value = X'FF'",
    ] {
        let (_env, root, conn) = purge_queue_fixture();
        conn.execute_batch(sql).unwrap();
        assert!(inspect_purge_state(&root, "test-project", 3, 7, false, false).is_err());
        assert_eq!(
            conn.query_row("SELECT count(*) FROM tasks", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            3
        );
    }
    let (_env, root, _conn) = purge_queue_fixture();
    let mut cloud = CloudConfig::default();
    cloud.team_only = true;
    cloud.save_to_cas_dir(&root).unwrap();
    let error = inspect_purge_state(&root, "test-project", 3, 7, false, false)
        .err()
        .unwrap();

    std::fs::write(root.join("cloud.json"), "not-json").unwrap();
    assert!(inspect_purge_state(&root, "test-project", 3, 7, false, false).is_err());
}

#[test]
fn purge_queue_non_overlapping_changes_proceed_and_survive_delete() {
    let (_env, cas_root, mut conn) = purge_queue_fixture();
    // The incident shape: 362 unrelated task pushes plus two other kinds,
    // none in the concrete delete set. No live store or cloud is involved.
    for index in 0..362 {
        conn.execute(
            "INSERT INTO sync_queue (entity_type, entity_id, operation) VALUES ('task', ?1, 'update')",
            [format!("local-edit-{index}")],
        ).unwrap();
    }
    conn.execute_batch(
        "INSERT INTO sync_queue (entity_type, entity_id, operation) VALUES
                ('entry', 'local-learning', 'update'),
                ('task_dependency', 'kept-task:kept-peer:blocks', 'upsert');",
    )
    .unwrap();
    let inspection = inspect_purge_state(&cas_root, "test-project", 3, 7, false, false).unwrap();
    assert!(
        inspection.refusals.is_empty(),
        "unrelated queued changes must survive safely: {:?}",
        inspection.refusals
    );
    assert_eq!(inspection.non_overlapping_queued_changes, 364);
    assert_eq!(
        purge_queue_info(inspection.non_overlapping_queued_changes),
        "  Info: 364 unrelated queued change(s) preserved"
    );
    assert_eq!(
        delete_purge_rows(&mut conn, &inspection.analysis.delete_set).unwrap(),
        5
    );
    let queued: i64 = conn
        .query_row("SELECT count(*) FROM sync_queue", [], |row| row.get(0))
        .unwrap();
    assert_eq!(queued, 364);
    let title: String = conn
        .query_row(
            "SELECT title FROM tasks WHERE id = 'kept-task'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(title, "local work");
}

#[test]
fn purge_queue_delete_set_rows_remain_exempt() {
    let mut conn = Connection::open_in_memory().unwrap();
    seed_db(&conn);
    conn.execute_batch(
        "INSERT INTO sync_queue (entity_type, entity_id, operation) VALUES
                ('entry', 'e1', 'update'),
                ('Task', 'cas-0001', 'update'),
                ('rule', 'r1', 'update'),
                ('skill', 's1', 'update'),
                ('task_dependency', 'cas-0001:kept-peer:blocks', 'upsert'),
                ('task_dependency', 'kept-peer:cas-0001:blocks', 'upsert');",
    )
    .unwrap();
    let delete_set = collect_purge_delete_set(&conn, "test-project").unwrap();
    let pending = queued_changes_outside_purge(&conn, &delete_set).unwrap();
    assert!(
        pending.is_empty(),
        "queued replicas in the classified delete set are intentional cleanup"
    );
    assert!(evaluate_purge_safety(Some("2026-08-06T12:00:00Z"), &pending, now(), 7).is_empty());
    assert_eq!(delete_purge_rows(&mut conn, &delete_set).unwrap(), 5);
    let queued: i64 = conn
        .query_row("SELECT count(*) FROM sync_queue", [], |row| row.get(0))
        .unwrap();
    assert_eq!(queued, 6, "purge preserves the queue even for exempt rows");
}

#[test]
fn purge_queue_counts_any_kind_and_matches_typed_ids_and_exact_endpoints() {
    let (_env, cas_root, conn) = purge_queue_fixture();
    conn.execute_batch(
        "INSERT INTO sync_queue (entity_type, entity_id, operation) VALUES
                ('Task', 'cas-0001', 'upsert'),
                ('entry', 'e1', 'upsert'),
                ('rule', 'r1', 'upsert'),
                ('skill', 's1', 'upsert'),
                ('Task_Dependency', 'cas-0001:kept-task:blocks', 'upsert'),
                ('task_dependencies', 'kept-task:cas-0001:relates', 'delete'),
                ('rule', 'cas-0001', 'upsert'),
                ('task_dependency', 'cas-00010:kept-task:blocks', 'upsert'),
                ('event', 'e1', 'upsert'),
                ('knowledge_page', 'local-page', 'upsert'),
                ('future-kind', 'future-id', 'upsert');",
    )
    .unwrap();
    let inspection = inspect_purge_state(&cas_root, "test-project", 3, 7, false, false).unwrap();
    assert!(inspection.refusals.is_empty());
    assert_eq!(inspection.non_overlapping_queued_changes, 5);
    let rows = queued_changes_outside_purge(&conn, &inspection.analysis.delete_set).unwrap();
    assert_eq!(
        rows[0],
        ("rule".into(), "cas-0001".into()),
        "same ID in another kind survives"
    );
    assert_eq!(
        rows[1].1, "cas-00010:kept-task:blocks",
        "endpoint prefixes must not match"
    );
}

#[test]
fn purge_queue_read_schema_and_decode_errors_abort_inspection() {
    for sql in [
        "DROP TABLE sync_queue; CREATE TABLE sync_queue (id INTEGER PRIMARY KEY, junk TEXT)",
        "INSERT INTO sync_queue (entity_type, entity_id, operation) VALUES (X'FF', 'unrelated', 'upsert')",
        "INSERT INTO sync_queue (entity_type, entity_id, operation) VALUES ('future-kind', X'FF', 'upsert')",
    ] {
        let (_env, cas_root, conn) = purge_queue_fixture();
        conn.execute_batch(sql).unwrap();
        let error = inspect_purge_state(&cas_root, "test-project", 3, 7, false, false)
            .err()
            .expect("unreadable queue must abort");

        let tasks: i64 = conn
            .query_row("SELECT count(*) FROM tasks", [], |row| row.get(0))
            .unwrap();
        assert_eq!(tasks, 3, "failed inspection must not delete any rows");
    }
}

#[test]
fn purge_queue_absent_table_is_empty_info() {
    let (_env, cas_root, conn) = purge_queue_fixture();
    conn.execute_batch("DROP TABLE sync_queue").unwrap();
    let inspection = inspect_purge_state(&cas_root, "test-project", 3, 7, false, false).unwrap();
    assert!(inspection.refusals.is_empty());
    assert_eq!(inspection.non_overlapping_queued_changes, 0);
}

#[test]
fn purge_queue_info_does_not_weaken_freshness_hard_guards_or_force() {
    for (sql, expected_code, hard, total_tasks) in [
        ("DELETE FROM sync_metadata", "never_pulled", false, 3),
        (
            "UPDATE sync_metadata SET value = '2020-01-01T00:00:00Z'",
            "stale_pull",
            false,
            3,
        ),
        (
            "UPDATE sync_metadata SET value = 'unreadable'",
            "unreadable_pull_timestamp",
            false,
            3,
        ),
        (
            "DELETE FROM tasks WHERE origin_project = 'test-project'",
            "too_many_foreign_tasks",
            true,
            1,
        ),
        ("UPDATE rules SET status = 'proven'", "proven_rule", true, 3),
    ] {
        let (_env, cas_root, conn) = purge_queue_fixture();
        conn.execute_batch(sql).unwrap();
        conn.execute_batch("INSERT INTO sync_queue (entity_type, entity_id, operation) VALUES ('future-kind', 'unrelated', 'upsert')").unwrap();
        let inspection =
            inspect_purge_state(&cas_root, "test-project", total_tasks, 7, false, false).unwrap();
        assert_eq!(inspection.non_overlapping_queued_changes, 1);
        assert_eq!(inspection.refusals.len(), 1, "{:?}", inspection.refusals);
        assert_eq!(inspection.refusals[0].code(), expected_code);
        assert_eq!(
            inspection.refusals[0].is_hard(),
            hard,
            "--force may bypass only freshness refusals"
        );
    }
}

#[test]
fn purge_queue_info_line_is_ascii_and_fits_80_columns() {
    for count in [0, 364, usize::MAX] {
        let line = purge_queue_info(count);
        assert!(line.is_ascii());
        assert!(line.len() <= 80, "{line}");
    }
}

#[test]
fn delete_set_rows_are_exempt_while_other_queue_rows_are_counted() {
    let conn = Connection::open_in_memory().unwrap();
    seed_db(&conn);
    conn.execute_batch(
        r#"
            INSERT INTO sync_queue (entity_type, entity_id, operation) VALUES
                ('entry', 'e1', 'update'),
                ('task', 'cas-0001', 'update'),
                ('rule', 'r1', 'update'),
                ('skill', 's1', 'update'),
                ('task', 'local-edit', 'update');
            "#,
    )
    .unwrap();
    let delete_set = PurgeDeleteSet {
        entries: vec![PurgeEntity::with_evidence(
            "entry",
            "e1",
            "Local learning",
            "origin_project",
            "other-project",
        )],
        tasks: vec![PurgeEntity::with_evidence(
            "task",
            "cas-0001",
            "Fix the purge guard",
            "origin_project",
            "other-project",
        )],
        rules: vec![PurgeEntity::with_evidence(
            "rule",
            "r1",
            "always verify",
            "origin_project",
            "other-project",
        )],
        skills: vec![PurgeEntity::with_evidence(
            "skill",
            "s1",
            "release-notes",
            "origin_project",
            "other-project",
        )],
        dependencies: 0,
    };

    let pending = queued_changes_outside_purge(&conn, &delete_set).unwrap();
    assert_eq!(
        pending,
        vec![("task".to_string(), "local-edit".to_string())],
        "queue rows the purge will delete are not local work that can be lost"
    );
}

#[test]
fn session_start_entry_refreshes_do_not_block_purge() {
    let conn = Connection::open_in_memory().unwrap();
    seed_db(&conn);
    conn.execute(
        "INSERT INTO sync_queue (entity_type, entity_id, operation)
             VALUES ('entry', 'e1', 'update')",
        [],
    )
    .unwrap();

    assert!(pending_content_pushes(&conn).unwrap().is_empty());
}

#[test]
fn pending_pushes_is_empty_when_the_queue_table_is_absent() {
    let conn = Connection::open_in_memory().unwrap();
    assert!(pending_content_pushes(&conn).unwrap().is_empty());
}

/// The guard must fail CLOSED. An unreadable sync_queue previously reported
/// "zero pending pushes", which silently disabled the unpushed-rows refusal
/// in a destructive path — a reassuring wrong answer at the worst moment.
#[test]
fn unreadable_sync_queue_surfaces_an_error_instead_of_a_silent_zero() {
    // Schema drift: the table exists but not the columns the guard reads.
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("CREATE TABLE sync_queue (id INTEGER PRIMARY KEY, junk TEXT);")
        .unwrap();

    let err = pending_content_pushes(&conn).unwrap_err();
}

#[test]
fn undecodable_sync_queue_row_surfaces_an_error_instead_of_being_skipped() {
    // A row whose entity_type cannot decode as text must not simply vanish
    // from the pending list — that would shorten it toward a false "safe".
    let conn = Connection::open_in_memory().unwrap();
    seed_db(&conn);
    conn.execute(
        "INSERT INTO sync_queue (entity_type, entity_id, operation)
             VALUES (X'FF', 'cas-0001', 'create')",
        [],
    )
    .unwrap();

    let err = pending_content_pushes(&conn).unwrap_err();
}

#[test]
fn a_readable_but_empty_sync_queue_is_still_a_pass() {
    // Fail-closed must not become fail-always: a healthy empty queue is
    // exactly the state a safe purge runs in.
    let conn = Connection::open_in_memory().unwrap();
    seed_db(&conn);

    assert!(pending_content_pushes(&conn).unwrap().is_empty());
    assert!(
        evaluate_purge_safety(Some("2026-08-06T12:00:00Z"), &[], now(), 7).is_empty(),
        "healthy state must still pass"
    );
}

// ── AC3: the backup is crash-safe, not an fs::copy of a live WAL DB ────────

/// The regression that matters: with WAL enabled and un-checkpointed
/// commits, `fs::copy` of `cas.db` loses committed rows. `VACUUM INTO`
/// keeps them.
#[test]
fn crash_safe_backup_captures_wal_resident_rows_that_fs_copy_loses() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("cas.db");

    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")
        .unwrap();
    seed_db(&conn);
    // Committed, but still living in -wal (no checkpoint).
    conn.execute(
        "INSERT INTO tasks (id, title) VALUES ('cas-wal', 'committed into the WAL')",
        [],
    )
    .unwrap();
    assert!(
        db_path.with_extension("db-wal").exists(),
        "test precondition: a -wal sidecar must exist"
    );

    let good = dir.path().join("backup.vacuum.db");
    backup_database_crash_safe(&db_path, &good).unwrap();

    let naive = dir.path().join("backup.fscopy.db");
    std::fs::copy(&db_path, &naive).unwrap();

    // Tolerant read: a copy that lost the WAL may not even have the table,
    // since an un-checkpointed database keeps its schema there too.
    let wal_rows = |p: &Path| -> i64 {
        let c = Connection::open(p).unwrap();
        c.query_row("SELECT COUNT(*) FROM tasks WHERE id = 'cas-wal'", [], |r| {
            r.get(0)
        })
        .unwrap_or(0)
    };

    assert_eq!(
        wal_rows(&good),
        1,
        "VACUUM INTO must include the WAL-resident committed row"
    );
    assert_eq!(
        wal_rows(&naive),
        0,
        "fs::copy of a live WAL DB drops WAL-resident commits — the bug this replaces"
    );
}

#[test]
fn crash_safe_backup_is_a_complete_readable_snapshot() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("cas.db");
    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
    seed_db(&conn);

    let backup = dir.path().join("backup.db");
    backup_database_crash_safe(&db_path, &backup).unwrap();

    let restored = Connection::open(&backup).unwrap();
    let set = collect_purge_delete_set(&restored, "test-project").unwrap();
    assert_eq!(
        set.total(),
        5,
        "every purged row is recoverable from backup"
    );
    assert_eq!(
        restored
            .query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "ok"
    );
}

#[test]
fn crash_safe_backup_refuses_to_clobber_an_existing_file() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("cas.db");
    let conn = Connection::open(&db_path).unwrap();
    seed_db(&conn);

    let backup = dir.path().join("backup.db");
    std::fs::write(&backup, b"earlier backup").unwrap();

    let err = backup_database_crash_safe(&db_path, &backup).unwrap_err();

    assert_eq!(std::fs::read(&backup).unwrap(), b"earlier backup");
}
