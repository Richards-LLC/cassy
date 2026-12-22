use crate::TaskStore;
use crate::task_store::*;
use serde_json::json;
use std::sync::{Arc, Barrier, mpsc};
use std::time::Duration;
use tempfile::TempDir;

fn create_test_store() -> (TempDir, SqliteTaskStore) {
    let temp = TempDir::new().unwrap();
    let store = SqliteTaskStore::open(temp.path()).unwrap();
    store.init().unwrap();
    (temp, store)
}

/// cas-7678: the factory daemon opens the task store uncached many times a
/// second, and each open ran the whole schema init (DDL plus two full task
/// scans) under the shared connection; contention errors named it in 41 of
/// 49 cases on gabber. Init runs once per database schema state; a schema
/// change makes the next open run it again.
#[test]
fn reopening_an_initialized_store_skips_its_schema_work_cas_7678() {
    let (temp, _store) = create_test_store();
    let db = temp.path().join("cas.db");
    assert_eq!(schema_init_runs(&db), 1);
    for n in 0..3 {
        let reopened = SqliteTaskStore::open(temp.path()).unwrap();
        reopened.init().unwrap();
        reopened.add(&Task::new(format!("cas-7678-{n}"), "still works".into())).unwrap();
    }
    assert_eq!(schema_init_runs(&db), 1, "an unchanged schema is not re-initialized");

    rusqlite::Connection::open(&db).unwrap().execute_batch("DROP INDEX idx_tasks_status").unwrap();
    let reopened = SqliteTaskStore::open(temp.path()).unwrap();
    reopened.init().unwrap();
    assert_eq!(schema_init_runs(&db), 2, "a changed schema is initialized again");
    let restored: bool = rusqlite::Connection::open(&db).unwrap().query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = 'idx_tasks_status')", [], |row| row.get(0),
    ).unwrap();
    assert!(restored, "the re-run recreates what was dropped");
}

#[test]
fn subtree_lookup_cost_is_bounded_by_descendants_on_fresh_and_upgraded_stores() {
    let (temp, store) = create_test_store();
    {
        let conn = store.conn.lock().unwrap();
        conn.execute_batch(
            "INSERT INTO tasks(id, title, created_at, updated_at)
             SELECT column1, column1, '2026-01-01', '2026-01-01' FROM
             (VALUES ('root'), ('a'), ('b'), ('shared'), ('leaf'), ('blocker'), ('unrelated'));
             INSERT INTO dependencies(from_id, to_id, dep_type, created_at) VALUES
             ('a', 'root', 'parent-child', ''), ('b', 'root', 'parent-child', ''),
             ('shared', 'a', 'parent-child', ''), ('shared', 'b', 'parent-child', ''),
             ('leaf', 'shared', 'parent-child', ''), ('a', 'leaf', 'parent-child', ''),
             ('blocker', 'a', 'blocks', ''), ('unrelated', 'other', 'parent-child', '');
             WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<4096)
             INSERT INTO dependencies(from_id, to_id, dep_type, created_at)
             SELECT 'child-' || x, 'parent-' || x, 'parent-child', '' FROM n;",
        )
        .unwrap();
    }
    let check = |store: &SqliteTaskStore| {
        let ticks = Arc::new(AtomicUsize::new(0));
        let counter = ticks.clone();
        store
            .conn
            .lock()
            .unwrap()
            .progress_handler(1, Some(move || {
                counter.fetch_add(1, Ordering::Relaxed);
                false
            }))
            .unwrap();
        let mut ids: Vec<_> = store
            .get_subtasks("root")
            .unwrap()
            .into_iter()
            .map(|task| task.id)
            .collect();
        store
            .conn
            .lock()
            .unwrap()
            .progress_handler(0, None::<fn() -> bool>)
            .unwrap();
        ids.sort();
        assert_eq!(ids, ["a", "b", "leaf", "shared"]);
        let steps = ticks.load(Ordering::Relaxed);
        assert!(steps > 0 && steps < 1000, "subtree lookup took {steps} VM steps");
    };
    check(&store);

    // Reopen a populated store whose older indexes already have statistics.
    store
        .conn
        .lock()
        .unwrap()
        .execute_batch("DROP INDEX IF EXISTS idx_deps_to_type_from; ANALYZE dependencies;")
        .unwrap();
    let upgraded = SqliteTaskStore::open(temp.path()).unwrap();
    upgraded.init().unwrap();
    check(&upgraded);
}

#[test]
fn direct_write_receipt_binds_current_revision_cas_a836() {
    let (temp, store) = create_test_store();
    let mut task = Task::new("cas-a836".into(), "Peer verdict".into());
    task.status = TaskStatus::AwaitingMerge;
    store.add(&task).unwrap();
    crate::request_changes_for_parked_delivery(temp.path(), &task.id, "reviewer", "retry").unwrap();
    let returned = store.get(&task.id).unwrap();

    store.record_mutation_receipt(&task.id, "peer-verdict").unwrap();
    // SyncQueue's recovery classifier consumes this binding. Publishing must
    // not advance the task revision or rewrite its already committed verdict.
    let conn = rusqlite::Connection::open(temp.path().join("cas.db")).unwrap();
    let (receipt, current): (i64, i64) = conn.query_row(
        "SELECT r.revision, t.revision FROM task_mutation_receipts r
         JOIN task_mutation_revisions t ON t.entity_id = r.entity_id
         WHERE r.receipt_id = ?1",
        ["peer-verdict"], |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    assert_eq!(receipt, current);
    assert_eq!(serde_json::to_value(store.get(&task.id).unwrap()).unwrap(), serde_json::to_value(&returned).unwrap());
    assert_eq!(returned.status, TaskStatus::Open);
    store.delete(&task.id).unwrap();
    assert!(store.record_mutation_receipt(&task.id, "deleted-verdict").is_err());
}

#[test]
fn test_task_crud() {
    let (_temp, store) = create_test_store();

    // Create task
    let id = store.generate_id().unwrap();
    let mut task = Task::new(id.clone(), "Test task".to_string());
    task.priority = Priority::HIGH;
    store.add(&task).unwrap();

    // Get task
    let retrieved = store.get(&id).unwrap();
    assert_eq!(retrieved.title, "Test task");
    assert_eq!(retrieved.priority, Priority::HIGH);

    // Update task
    task.status = TaskStatus::InProgress;
    task.notes = "Working on it".to_string();
    store.update(&task).unwrap();

    let retrieved = store.get(&id).unwrap();
    assert_eq!(retrieved.status, TaskStatus::InProgress);
    assert_eq!(retrieved.notes, "Working on it");

    // List tasks
    let all_tasks = store.list(None).unwrap();
    assert_eq!(all_tasks.len(), 1);

    let in_progress = store.list(Some(TaskStatus::InProgress)).unwrap();
    assert_eq!(in_progress.len(), 1);

    let open = store.list(Some(TaskStatus::Open)).unwrap();
    assert_eq!(open.len(), 0);

    // Binding queries return only the requested owners and live statuses.
    task.assignee = Some("worker-a".into());
    store.update(&task).unwrap();
    for (other_id, assignee, status) in [
        ("cas-id00", Some("worker-id"), TaskStatus::Blocked),
        ("cas-done", Some("worker-a"), TaskStatus::Closed),
        ("cas-peer", Some("worker-b"), TaskStatus::InProgress),
        ("cas-none", None, TaskStatus::InProgress),
    ] {
        let mut other = Task::new(other_id.into(), "query exclusion".into());
        other.assignee = assignee.map(str::to_owned);
        other.status = status;
        store.add(&other).unwrap();
    }
    let mut ids = store
        .ids_by_assignees_and_statuses(
            &["WORKER-A", "worker-id"],
            &[TaskStatus::InProgress, TaskStatus::Blocked],
        )
        .unwrap();
    ids.sort();
    let mut expected = vec![id.clone(), "cas-id00".into()];
    expected.sort();
    assert_eq!(ids, expected);
    assert!(
        store
            .ids_by_assignees_and_statuses(&[], &[TaskStatus::InProgress])
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .ids_by_assignees_and_statuses(&["worker-a"], &[])
            .unwrap()
            .is_empty()
    );

    // Delete task
    store.delete(&id).unwrap();
    assert!(store.get(&id).is_err());
}

#[test]
fn task_note_append_preserves_concurrent_appends() {
    let (temp, store) = create_test_store();
    let mut task = Task::new("task-note-contention".to_string(), "Task notes".to_string());
    let spawn_note = "[2026-11-10 12:28] 📌 SPAWN BRIEF investigate note loss";
    task.notes = spawn_note.into();
    task.assignee = Some("worker".into());
    store.add(&task).unwrap();
    // Start holds this snapshot while the supervisor appends discovery notes.
    let mut starting = store.get(&task.id).unwrap();

    let stores: Vec<_> = (0..8)
        .map(|_| Arc::new(SqliteTaskStore::open(temp.path()).unwrap()))
        .collect();
    let barrier = Arc::new(Barrier::new(stores.len()));
    let handles: Vec<_> = stores
        .into_iter()
        .enumerate()
        .map(|(index, store)| {
            let barrier = Arc::clone(&barrier);
            let task_id = task.id.clone();
            std::thread::spawn(move || {
                barrier.wait();
                store.append_note(&task_id, &format!("concurrent note {index}"))
            })
        })
        .collect();
    for handle in handles {
        handle
            .join()
            .expect("concurrent note append thread should not panic")
            .expect("concurrent note append should succeed");
    }

    starting.status = TaskStatus::InProgress;
    // The real start handler refreshes this clock before its whole-row update.
    starting.updated_at = Utc::now();
    let start_note = "[2026-11-10 12:33] START CONTEXT worker instructions";
    starting.notes.push_str(&format!("\n\n{start_note}"));
    store.update(&starting).unwrap();
    let persisted = store.get(&task.id).unwrap();
    assert_eq!(persisted.status, TaskStatus::InProgress);
    assert_eq!(persisted.notes.matches(spawn_note).count(), 1);
    assert_eq!(persisted.notes.matches(start_note).count(), 1);
    for index in 0..8 {
        let note = format!("concurrent note {index}");
        assert_eq!(persisted.notes.matches(&note).count(), 1, "{note}");
    }
}

/// cas-d209: a start, close or park holds the row it read while someone else
/// edits the task, then writes. Every column the holder left alone keeps the
/// edit, and the holder's own change lands too.
#[test]
fn an_edit_between_anothers_read_and_write_survives_cas_d209() {
    let (temp, store) = create_test_store();
    let task = Task::new("cas-d209-race".into(), "Old title".into());
    store.add(&task).unwrap();
    let mut starting = store.get(&task.id).unwrap();

    let editor = SqliteTaskStore::open(temp.path()).unwrap();
    let mut edit = editor.get(&task.id).unwrap();
    edit.title = "New title".into();
    edit.description = "New description".into();
    edit.design = "New design".into();
    edit.acceptance_criteria = "New criteria".into();
    edit.demo_statement = "New demo".into();
    edit.priority = Priority::HIGH;
    edit.task_type = TaskType::Bug;
    edit.risk = vec![TaskRisk::Concurrency];
    edit.door = Some(cas_types::TaskDoor::OneWay);
    edit.proof_targets = vec!["new_target".into()];
    edit.labels = vec!["new".into()];
    edit.external_ref = Some("new-ref".into());
    edit.execution_note = Some("test-first".into());
    edit.branch = Some("epic/new".into());
    edit.depth = cas_types::TaskDepth::Light;
    edit.delivery_mode = cas_types::DeliveryMode::LocalMerge;
    edit.deliverables.qa_walk_cadence = Some(cas_types::QaWalkCadence::default());
    editor.update(&edit).unwrap();

    starting.status = TaskStatus::InProgress;
    starting.assignee = Some("worker".into());
    // Both sides setting the same value is not a conflict.
    starting.priority = Priority::HIGH;
    starting.deliverables.parked_branch = Some("factory/worker".into());
    starting.updated_at = Utc::now();
    store.update(&starting).unwrap();

    let stored = store.get(&task.id).unwrap();
    assert_eq!(stored.status, TaskStatus::InProgress);
    assert_eq!(stored.assignee.as_deref(), Some("worker"));
    assert_eq!(stored.deliverables.parked_branch.as_deref(), Some("factory/worker"));
    let (stored, edit) = (json!(stored), json!(edit));
    let lost: Vec<_> = edit.as_object().unwrap().keys()
        .filter(|field| !["status", "assignee", "updated_at", "deliverables"].contains(&field.as_str()))
        .filter(|field| stored[field.as_str()] != edit[field.as_str()])
        .collect();
    assert!(lost.is_empty(), "lost: {lost:?}");
    assert_eq!(stored["deliverables"]["qa_walk_cadence"], edit["deliverables"]["qa_walk_cadence"]);
}

/// cas-d209: two different values for one field are a real conflict. The later
/// save is refused by field name and changes nothing, notes included.
#[test]
fn a_field_both_sides_changed_refuses_the_later_save_by_name_cas_d209() {
    let (_temp, store) = create_test_store();
    let task = Task::new("cas-d209-conflict".into(), "Old title".into());
    store.add(&task).unwrap();
    let mut late = store.get(&task.id).unwrap();
    let mut edit = store.get(&task.id).unwrap();
    edit.title = "Their title".into();
    edit.deliverables.parked_branch = Some("factory/theirs".into());
    store.update(&edit).unwrap();
    let saved = json!(store.get(&task.id).unwrap());

    late.title = "My title".into();
    late.deliverables.parked_branch = Some("factory/mine".into());
    late.status = TaskStatus::InProgress;
    late.notes = "My note".into();
    let refused = store.update(&late).unwrap_err().to_string();
    assert!(refused.contains("title, deliverables.parked_branch"), "{refused}");
    assert_eq!(json!(store.get(&task.id).unwrap()), saved);
}

/// cas-0b93 with cas-d209: what a handle's step writes and the merged row are
/// saved together, for a new row and a changed one, or neither is.
#[test]
fn a_commit_step_and_the_merged_row_are_saved_together_cas_d209() {
    let (temp, store) = create_test_store();
    let db = temp.path().join("cas.db");
    let noted = store.with_commit_step(&db, SqliteTaskStore::synced_note_step("marked".into())).unwrap();
    let failing = store
        .with_commit_step(&db, Arc::new(|_, id| Err(crate::StoreError::TaskNotFound(id.into()))))
        .unwrap();
    let mut task = Task::new("cas-d209-step".into(), "Old title".into());
    failing.add(&task).unwrap_err();
    store.get(&task.id).unwrap_err();
    noted.add(&task).unwrap();
    assert_eq!(store.get(&task.id).unwrap().notes, "marked");

    let mut edit = store.get(&task.id).unwrap();
    edit.title = "New title".into();
    edit.notes = String::new();
    store.update(&edit).unwrap();
    let before = json!(store.get(&task.id).unwrap());
    task.priority = Priority::HIGH;
    failing.update(&task).unwrap_err();
    assert_eq!(json!(store.get(&task.id).unwrap()), before);
    noted.update(&task).unwrap();
    let stored = store.get(&task.id).unwrap();
    assert_eq!((&*stored.title, stored.priority, &*stored.notes), ("New title", Priority::HIGH, "marked"));
}

/// cas-d209: a holder that saves the same copy again, here from its creation
/// through close and reopen, is not in conflict with its own earlier saves,
/// and still keeps what others wrote in between.
#[test]
fn a_holder_can_save_the_same_copy_again_cas_d209() {
    let (_temp, store) = create_test_store();
    let mut mine = Task::new("cas-d209-again".into(), "Old title".into());
    store.add(&mine).unwrap();
    let mut edit = store.get(&mine.id).unwrap();
    edit.title = "New title".into();
    store.update(&edit).unwrap();

    // The only deliverable set, and one `TaskDeliverables::is_empty` ignores.
    mine.deliverables.no_delivery_close_intent = Some(cas_types::NoDeliveryCloseIntent {
        dispatch_id: "vdispatch-1".into(), reason: "No source change".into(),
        assignee: None, no_code_proof: None,
    });
    for status in [TaskStatus::InProgress, TaskStatus::Closed, TaskStatus::Open] {
        mine.status = status;
        store.update(&mine).unwrap();
        let stored = store.get(&mine.id).unwrap();
        assert_eq!((stored.status, stored.title.as_str()), (status, "New title"));
        assert_eq!(stored.closed_at.is_some(), status == TaskStatus::Closed);
        assert_eq!(stored.deliverables.no_delivery_close_intent, mine.deliverables.no_delivery_close_intent);
    }
    mine.title = "My title".into();
    assert!(store.update(&mine).is_err(), "it never saw the new title");
}

/// cas-d209: leaving a park retires the anchor inside the save. The holder's
/// next save neither puts the old anchor back nor is refused a new one.
#[test]
fn a_change_the_store_made_in_a_holders_own_save_is_no_conflict_cas_d209() {
    let (_temp, store) = create_test_store();
    let mut task = Task::new("cas-d209-park".into(), "Delivery".into());
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some("a".repeat(40));
    task.deliverables.parked_branch = Some("factory/first".into());
    store.add(&task).unwrap();

    task.status = TaskStatus::InProgress;
    store.update(&task).unwrap();
    task.priority = Priority::HIGH;
    store.update(&task).unwrap();
    let working = store.get(&task.id).unwrap().deliverables;
    assert_eq!((working.factory_branch_anchor, working.parked_branch), (None, None));

    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some("b".repeat(40));
    task.deliverables.parked_branch = Some("factory/second".into());
    store.update(&task).unwrap();
    let parked = store.get(&task.id).unwrap().deliverables;
    assert_eq!(parked.factory_branch_anchor, Some("b".repeat(40)));
    assert_eq!(parked.parked_branch.as_deref(), Some("factory/second"));
}

/// cas-d209: a task decoded from JSON, or built by hand, was not read from the
/// store, so nothing tells its changes from old values. It saves only over the
/// exact row its caller names; otherwise the differing fields are refused.
#[test]
fn a_task_that_was_not_read_from_the_store_cannot_replace_a_row_cas_d209() {
    let (_temp, store) = create_test_store();
    let task = Task::new("cas-d209-decoded".into(), "Old title".into());
    store.add(&task).unwrap();
    let mut decoded: Task = serde_json::from_value(json!(store.get(&task.id).unwrap())).unwrap();
    let mut edit = store.get(&task.id).unwrap();
    edit.title = "New title".into();
    edit.deliverables.parked_branch = Some("factory/theirs".into());
    store.update(&edit).unwrap();

    decoded.status = TaskStatus::InProgress;
    let refused = store.update(&decoded).unwrap_err().to_string();
    for field in ["title", "status", "deliverables.parked_branch"] {
        assert!(refused.contains(field), "{refused}");
    }
    let current = store.get(&task.id).unwrap();
    assert_eq!((current.title.as_str(), current.status), ("New title", TaskStatus::Open));

    let mut decoded: Task = serde_json::from_value(json!(current)).unwrap();
    decoded.priority = Priority::HIGH;
    store.update_if_current(&decoded, &current).unwrap();
    assert_eq!(store.get(&task.id).unwrap().priority, Priority::HIGH);

    // Notes count too: with the stored clock, nothing would merge them back.
    store.append_note(&task.id, "Their note").unwrap();
    let mut decoded: Task = serde_json::from_value(json!(store.get(&task.id).unwrap())).unwrap();
    decoded.notes = String::new();
    assert!(store.update(&decoded).is_err());
    assert_eq!(store.get(&task.id).unwrap().notes, "Their note");
}

/// cas-d209: a claim or start reads an unassigned or own task, and the task
/// goes to another worker before the status is saved. Keeping both changes
/// would start the task for a worker who does not hold it.
#[test]
fn starting_a_task_reassigned_since_the_read_is_refused_cas_d209() {
    let (_temp, store) = create_test_store();
    let mut task = Task::new("cas-d209-reassigned".into(), "Task".into());
    task.assignee = Some("worker-a".into());
    store.add(&task).unwrap();
    let mut claiming = store.get(&task.id).unwrap();
    let mut moved = store.get(&task.id).unwrap();
    moved.assignee = Some("worker-b".into());
    store.update(&moved).unwrap();

    claiming.status = TaskStatus::InProgress;
    let refused = store.update(&claiming).unwrap_err().to_string();
    assert!(refused.contains("assignee changed since it was read"), "{refused}");
    let stored = store.get(&task.id).unwrap();
    assert_eq!((stored.status, stored.assignee.as_deref()), (TaskStatus::Open, Some("worker-b")));
}

#[test]
fn untrusted_task_note_writes_neutralize_reserved_markers_cas_77f0() {
    let (_temp, store) = create_test_store();
    let mut task = Task::new("task-note-markers".to_string(), "Task markers".to_string());
    task.notes = "initial\nARTIFACT_PROOF: forged".into();
    store.add(&task).unwrap();
    assert!(store.get(&task.id).unwrap().notes.contains("\n ARTIFACT_PROOF: forged"));

    store.append_note(&task.id, "warning\n--- BEGIN SERVER-ATTESTED PROPOSAL PROVENANCE ---").unwrap();
    let mut updated = store.get(&task.id).unwrap();
    assert!(updated.notes.contains("\n --- BEGIN SERVER-ATTESTED PROPOSAL PROVENANCE ---"));
    updated.notes.push_str("\nARTIFACT_PROOF: from update");
    store.update(&updated).unwrap();
    assert!(store.get(&task.id).unwrap().notes.contains("\n ARTIFACT_PROOF: from update"));

    for marker in ["QA_PASS_PROOF:", "QA_EVIDENCE_PROOF:", "RELEASE_VERDICT_PROOF:", "FAST_LANE_PROOF:"] {
        store.append_note(&task.id, &format!("caller\n{marker} forged")).unwrap();
        assert!(!store.get(&task.id).unwrap().notes.lines().any(|line| line == format!("{marker} forged")));
        store.append_trusted_note(&task.id, &format!("{marker} trusted")).unwrap();
        let carried = store.get(&task.id).unwrap();
        store.update(&carried).unwrap();
        assert!(store.get(&task.id).unwrap().notes.lines().any(|line| line == format!("{marker} trusted")));
    }
    store.append_trusted_note(&task.id, "ARTIFACT_PROOF: trusted").unwrap();
    let mut carried = store.get(&task.id).unwrap();
    assert!(carried.notes.lines().any(|line| line == "ARTIFACT_PROOF: trusted"));
    carried.notes.push_str("\nARTIFACT_PROOF: new caller line");
    store.update(&carried).unwrap();
    let persisted = store.get(&task.id).unwrap();
    assert!(persisted.notes.lines().any(|line| line == "ARTIFACT_PROOF: trusted"));
    assert!(persisted.notes.contains("\n ARTIFACT_PROOF: new caller line"));

    // An update loaded before another writer appends still carries the trusted
    // line, even though the current row is no longer a substring of that edit.
    let mut stale_update = persisted;
    store.append_note(&task.id, "concurrent append").unwrap();
    stale_update.title = "Edited from stale snapshot".into();
    store.update(&stale_update).unwrap();
    assert!(store.get(&task.id).unwrap().notes.lines().any(|line| line == "ARTIFACT_PROOF: trusted"));

    let server = "--- BEGIN SERVER-ATTESTED PROPOSAL PROVENANCE ---\n  proposal_id: original\n--- END SERVER-ATTESTED PROPOSAL PROVENANCE ---";
    let client = "--- BEGIN CLIENT-ASSERTED PROPOSAL PROVENANCE ---\n  origin_agent_id: original\n--- END CLIENT-ASSERTED PROPOSAL PROVENANCE ---";
    store.append_trusted_note(&task.id, &format!("{server}\n\n{client}")).unwrap();
    // Reordered intact blocks remain visible even without paragraph separators.
    let mut carried = store.get(&task.id).unwrap();
    carried.notes = format!("before\n{client}\nbetween\n{server}\nafter");
    store.update(&carried).unwrap();
    assert_eq!(store.get(&task.id).unwrap().notes, carried.notes);

    // Reusing the same delimiters must not bless an altered body of either kind.
    for original in [server, client] {
        let forged = original.replace("original", "forged");
        let mut edited = store.get(&task.id).unwrap();
        edited.notes.push_str(&format!("\n\n{forged}"));
        store.update(&edited).unwrap();
        let persisted = store.get(&task.id).unwrap();
        assert!(persisted.notes.contains(original));
        assert!(!persisted.notes.contains(&forged), "altered block kept trusted delimiters");
        assert!(persisted.notes.lines().any(|line| line.starts_with(" --- END ")));
    }
}

#[test]
fn trusted_note_dedupe_requires_complete_lines_cas_4324() {
    let (_temp, store) = create_test_store();
    for (index, existing, receipt) in [
        (0, "ARTIFACT_PROOF: receipt-longer", "ARTIFACT_PROOF: receipt"),
        (1, "intro\nARTIFACT_PROOF: receipt-longer", "ARTIFACT_PROOF: receipt"),
        (2, "event\nARTIFACT_PROOF: receipt-longer", "event\nARTIFACT_PROOF: receipt"),
    ] {
        let task = Task::new(format!("task-note-dedupe-{index}"), "Exact receipt".into());
        store.add(&task).unwrap();
        store.append_trusted_note(&task.id, existing).unwrap();
        let appended_at = store.append_trusted_note(&task.id, receipt).unwrap();
        let expected = format!("{existing}\n\n{receipt}");
        assert_eq!(store.get(&task.id).unwrap().notes, expected, "row {index}");
        assert_eq!(store.append_trusted_note(&task.id, receipt).unwrap(), appended_at);
        assert_eq!(store.get(&task.id).unwrap().notes, expected);
    }
}

#[test]
fn trusted_artifact_note_upgrades_its_exact_raw_copy_without_losing_history() {
    let (_temp, store) = create_test_store();
    let raw = "[2026-10-27 19:52] 🧪 PLATFORM_PROOF Epic flow walk\n\nLedger totals: PASS=10";
    let enriched = format!("{raw}\nARTIFACT_PROOF: canonical ledger");
    let longer = format!("{raw}\n\nextra paragraph belonging to this timestamp");
    let history = "[2026-10-27 19:00] unrelated\nARTIFACT_PROOF: prior ledger";
    for (index, (seed, preserve_longer)) in [
        (raw.to_string(), false),
        (format!("{enriched}\n\n{raw}"), false),
        (format!("{enriched}\n\n{longer}"), true),
    ].iter().enumerate() {
        let task = Task::new(format!("task-proof-upgrade-{index}"), "Canonical note".into());
        store.add(&task).unwrap();
        store.append_trusted_note(&task.id, history).unwrap();
        store.append_trusted_note(&task.id, seed).unwrap();
        store.append_note(&task.id, "[2026-10-27 20:00] later unrelated note").unwrap();

        let at = store.append_trusted_note(&task.id, &enriched).unwrap();
        let notes = store.get(&task.id).unwrap().notes;
        assert_eq!(notes.matches("Epic flow walk").count(), if *preserve_longer { 2 } else { 1 }, "{notes}");
        if *preserve_longer {
            assert!(notes.contains(&longer), "longer entry lost its timestamp/body: {notes}");
        }
        assert!(notes.contains(&enriched));
        assert!(notes.contains(history));
        assert!(notes.contains("later unrelated note"));
        assert_eq!(store.append_trusted_note(&task.id, &enriched).unwrap(), at);
        assert_eq!(store.get(&task.id).unwrap().notes, notes);
    }
}

#[test]
fn task_note_append_waits_through_a_foreign_write_lock() {
    let (temp, store) = create_test_store();
    let task = Task::new("task-note-wait".to_string(), "Task notes".to_string());
    store.add(&task).unwrap();

    let holder = rusqlite::Connection::open(temp.path().join("cas.db")).unwrap();
    holder
        .execute_batch("PRAGMA journal_mode=WAL; BEGIN IMMEDIATE;")
        .unwrap();

    let shared = std::sync::Arc::clone(&store.conn);
    let (finished_tx, finished_rx) = mpsc::channel();
    let task_id = task.id.clone();
    let worker = std::thread::spawn(move || {
        let result = store.append_note(&task_id, "note after contention");
        finished_tx.send(result).unwrap();
    });

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let attempting = loop {
        if matches!(shared.try_lock(), Err(std::sync::TryLockError::WouldBlock)) {
            break true;
        }
        if std::time::Instant::now() >= deadline {
            break false;
        }
        std::thread::yield_now();
    };
    holder.execute_batch("COMMIT").unwrap();

    finished_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("task note append should finish after lock release")
        .expect("task note append should succeed after transient contention");
    worker.join().unwrap();
    assert!(attempting, "the note writer attempted its transaction under contention");
    assert_eq!(
        SqliteTaskStore::open(temp.path())
            .unwrap()
            .get(&task.id)
            .unwrap()
            .notes
            .matches("note after contention")
            .count(),
        1
    );
}

#[test]
fn task_note_append_reports_bounded_contention_exhaustion() {
    let (temp, store) = create_test_store();
    let task = Task::new("task-note-exhaustion".to_string(), "Task notes".to_string());
    store.add(&task).unwrap();
    store
        .conn
        .lock()
        .unwrap()
        .busy_timeout(Duration::from_millis(20))
        .unwrap();
    crate::shared_db::set_pooled_write_budget_for_tests(Duration::from_millis(200));

    let holder = rusqlite::Connection::open(temp.path().join("cas.db")).unwrap();
    holder
        .execute_batch("PRAGMA journal_mode=WAL; BEGIN IMMEDIATE;")
        .unwrap();
    let error = store
        .append_note(&task.id, "must not append while permanently locked")
        .expect_err("a lock held through the retry budget must fail clearly");
    holder.execute_batch("COMMIT").unwrap();

    let message = error.to_string();

    assert_eq!(store.get(&task.id).unwrap().notes, "");
}

#[test]
fn task_origin_project_round_trips_and_store_identity_stamps_new_rows() {
    let temp = TempDir::new().unwrap();
    let store =
        SqliteTaskStore::open_with_origin_project(temp.path(), Some("acme/accounting")).unwrap();
    store.init().unwrap();

    let local_id = store.generate_id().unwrap();
    store
        .add(&Task::new(
            local_id.clone(),
            "Stamped local task".to_string(),
        ))
        .unwrap();
    assert_eq!(
        store.get(&local_id).unwrap().origin_project.as_deref(),
        Some("acme/accounting")
    );

    let foreign_id = store.generate_id().unwrap();
    let mut foreign = Task::new(foreign_id.clone(), "Explicit foreign task".to_string());
    foreign.origin_project = Some("acme/other".to_string());
    store.add(&foreign).unwrap();
    assert_eq!(
        store.get(&foreign_id).unwrap().origin_project.as_deref(),
        Some("acme/other")
    );
    foreign.origin_project = None;
    store.update(&foreign).unwrap();
    assert_eq!(
        store.get(&foreign_id).unwrap().origin_project.as_deref(),
        Some("acme/other"),
        "an edit without provenance must preserve the stored origin"
    );
}

#[test]
fn task_execution_state_patch_merges_and_deletes_fields() {
    let (_temp, store) = create_test_store();
    let id = store.generate_id().unwrap();
    store
        .add(&Task::new(id.clone(), "Execution state".to_string()))
        .unwrap();

    assert_eq!(store.get_execution_state(&id).unwrap(), None);
    let first = store
        .patch_execution_state(
            &id,
            &json!({
                "phase": "implement",
                "files_touched": ["src/lib.rs"],
                "receipts": [{"command": "cargo check", "exit_status": 0}]
            }),
        )
        .unwrap();
    assert_eq!(first["phase"], "implement");

    let merged = store
        .patch_execution_state(
            &id,
            &json!({
                "phase": "verify",
                "next_step": "run focused tests",
                "decisions": ["keep the state sparse"]
            }),
        )
        .unwrap();
    assert_eq!(merged["phase"], "verify");
    assert_eq!(merged["files_touched"], json!(["src/lib.rs"]));
    assert_eq!(merged["next_step"], "run focused tests");

    let without_phase = store
        .patch_execution_state(&id, &json!({"phase": null}))
        .unwrap();
    assert!(without_phase.get("phase").is_none());
    assert_eq!(store.get_execution_state(&id).unwrap(), Some(without_phase));
}

#[test]
fn malformed_task_execution_state_patch_is_rejected_atomically() {
    let (_temp, store) = create_test_store();
    let id = store.generate_id().unwrap();
    store
        .add(&Task::new(
            id.clone(),
            "Execution state rejection".to_string(),
        ))
        .unwrap();
    let before = store
        .patch_execution_state(&id, &json!({"phase": "implement"}))
        .unwrap();

    for invalid in [
        json!({"files_touched": "not-an-array"}),
        json!({"unknown": true}),
        json!({"receipts": [{"command": "cargo check"}]}),
        json!("not-an-object"),
    ] {
        assert!(
            store.patch_execution_state(&id, &invalid).is_err(),
            "invalid patch should be rejected: {invalid}"
        );
        assert_eq!(
            store.get_execution_state(&id).unwrap(),
            Some(before.clone())
        );
    }

    store
        .patch_execution_state(&id, &json!({"phase": null}))
        .unwrap();
    assert_eq!(store.get_execution_state(&id).unwrap(), None);
}

#[test]
fn create_atomic_records_creator_session_on_task_created_event() {
    let (_temp, store) = create_test_store();
    {
        let conn = store.conn.lock().unwrap();
        conn.execute_batch(crate::EVENT_SCHEMA).unwrap();
    }
    let task = Task::new(
        store.generate_id().unwrap(),
        "Session-authored task".to_string(),
    );

    store
        .create_atomic(&task, &[], None, Some("outer-session"))
        .unwrap();

    let conn = store.conn.lock().unwrap();
    let session_id: Option<String> = conn
        .query_row(
            "select session_id from events where entity_id = ?1 and event_type = 'task_created'",
            [&task.id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(session_id.as_deref(), Some("outer-session"));
}

#[test]
fn test_task_depth_roundtrip() {
    use cas_types::TaskDepth;
    let (_temp, store) = create_test_store();

    // Default (no depth specified) reads back as Deep.
    let id = store.generate_id().unwrap();
    let task = Task::new(id.clone(), "deep by default".to_string());
    store.add(&task).unwrap();
    assert_eq!(store.get(&id).unwrap().depth, TaskDepth::Deep);

    // Create with Light, read back Light.
    let light_id = store.generate_id().unwrap();
    let mut light = Task::new(light_id.clone(), "light task".to_string());
    light.depth = TaskDepth::Light;
    store.add(&light).unwrap();
    assert_eq!(store.get(&light_id).unwrap().depth, TaskDepth::Light);

    // Update Light -> Deep; round-trips through the store.
    let mut fetched = store.get(&light_id).unwrap();
    fetched.depth = TaskDepth::Deep;
    store.update(&fetched).unwrap();
    assert_eq!(store.get(&light_id).unwrap().depth, TaskDepth::Deep);
}

#[test]
fn test_task_delivery_mode_roundtrip() {
    use cas_types::DeliveryMode;
    let (_temp, store) = create_test_store();
    let id = store.generate_id().unwrap();
    let mut task = Task::new(id.clone(), "local merge task".to_string());
    task.delivery_mode = DeliveryMode::LocalMerge;
    store.add(&task).unwrap();
    assert_eq!(
        store.get(&id).unwrap().delivery_mode,
        DeliveryMode::LocalMerge
    );

    let mut fetched = store.get(&id).unwrap();
    fetched.delivery_mode = DeliveryMode::PushBranch;
    store.update(&fetched).unwrap();
    assert_eq!(
        store.get(&id).unwrap().delivery_mode,
        DeliveryMode::PushBranch
    );
}

#[test]
fn closed_to_non_closed_update_clears_close_cycle_authority() {
    let (_temp, store) = create_test_store();
    let mut task = Task::new(
        store.generate_id().unwrap(),
        "Task with close-cycle evidence".to_string(),
    );
    task.status = TaskStatus::Closed;
    task.deliverables.factory_branch_anchor = Some("old-close-sha".to_string());
    task.deliverables.parked_branch = Some("factory/worker".to_string());
    task.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "remote:github.com/org/repo".to_string(),
        target_branch: "main".to_string(),
    });
    task.deliverables.pre_close_hook = Some(cas_types::PreCloseHookEvidence {
        repo_selector: "remote:github.com/org/repo".to_string(),
        target_branch: "main".to_string(),
        worktree_branch: Some("factory/worker".to_string()),
        task_tip: Some("old-close-sha".to_string()),
    });
    task.deliverables.negative_result = Some(cas_types::NegativeResultEvidence {
        artifact_path: "/durable/task/proof.json".to_string(),
        reference: "https://github.com/pippenz/cas/pull/242".to_string(),
        rationale: "experiment regressed".to_string(),
        supervisor_id: "supervisor-1".to_string(),
        supervisor_name: "supervisor".to_string(),
    });
    store.add(&task).unwrap();

    task.status = TaskStatus::Blocked;
    store.update(&task).unwrap();

    let reopened = store.get(&task.id).unwrap();
    assert_eq!(reopened.status, TaskStatus::Blocked);
    assert!(
        reopened.deliverables.factory_branch_anchor.is_none(),
        "the prior close cycle's commit receipt must be invalidated"
    );
    assert_eq!(
        reopened.deliverables.historical_factory_branch_anchors,
        vec!["old-close-sha"],
        "invalidated close-cycle identity remains attributable to the task"
    );
    assert!(
        reopened.deliverables.negative_result.is_none(),
        "reopening must not let a prior negative-result decision exempt fresh work from delivery gates"
    );
    assert_eq!(
        reopened.deliverables.parked_branch.as_deref(),
        Some("factory/worker"),
        "branch identity remains useful for diagnostics and matches cas_task_reopen"
    );
    assert_eq!(
        reopened
            .deliverables
            .work_target
            .as_ref()
            .map(|target| target.repo_selector.as_str()),
        Some("remote:github.com/org/repo"),
        "close-cycle updates must preserve the durable work target"
    );
    assert_eq!(
        reopened
            .deliverables
            .pre_close_hook
            .as_ref()
            .and_then(|evidence| evidence.task_tip.as_deref()),
        Some("old-close-sha"),
        "task updates must not overwrite portable hook audit evidence"
    );
}

#[test]
fn awaiting_merge_conflict_rework_clears_all_parked_merge_state() {
    let (_temp, store) = create_test_store();
    let mut task = Task::new(
        store.generate_id().unwrap(),
        "Conflicted parked task".to_string(),
    );
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some("conflicted-sha".to_string());
    task.deliverables.parked_branch = Some("factory/worker".to_string());
    task.deliverables.merge_conflicted = true;
    task.deliverables.parked_close_reason = Some("PASS conflicted-sha".to_string());
    task.deliverables.green_merge_commit = Some("merge-sha".to_string());
    task.deliverables.merge_ci_admission = Some(cas_types::MergeCiAdmission::Advisory);
    store.add(&task).unwrap();

    task.status = TaskStatus::InProgress;
    store.update(&task).unwrap();

    let resumed = store.get(&task.id).unwrap();
    assert_eq!(resumed.status, TaskStatus::InProgress);
    assert!(resumed.deliverables.factory_branch_anchor.is_none());
    assert_eq!(
        resumed.deliverables.historical_factory_branch_anchors,
        vec!["conflicted-sha"]
    );
    assert!(resumed.deliverables.parked_branch.is_none());
    assert!(!resumed.deliverables.merge_conflicted);
    // cas-eda0: a reworked delivery must park and merge again before Cassy
    // may close it with a parked reason.
    assert!(resumed.deliverables.parked_close_reason.is_none());
    assert!(resumed.deliverables.green_merge_commit.is_none());
    assert!(resumed.deliverables.merge_ci_admission.is_none());
}

/// cas-eda0: Cassy records a green merge after reading the parked task. A
/// worker close that lands in between must stay closed: the record is one
/// conditional field write, never a write-back of the stale row.
#[test]
fn green_merge_record_never_reopens_a_task_closed_meanwhile() {
    let (_temp, store) = create_test_store();
    let mut task = Task::new(store.generate_id().unwrap(), "Parked delivery".to_string());
    task.status = TaskStatus::AwaitingMerge;
    store.add(&task).unwrap();

    let read_by_cassy = store.get(&task.id).unwrap();
    let mut closed_by_worker = read_by_cassy.clone();
    closed_by_worker.status = TaskStatus::Closed;
    store.update(&closed_by_worker).unwrap();

    assert!(!store.record_green_merge(&task.id, "merge-sha").unwrap());
    let after = store.get(&task.id).unwrap();
    assert_eq!(after.status, TaskStatus::Closed);
    assert!(after.deliverables.green_merge_commit.is_none());

    let mut parked = Task::new(store.generate_id().unwrap(), "Still parked".to_string());
    parked.status = TaskStatus::AwaitingMerge;
    store.add(&parked).unwrap();
    assert!(store.record_green_merge(&parked.id, "merge-sha").unwrap());
    let recorded = store.get(&parked.id).unwrap();
    assert_eq!(recorded.status, TaskStatus::AwaitingMerge);
    assert_eq!(recorded.deliverables.green_merge_commit.as_deref(), Some("merge-sha"));
    assert_eq!(recorded.deliverables.effective_merge_ci_admission(), cas_types::MergeCiAdmission::Green);
    for admission in [cas_types::MergeCiAdmission::Advisory, cas_types::MergeCiAdmission::Override] {
        assert!(store.record_merge_admission(&parked.id, "merge-sha", admission).unwrap());
        assert_eq!(store.get(&parked.id).unwrap().deliverables.merge_ci_admission, Some(admission));
    }
}

#[test]
fn test_dependencies() {
    let (_temp, store) = create_test_store();

    // Create two tasks
    let task1 = Task::new(store.generate_id().unwrap(), "Task 1".to_string());
    store.add(&task1).unwrap();
    let task2 = Task::new(store.generate_id().unwrap(), "Task 2".to_string());
    store.add(&task2).unwrap();

    // Add dependency: task2 blocks task1
    let dep = Dependency::new(task1.id.clone(), task2.id.clone(), DependencyType::Blocks);
    store.add_dependency(&dep).unwrap();

    // Check dependencies
    let deps = store.get_dependencies(&task1.id).unwrap();
    assert_eq!(deps.len(), 1);
    assert_eq!(deps[0].to_id, task2.id);

    // Check dependents
    let dependents = store.get_dependents(&task2.id).unwrap();
    assert_eq!(dependents.len(), 1);
    assert_eq!(dependents[0].from_id, task1.id);

    // Check blockers
    let blockers = store.get_blockers(&task1.id).unwrap();
    assert_eq!(blockers.len(), 1);
    assert_eq!(blockers[0].id, task2.id);

    // Remove dependency
    store.remove_dependency(&task1.id, &task2.id).unwrap();
    let deps = store.get_dependencies(&task1.id).unwrap();
    assert!(deps.is_empty());
}

#[test]
fn test_ready_tasks() {
    let (_temp, store) = create_test_store();

    // Create tasks
    let task1 = Task::new(store.generate_id().unwrap(), "Task 1".to_string());
    store.add(&task1).unwrap();
    let task2 = Task::new(store.generate_id().unwrap(), "Task 2".to_string());
    store.add(&task2).unwrap();
    let task3 = Task::new(store.generate_id().unwrap(), "Task 3".to_string());
    store.add(&task3).unwrap();

    // All should be ready initially
    let ready = store.list_ready().unwrap();
    assert_eq!(ready.len(), 3);

    // Add blocking dependency: task1 remains startable while task2 is open.
    let dep = Dependency::new(task1.id.clone(), task2.id.clone(), DependencyType::Blocks);
    store.add_dependency(&dep).unwrap();

    // task1 is still ready for parallel preparation.
    let ready = store.list_ready().unwrap();
    assert_eq!(ready.len(), 3);
    assert!(ready.iter().any(|t| t.id == task1.id));

    // Close task2, task1 should be ready again
    let mut task2_updated = store.get(&task2.id).unwrap();
    task2_updated.status = TaskStatus::Closed;
    store.update(&task2_updated).unwrap();

    let ready = store.list_ready().unwrap();
    assert_eq!(ready.len(), 2); // task1 and task3 (task2 is closed)
    assert!(ready.iter().any(|t| t.id == task1.id));
}

#[test]
fn test_requires_start_tasks_are_not_ready_until_prerequisite_closes() {
    let (_temp, store) = create_test_store();

    let prerequisite = Task::new(store.generate_id().unwrap(), "Prerequisite".to_string());
    store.add(&prerequisite).unwrap();
    let dependent = Task::new(store.generate_id().unwrap(), "Dependent".to_string());
    store.add(&dependent).unwrap();

    store
        .add_dependency(&Dependency::new(
            dependent.id.clone(),
            prerequisite.id.clone(),
            DependencyType::RequiresStart,
        ))
        .unwrap();

    let ready = store.list_ready().unwrap();
    assert_eq!(ready.len(), 1);
    assert!(ready.iter().any(|task| task.id == prerequisite.id));
    assert!(!ready.iter().any(|task| task.id == dependent.id));

    let mut closed = store.get(&prerequisite.id).unwrap();
    closed.status = TaskStatus::Closed;
    store.update(&closed).unwrap();

    let ready = store.list_ready().unwrap();
    assert!(ready.iter().any(|task| task.id == dependent.id));
}

#[test]
fn test_cycle_detection() {
    let (_temp, store) = create_test_store();

    // Create tasks
    let task1 = Task::new(store.generate_id().unwrap(), "Task 1".to_string());
    store.add(&task1).unwrap();
    let task2 = Task::new(store.generate_id().unwrap(), "Task 2".to_string());
    store.add(&task2).unwrap();
    let task3 = Task::new(store.generate_id().unwrap(), "Task 3".to_string());
    store.add(&task3).unwrap();

    // Create chain: task1 -> task2 -> task3
    let dep1 = Dependency::new(task1.id.clone(), task2.id.clone(), DependencyType::Blocks);
    let dep2 = Dependency::new(task2.id.clone(), task3.id.clone(), DependencyType::Blocks);
    store.add_dependency(&dep1).unwrap();
    store.add_dependency(&dep2).unwrap();

    // Trying to add task3 -> task1 should detect cycle
    assert!(store.would_create_cycle(&task3.id, &task1.id).unwrap());

    // But task3 -> task2 won't create a cycle (already exists in reverse)
    assert!(!store.would_create_cycle(&task1.id, &task3.id).unwrap());
}

#[test]
fn test_sibling_notes_and_parent_epic() {
    let (_temp, store) = create_test_store();

    // Create epic
    let mut epic = Task::new(store.generate_id().unwrap(), "Test Epic".to_string());
    epic.task_type = TaskType::Epic;
    store.add(&epic).unwrap();

    // Create subtasks with notes
    let mut subtask1 = Task::new(store.generate_id().unwrap(), "Subtask 1".to_string());
    subtask1.notes = "[2026-02-03 14:30] 💡 DISCOVERY API uses camelCase".to_string();
    store.add(&subtask1).unwrap();

    let mut subtask2 = Task::new(store.generate_id().unwrap(), "Subtask 2".to_string());
    subtask2.notes = "[2026-02-03 15:00] ✅ DECISION Use existing helper".to_string();
    store.add(&subtask2).unwrap();

    let subtask3 = Task::new(store.generate_id().unwrap(), "Subtask 3".to_string());
    // No notes on subtask3
    store.add(&subtask3).unwrap();

    // Link subtasks to epic via ParentChild dependency
    let dep1 = Dependency::new(
        subtask1.id.clone(),
        epic.id.clone(),
        DependencyType::ParentChild,
    );
    let dep2 = Dependency::new(
        subtask2.id.clone(),
        epic.id.clone(),
        DependencyType::ParentChild,
    );
    let dep3 = Dependency::new(
        subtask3.id.clone(),
        epic.id.clone(),
        DependencyType::ParentChild,
    );
    store.add_dependency(&dep1).unwrap();
    store.add_dependency(&dep2).unwrap();
    store.add_dependency(&dep3).unwrap();

    // Test get_sibling_notes from subtask3's perspective
    let siblings = store.get_sibling_notes(&epic.id, &subtask3.id).unwrap();
    assert_eq!(siblings.len(), 2); // subtask1 and subtask2 have notes

    // Verify the notes content
    let notes_content: Vec<&str> = siblings.iter().map(|(_, _, n)| n.as_str()).collect();
    assert!(notes_content.iter().any(|n| n.contains("camelCase")));
    assert!(notes_content.iter().any(|n| n.contains("existing helper")));

    // Test get_parent_epic
    let parent = store.get_parent_epic(&subtask1.id).unwrap();
    assert!(parent.is_some());
    assert_eq!(parent.unwrap().id, epic.id);

    // Epic itself has no parent
    let no_parent = store.get_parent_epic(&epic.id).unwrap();
    assert!(no_parent.is_none());
}

#[test]
fn test_delete_rolls_back_on_missing_task() {
    let (_temp, store) = create_test_store();

    // Create a task and add a dependency to it
    let task1 = Task::new(store.generate_id().unwrap(), "Task 1".to_string());
    store.add(&task1).unwrap();
    let task2 = Task::new(store.generate_id().unwrap(), "Task 2".to_string());
    store.add(&task2).unwrap();

    let dep = Dependency::new(task1.id.clone(), task2.id.clone(), DependencyType::Blocks);
    store.add_dependency(&dep).unwrap();

    // Delete task1 — should atomically remove task + dependencies
    store.delete(&task1.id).unwrap();

    // Task should be gone
    assert!(store.get(&task1.id).is_err());

    // Dependencies referencing task1 should also be gone
    let deps = store.get_dependents(&task2.id).unwrap();
    assert!(
        deps.is_empty(),
        "Dependencies should be cleaned up atomically with task delete"
    );

    // Deleting non-existent task should error (and not corrupt anything)
    let result = store.delete("non-existent");
    assert!(result.is_err());

    // task2 should still be intact
    let task2_check = store.get(&task2.id).unwrap();
    assert_eq!(task2_check.title, "Task 2");
}

/// cas-ec74: `updated_at` is store-owned on the `update()` path, and the stamp
/// the store actually wrote is returned to the caller.
///
/// Before this, `update()` returned `Result<()>` and re-read the clock inside
/// the UPDATE, so the persisted stamp was invisible. Callers that needed it —
/// every lifecycle-notification producer — took a second `Utc::now()` and
/// derived an occurrence from it, which could never match the stored row. The
/// producer side had no test at all; the existing CRUD tests just `unwrap()`
/// the result and never look at the timestamp.
#[test]
fn update_owns_updated_at_and_returns_the_stamp_it_persisted() {
    let (_temp, store) = create_test_store();

    let id = store.generate_id().unwrap();
    let mut task = Task::new(id.clone(), "Store-owned timestamp".to_string());
    store.add(&task).unwrap();

    // A caller-supplied sentinel, far enough in the past that it cannot be
    // confused with a clock read taken during this test.
    let sentinel = chrono::Utc::now() - chrono::Duration::days(365);
    task.updated_at = sentinel;
    task.status = TaskStatus::InProgress;

    let returned = store.update(&task).unwrap();
    let persisted = store.get(&id).unwrap().updated_at;

    assert_ne!(
        persisted, sentinel,
        "updated_at is store-owned: a caller cannot dictate it through update()"
    );
    assert_eq!(
        persisted, returned,
        "the returned stamp must BE the persisted stamp — if these can differ, \
         callers are back to guessing with a second clock read, which is the \
         whole defect this contract removes"
    );
}

/// cas-ec74: the returned stamp is authoritative across repeated writes, not
/// merely "close enough". Two updates must return two distinct stamps, each
/// matching what the row carried at that moment.
#[test]
fn each_update_returns_its_own_persisted_stamp() {
    let (_temp, store) = create_test_store();

    let id = store.generate_id().unwrap();
    let mut task = Task::new(id.clone(), "Sequential writes".to_string());
    store.add(&task).unwrap();

    task.notes = "first".to_string();
    let first = store.update(&task).unwrap();
    assert_eq!(store.get(&id).unwrap().updated_at, first);

    task.notes = "second".to_string();
    let second = store.update(&task).unwrap();
    assert_eq!(store.get(&id).unwrap().updated_at, second);

    assert!(
        second >= first,
        "the store clock must not run backwards between writes"
    );
}

/// cas-ec74: `reopen_exact_with_conn` is the ONE sanctioned exception to the
/// store-owned rule — there `updated_at` is a compare-and-swap key, not a
/// value the store gets to choose. Driven here through its public entry point
/// `reopen_closed_task_atomic`. Pins that the lock still rejects a mismatched
/// expectation, so documenting the exception cannot quietly become removing it.
#[test]
fn reopen_exact_rejects_a_mismatched_expected_updated_at() {
    let temp = TempDir::new().unwrap();
    let store = SqliteTaskStore::open(temp.path()).unwrap();
    store.init().unwrap();

    let id = store.generate_id().unwrap();
    let mut task = Task::new(id.clone(), "Optimistic lock".to_string());
    store.add(&task).unwrap();
    task.status = TaskStatus::Closed;
    task.closed_at = Some(chrono::Utc::now());
    let closed_at = store.update(&task).unwrap();

    let mut reopened = task.clone();
    reopened.status = TaskStatus::Open;
    reopened.closed_at = None;
    reopened.updated_at = chrono::Utc::now();

    // Wrong expectation: another write landed between read and reopen.
    let stale = crate::reopen_closed_task_atomic(
        temp.path(),
        &reopened,
        closed_at - chrono::Duration::seconds(1),
        crate::ParentDependencyUpdate::Unchanged,
    );
    assert!(
        stale.is_err(),
        "a mismatched expected_updated_at must be refused, not silently applied"
    );
    assert_eq!(
        store.get(&id).unwrap().status,
        TaskStatus::Closed,
        "the refused reopen must leave the row untouched"
    );

    // Correct expectation: the CAS succeeds and writes the caller's value
    // through verbatim — the documented exception to store-owned updated_at.
    crate::reopen_closed_task_atomic(
        temp.path(),
        &reopened,
        closed_at,
        crate::ParentDependencyUpdate::Unchanged,
    )
    .expect("matching expected_updated_at should succeed");

    let after = store.get(&id).unwrap();
    assert_eq!(after.status, TaskStatus::Open);
    assert_eq!(
        after.updated_at, reopened.updated_at,
        "reopen_closed_task_atomic persists the caller's updated_at verbatim; \
         it is an optimistic-concurrency key, not a general write path"
    );
}

#[test]
fn cancelled_reopen_is_atomic_and_clears_terminal_outcome() {
    let temp = TempDir::new().unwrap();
    let store = SqliteTaskStore::open(temp.path()).unwrap();
    store.init().unwrap();

    let id = store.generate_id().unwrap();
    let mut task = Task::new(id.clone(), "Cancelled optimistic lock".to_string());
    store.add(&task).unwrap();
    task.status = TaskStatus::Cancelled;
    task.closed_at = Some(chrono::Utc::now());
    task.terminal_outcome = Some(cas_types::TaskTerminalOutcome::Cancelled {
        superseded_by: Some("cas-replacement".to_string()),
    });
    let cancelled_at = store.update(&task).unwrap();

    let mut reopened = task.clone();
    reopened.status = TaskStatus::Open;
    reopened.closed_at = None;
    reopened.terminal_outcome = None;
    reopened.updated_at = chrono::Utc::now();

    let stale = crate::reopen_terminal_task_atomic(
        temp.path(),
        &reopened,
        TaskStatus::Cancelled,
        cancelled_at - chrono::Duration::seconds(1),
        crate::ParentDependencyUpdate::Unchanged,
    );
    assert!(stale.is_err(), "a stale cancelled reopen must be refused");
    let unchanged = store.get(&id).unwrap();
    assert_eq!(unchanged.status, TaskStatus::Cancelled);
    assert!(unchanged.terminal_outcome.is_some());

    crate::reopen_terminal_task_atomic(
        temp.path(),
        &reopened,
        TaskStatus::Cancelled,
        cancelled_at,
        crate::ParentDependencyUpdate::Unchanged,
    )
    .expect("matching cancelled outcome should reopen atomically");

    let after = store.get(&id).unwrap();
    assert_eq!(after.status, TaskStatus::Open);
    assert_eq!(after.terminal_outcome, None);
    assert_eq!(after.updated_at, reopened.updated_at);
}

#[test]
fn test_task_door_roundtrips_and_clears_without_changing_status() {
    let (_temp, store) = create_test_store();
    let mut task = Task::new("door-task".into(), "record reversibility".into());
    task.door = Some(cas_types::TaskDoor::OneWay);
    task.review_dispatch_id = Some("vdispatch-first".into());
    store.add(&task).unwrap();
    assert_eq!(store.get(&task.id).unwrap().door, task.door);
    assert_eq!(store.list(None).unwrap()[0].door, task.door);
    assert_eq!(
        store.list_for_retention().unwrap()[0].review_dispatch_id,
        task.review_dispatch_id
    );
    assert_eq!(store.list_ready().unwrap()[0].review_dispatch_id, task.review_dispatch_id);
    task.door = Some(cas_types::TaskDoor::TwoWay);
    task.review_dispatch_id = Some("vdispatch-second".into());
    store.update(&task).unwrap();
    assert_eq!(store.get(&task.id).unwrap().door, task.door);
    assert_eq!(store.get(&task.id).unwrap().review_dispatch_id.as_deref(), Some("vdispatch-second"));
    task.door = None;
    task.review_dispatch_id = None;
    store.update(&task).unwrap();
    let retrieved = store.get(&task.id).unwrap();
    assert_eq!(retrieved.door, None);
    assert_eq!(retrieved.review_dispatch_id, None);
    assert_eq!(retrieved.status, TaskStatus::Open);
}

#[test]
fn sync_update_rejects_local_park_or_close_after_pull_snapshot_cas_755a() {
    for state in [TaskStatus::AwaitingMerge, TaskStatus::Closed] {
        let (temp, store) = create_test_store();
        let mut task = Task::new("cas-86eb-race".into(), "local delivery".into());
        task.status = TaskStatus::InProgress;
        store.add(&task).unwrap();
        let expected = store.get(&task.id).unwrap();
        let mut pulled = expected.clone();
        pulled.title = "stale remote body".into();
        pulled.updated_at += chrono::Duration::hours(1);
        // Deterministically interleave a second writer between the pull's
        // snapshot and conditional apply, including a completed local close.
        let second_writer = SqliteTaskStore::open(temp.path()).unwrap();
        task.status = state;
        task.pending_worktree_merge = state == TaskStatus::AwaitingMerge;
        task.closed_at = (state == TaskStatus::Closed).then(Utc::now);
        task.close_reason = (state == TaskStatus::Closed).then(|| "delivery merged".into());
        task.deliverables.parked_branch = Some("factory/replay".into());
        task.deliverables.factory_branch_anchor = Some("a".repeat(40));
        let committed_at = second_writer.update(&task).unwrap();
        assert_eq!(store.update_from_sync(&pulled, &expected).unwrap(), None);
        let retained = store.get(&task.id).unwrap();
        assert!(retained.lifecycle_matches(&task), "{state}");
        assert_eq!(retained.title, task.title);
        assert_eq!(retained.updated_at, committed_at);
        assert_eq!(store.list(Some(state)).unwrap().len(), 1);
    }
}

/// cas-3122: a replica that applies an older pulled row must keep that row's
/// clock. Stamping the apply time let a replica re-advertise a stale Open with
/// a clock newer than the origin's later park, so the origin's pull guard
/// (`task.updated_at <= local.updated_at`) let the echo regress AwaitingMerge.
#[test]
fn sync_update_keeps_the_pulled_clock_so_an_echo_cannot_outrank_a_park_cas_3122() {
    let (_origin_dir, origin) = create_test_store();
    let (_replica_dir, replica) = create_test_store();
    let mut task = Task::new("cas-3122-echo".into(), "parked delivery".into());
    origin.add(&task).unwrap();
    replica.add(&origin.get(&task.id).unwrap()).unwrap();
    let stale = replica.get(&task.id).unwrap();
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.parked_branch = Some("factory/echo".into());
    let parked_at = origin.update(&task).unwrap();
    // The replica pulls an older Open row (a note merged, same lifecycle).
    let mut pulled = stale.clone();
    pulled.notes = "[2026-10-19 14:10] earlier progress".into();
    assert!(replica.update_from_sync(&pulled, &stale).unwrap().is_some());
    let echo = replica.get(&task.id).unwrap();
    assert_eq!(echo.updated_at, stale.updated_at, "an apply is not a new write");
    let parked = origin.get(&task.id).unwrap();
    assert!(
        !parked.lifecycle_matches(&echo) && echo.updated_at <= parked.updated_at,
        "the echoed Open ({}) must lose to the park at {parked_at}",
        echo.updated_at
    );
    // Merging older metadata must not move a replica's clock backwards;
    // a genuinely newer incoming clock must still be preserved verbatim.
    let mut older = echo.clone();
    older.updated_at -= chrono::Duration::hours(1);
    assert_eq!(replica.update_from_sync(&older, &echo).unwrap(), Some(echo.updated_at));
    let mut newer = replica.get(&task.id).unwrap();
    let expected = newer.clone();
    newer.updated_at += chrono::Duration::hours(1);
    assert_eq!(replica.update_from_sync(&newer, &expected).unwrap(), Some(newer.updated_at));
    assert_eq!(replica.get(&task.id).unwrap().updated_at, newer.updated_at);
}

fn add_sync_test_delivery(
    root: &std::path::Path,
    task_id: &str,
    state: cas_types::WorkerDeliveryState,
) {
    let input = cas_types::WorkerCompletionReceiptInput {
        task_id: task_id.into(),
        worker_agent_id: "worker-replay".into(),
        repo_selector: "remote:github.com/org/replay".into(),
        source_branch: "factory/replay".into(),
        commit_sha: "a".repeat(40),
        merge_base_sha: "b".repeat(40),
        target_branch: "epic/replay".into(),
        target_sha: "c".repeat(40),
        proof_reference: "proof:replay".into(),
        scope_summary: "delivery projection race".into(),
        artifact_path: None,
    };
    let receipt = crate::build_worker_completion_receipt(&input, "replay", chrono::Utc::now());
    crate::create_worker_delivery(root, &receipt, state, "worker-replay").unwrap();
}

#[test]
fn sync_update_preserves_live_execution_lease_cas_c4a52() {
    use crate::{AgentStore, SqliteAgentStore};
    let (temp, store) = create_test_store();
    let owner = cas_types::Agent::new("live-worker-id".into(), "live-worker".into());
    let agents = SqliteAgentStore::open(temp.path()).unwrap();
    agents.init().unwrap();
    agents.register(&owner).unwrap();
    let mut task = Task::new("cas-c4a52-atomic".into(), "started work".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some(owner.name.clone());
    store.add(&task).unwrap();
    let expected = store.get(&task.id).unwrap();
    // Claim after the pull's snapshot: lease renewal/claim need not change
    // the task clock, so the check must share the sync write transaction.
    assert!(matches!(
        agents.try_claim(&task.id, &owner.id, 600, None).unwrap(),
        cas_types::ClaimResult::Success { .. }
    ));
    for (status, assignee) in [
        (TaskStatus::Open, Some(owner.name.clone())),
        (TaskStatus::InProgress, Some("dead-worker".into())),
        (TaskStatus::InProgress, None),
    ] {
        let mut remote = expected.clone();
        remote.status = status;
        remote.assignee = assignee;
        assert_eq!(store.update_from_sync(&remote, &expected).unwrap(), None);
        let retained = store.get(&task.id).unwrap();
        assert!(retained.lifecycle_matches(&expected));
        assert_eq!(retained.updated_at, expected.updated_at);
    }
    // Body sync is allowed, as are the owner's terminal updates.
    let mut remote = expected.clone();
    remote.description = "new context".into();
    assert!(
        store
            .update_from_sync(&remote, &expected)
            .unwrap()
            .is_some()
    );
    let expected = store.get(&task.id).unwrap();
    remote.status = TaskStatus::Closed;
    remote.assignee = None;
    assert!(
        store
            .update_from_sync(&remote, &expected)
            .unwrap()
            .is_some()
    );
    // Local release/reset is still authorized and is not a replicated write.
    let mut task = store.get(&task.id).unwrap();
    task.status = TaskStatus::Open;
    task.assignee = None;
    store.update(&task).unwrap();
    assert_eq!(store.get(&task.id).unwrap().status, TaskStatus::Open);
    // Lease release does not erase a status-only assigned resume. A local
    // ownership release is still authoritative and permits replicated reset.
    task.status = TaskStatus::InProgress;
    task.assignee = Some(owner.name.clone());
    store.update(&task).unwrap();
    agents.release_lease(&task.id, &owner.id).unwrap();
    let expected = store.get(&task.id).unwrap();
    let mut remote = expected.clone();
    remote.status = TaskStatus::Open;
    remote.assignee = None;
    assert_eq!(store.update_from_sync(&remote, &expected).unwrap(), None);
    task.assignee = None;
    store.update(&task).unwrap();
    let expected = store.get(&task.id).unwrap();
    let mut remote = expected.clone();
    remote.status = TaskStatus::Open;
    assert!(store.update_from_sync(&remote, &expected).unwrap().is_some());
}

#[test]
fn sync_update_checks_delivery_authority_before_task_projection() {
    let (temp, store) = create_test_store();
    let task = Task::new(
        "cas-86eb-projection".into(),
        "before close projection".into(),
    );
    store.add(&task).unwrap();
    let expected = store.get(&task.id).unwrap();
    // Close persists durable intent before setting pending_verification.
    // The task clock is still unchanged when this separate writer commits.
    add_sync_test_delivery(
        temp.path(),
        &task.id,
        cas_types::WorkerDeliveryState::AwaitingVerification,
    );
    let mut remote = expected.clone();
    remote.status = TaskStatus::InProgress;
    assert_eq!(store.update_from_sync(&remote, &expected).unwrap(), None);
    assert!(store.get(&task.id).unwrap().lifecycle_matches(&expected));
    // Ordinary body updates retain the intent and remain permitted.
    remote.status = expected.status;
    remote.description = "new teammate context".into();
    assert!(
        store
            .update_from_sync(&remote, &expected)
            .unwrap()
            .is_some()
    );
    assert_eq!(store.get(&task.id).unwrap().description, remote.description);
    assert_eq!(
        crate::get_latest_worker_delivery(temp.path(), &task.id)
            .unwrap()
            .unwrap()
            .1
            .state,
        cas_types::WorkerDeliveryState::AwaitingVerification
    );
}

#[test]
fn sync_update_protects_incomplete_delivery_and_preserves_local_rework() {
    use cas_types::WorkerDeliveryState::*;
    for (state, should_apply) in [
        (AwaitingVerification, false),
        (AwaitingMerge, false),
        (MergeAuthorized, false),
        (Merged, false),
        (CloseReady, false),
        (Delivered, true),
        (VerificationFailed, false),
        (ChangesRequested, false),
        (Conflict, false),
        (Stale, false),
        (RepoMismatch, false),
        (TipChanged, false),
    ] {
        let (temp, store) = create_test_store();
        let mut local = Task::new("cas-86eb-states".into(), "parked delivery".into());
        local.status = TaskStatus::AwaitingMerge;
        local.deliverables.parked_branch = Some("factory/replay".into());
        local.deliverables.factory_branch_anchor = Some("a".repeat(40));
        store.add(&local).unwrap();
        let expected = store.get(&local.id).unwrap();
        add_sync_test_delivery(temp.path(), &local.id, state);
        let mut remote = expected.clone();
        remote.status = TaskStatus::InProgress;
        let result = store.update_from_sync(&remote, &expected).unwrap();
        assert_eq!(result.is_some(), should_apply, "{state}");
        let stored = store.get(&local.id).unwrap();
        if should_apply {
            assert_eq!(stored.status, TaskStatus::InProgress, "{state}");
            assert!(stored.deliverables.parked_branch.is_none(), "{state}");
            assert!(
                stored.deliverables.factory_branch_anchor.is_none(),
                "{state}"
            );
        } else {
            assert!(stored.lifecycle_matches(&expected), "{state}");
            assert_eq!(stored.updated_at, expected.updated_at, "{state}");
            // Authorized lifecycle actions still use the ordinary write path;
            // the cloud guard cannot disable local conflict rework.
            store.update(&remote).unwrap();
            let reworking = store.get(&local.id).unwrap();
            assert_eq!(reworking.status, TaskStatus::InProgress, "{state}");
            assert!(reworking.deliverables.factory_branch_anchor.is_none(), "{state}");
        }
    }
}

#[test]
fn proof_targets_roundtrip_json_and_read_legacy_fragments() {
    let (_temp, store) = create_test_store();
    let mut task = Task::new("proof-targets".into(), "Proof normalization".into());
    task.proof_targets = vec!["with,commas".into(), "rules".into()];
    store.add(&task).unwrap();
    assert_eq!(
        store.get(&task.id).unwrap().proof_targets,
        task.proof_targets
    );
    {
        let conn = store.conn.lock().unwrap();
        conn.execute(
            "UPDATE tasks SET proof_targets=?1 WHERE id=?2",
            rusqlite::params![
                r#"["cas --lib rules", "cas --lib maintenance_jobs"], core"#,
                task.id
            ],
        )
        .unwrap();
    }
    let mut read = store.get(&task.id).unwrap();
    assert_eq!(
        read.proof_targets,
        ["cas --lib rules", "cas --lib maintenance_jobs", "core"]
    );
    read.proof_targets.push("updates".into());
    store.update(&read).unwrap();
    assert_eq!(
        store.get(&task.id).unwrap().proof_targets,
        read.proof_targets
    );
    let conn = store.conn.lock().unwrap();
    let encoded: String = conn
        .query_row(
            "SELECT proof_targets FROM tasks WHERE id=?1",
            [&task.id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Vec<String>>(&encoded).unwrap(),
        read.proof_targets
    );
}

/// cas-1980 (cas-9ebd): a task can hold two parent edges after a re-parent.
/// The parent epic readers (worktree_merge, close, QA follow-ups) must see the
/// open epic, not the closed one that happens to sort first.
#[test]
fn parent_epic_prefers_the_open_epic_over_a_closed_one_cas_1980() {
    let (_temp, store) = create_test_store();
    let mut closed = Task::new("cas-c10d".to_string(), "Finished epic".to_string());
    closed.task_type = TaskType::Epic;
    closed.status = TaskStatus::Closed;
    store.add(&closed).unwrap();
    let mut live = Task::new("cas-e9e1".to_string(), "Live epic".to_string());
    live.task_type = TaskType::Epic;
    store.add(&live).unwrap();
    let child = Task::new("cas-9ebd".to_string(), "Re-parented child".to_string());
    store.add(&child).unwrap();
    for parent in [&closed.id, &live.id] {
        store
            .add_dependency(&Dependency::new(
                child.id.clone(),
                parent.clone(),
                DependencyType::ParentChild,
            ))
            .unwrap();
    }
    assert_eq!(
        store
            .get_parent_epic(&child.id)
            .unwrap()
            .map(|epic| epic.id),
        Some(live.id.clone())
    );

    // With only the closed parent left, it is still reported (callers refuse it).
    store.remove_dependency(&child.id, &live.id).unwrap();
    assert_eq!(
        store
            .get_parent_epic(&child.id)
            .unwrap()
            .map(|epic| epic.id),
        Some(closed.id.clone())
    );
}

#[test]
fn parent_epic_orders_nonterminal_parents_and_retains_terminal_only_cas_1980() {
    for terminal in [TaskStatus::Closed, TaskStatus::Cancelled] {
        let (_temp, store) = create_test_store();
        let child = Task::new("cas-child".into(), "Child".into());
        store.add(&child).unwrap();
        for (id, status, age) in [
            ("cas-terminal", terminal, 0),
            ("cas-new", TaskStatus::Blocked, 1),
            ("cas-old", TaskStatus::InProgress, 2),
        ] {
            let mut epic = Task::new(id.into(), "Epic".into());
            epic.task_type = TaskType::Epic;
            epic.status = status;
            store.add(&epic).unwrap();
            let mut dependency =
                Dependency::new(child.id.clone(), id.into(), DependencyType::ParentChild);
            dependency.created_at = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
                .unwrap()
                .with_timezone(&chrono::Utc)
                - chrono::Duration::seconds(age);
            store.add_dependency(&dependency).unwrap();
        }
        assert_eq!(
            store.get_parent_epic(&child.id).unwrap().unwrap().id,
            "cas-new"
        );
        store.remove_dependency(&child.id, "cas-new").unwrap();
        assert_eq!(
            store.get_parent_epic(&child.id).unwrap().unwrap().id,
            "cas-old"
        );
        store.remove_dependency(&child.id, "cas-old").unwrap();
        assert_eq!(
            store.get_parent_epic(&child.id).unwrap().unwrap().status,
            terminal
        );
        store.remove_dependency(&child.id, "cas-terminal").unwrap();
        assert!(store.get_parent_epic(&child.id).unwrap().is_none());
    }
}

/// cas-0e57: opening an initialized task store must not need the write lock.
/// The revision backfill ran on every open and queued behind (or failed
/// against) any connection holding the lock during a fleet boot.
#[test]
fn init_of_an_initialized_store_reads_only_cas_0e57() {
    let (temp, store) = create_test_store();
    let task = Task::new("cas-0e57-a".to_string(), "existing".to_string());
    store.add(&task).unwrap();

    let locker = rusqlite::Connection::open(temp.path().join("cas.db")).unwrap();
    locker.execute_batch("BEGIN IMMEDIATE").unwrap();
    SqliteTaskStore::open(temp.path()).unwrap().init().unwrap();
    locker.execute_batch("ROLLBACK").unwrap();

    // A row written without its revision (as before the revision table
    // existed) is still backfilled once the lock is free.
    locker
        .execute(
            "DELETE FROM task_mutation_revisions WHERE entity_id = ?1",
            ["cas-0e57-a"],
        )
        .unwrap();
    store.init().unwrap();
    let revisions: i64 = locker
        .query_row(
            "SELECT COUNT(*) FROM task_mutation_revisions WHERE entity_id = ?1",
            ["cas-0e57-a"],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(revisions, 1);
}

#[test]
fn cas_bfa1_epic_for_branch_prefers_live_owner_and_bounds_lookup() {
    let (_temp, store) = create_test_store();
    for (id, status, kind, branch) in [
        ("closed", TaskStatus::Closed, TaskType::Epic, "epic/target"),
        (
            "cancelled",
            TaskStatus::Cancelled,
            TaskType::Epic,
            "epic/target",
        ),
        ("live", TaskStatus::Open, TaskType::Epic, "epic/target"),
        ("child", TaskStatus::Open, TaskType::Task, "epic/target"),
        ("other", TaskStatus::Open, TaskType::Epic, "epic/other"),
    ] {
        let mut task = Task::new(id.into(), id.into());
        task.status = status;
        task.task_type = kind;
        task.branch = Some(branch.into());
        store.add(&task).unwrap();
    }
    assert_eq!(
        store.epic_for_branch("epic/target").unwrap().unwrap().id,
        "live"
    );
    assert_eq!(
        store.epic_for_branch("epic/other").unwrap().unwrap().id,
        "other"
    );
    assert!(store.epic_for_branch("epic/missing").unwrap().is_none());
    store.delete("live").unwrap();
    assert!(
        store
            .epic_for_branch("epic/target")
            .unwrap()
            .unwrap()
            .is_terminal()
    );
}

/// cas-ddbe: the director's per-refresh read parsed the deliverables of every closed
/// task. A finished, non-epic task now carries them only when they say it closed as
/// evidence-only or a negative result, which is all the board reads from them, so
/// what counts as delivered is unchanged.
#[test]
fn task_heads_read_drops_finished_deliverables_the_board_never_reads_cas_ddbe() {
    let (_temp, store) = create_test_store();
    let batch = || cas_types::IntegrationBatchEvidence {
        branch: "b".into(), tip: "t".into(), base: "x".into(), delivered_head: "d".into(),
        supervisor_id: "s".into(), recorded_at: chrono::Utc::now(),
    };
    let mut bulky = Task::new("cas-ddbe1".into(), "Closed with receipts".into());
    bulky.status = TaskStatus::Closed;
    bulky.deliverables.work_target = Some(cas_types::WorkTarget { repo_selector: "/r".into(), target_branch: "epic/x".into() });
    bulky.deliverables.integration_batch = Some(batch());
    let mut evidence = Task::new("cas-ddbe2".into(), "Closed as evidence".into());
    evidence.status = TaskStatus::Closed;
    evidence.deliverables.evidence_only = Some(cas_types::EvidenceOnlyEvidence {
        artifact_path: "/a".into(), reference: "pr".into(), rationale: "r".into(), supervisor_id: "s".into(),
        supervisor_name: "sup".into(), commit_sha: "c".into(), base_sha: "b".into(), paths: vec![],
    });
    let mut epic = Task::new("cas-ddbe3".into(), "Closed epic".into());
    epic.task_type = TaskType::Epic;
    epic.status = TaskStatus::Closed;
    epic.deliverables.work_target = Some(cas_types::WorkTarget { repo_selector: "/r".into(), target_branch: "epic/y".into() });
    let mut open = Task::new("cas-ddbe4".into(), "Open".into());
    open.deliverables.integration_batch = Some(batch());
    for task in [&bulky, &evidence, &epic, &open] {
        store.add(task).unwrap();
    }
    let (tasks, _, _) = store.list_heads_with_parent_deps_and_start_gates().unwrap();
    let head = |id: &str| tasks.iter().find(|row| row.id == id).unwrap();
    assert!(head("cas-ddbe1").deliverables.work_target.is_none() && head("cas-ddbe1").deliverables.integration_batch.is_none(), "a finished task's unread deliverables are not carried");
    assert!(head("cas-ddbe1").counts_as_delivered(), "still counts as delivered");
    assert!(head("cas-ddbe2").deliverables.evidence_only.is_some() && head("cas-ddbe2").counts_as_delivered(), "evidence-only survives");
    assert!(head("cas-ddbe3").deliverables.work_target.is_some(), "an epic keeps its deliverables for its branch");
    assert!(head("cas-ddbe4").deliverables.integration_batch.is_some(), "an open task keeps its deliverables");
}

/// cas-ddbe: the director reads every task header each refresh, but a few move
/// between two refreshes. A repeat read takes from the table only the rows whose
/// mutation revision moved, and returns exactly what a cold read of a second
/// store on the same database returns.
#[test]
fn task_heads_read_takes_only_the_rows_that_changed_cas_ddbe() {
    let (temp, store) = create_test_store();
    for n in 0..30 {
        let mut task = Task::new(format!("cas-ddbe-r{n:02}"), format!("Task {n}"));
        task.priority = Priority(n % 3);
        store.add(&task).unwrap();
    }
    let same_as_cold = |store: &SqliteTaskStore| {
        let (warm, _, _) = store.list_heads_with_parent_deps_and_start_gates().unwrap();
        let cold_store = SqliteTaskStore::open(temp.path()).unwrap();
        let (cold, _, _) = cold_store.list_heads_with_parent_deps_and_start_gates().unwrap();
        assert_eq!(warm.len(), cold.len());
        for (a, b) in warm.iter().zip(&cold) {
            assert_eq!((&a.id, a.status, a.priority.0, &a.title, a.updated_at), (&b.id, b.status, b.priority.0, &b.title, b.updated_at));
        }
        warm
    };

    same_as_cold(&store);
    assert_eq!(store.last_heads_rows_read(), 30, "the first read takes every row");
    same_as_cold(&store);
    assert_eq!(store.last_heads_rows_read(), 0, "an unchanged table is not read again");

    let mut moved = store.get("cas-ddbe-r07").unwrap();
    moved.status = TaskStatus::InProgress;
    moved.title = "Renamed".into();
    store.update(&moved).unwrap();
    store.add(&Task::new("cas-ddbe-new".into(), "Added later".into())).unwrap();
    store.delete("cas-ddbe-r11").unwrap();
    let after = same_as_cold(&store);
    assert_eq!(store.last_heads_rows_read(), 2, "an updated row and an added row are read; a deleted one is dropped");
    assert!(after.iter().any(|t| t.id == "cas-ddbe-r07" && t.status == TaskStatus::InProgress && t.title == "Renamed"));
    assert!(after.iter().all(|t| t.id != "cas-ddbe-r11") && after.iter().any(|t| t.id == "cas-ddbe-new"));
    assert!(after.windows(2).all(|w| w[0].priority.0 < w[1].priority.0 || (w[0].priority.0 == w[1].priority.0 && w[0].created_at >= w[1].created_at)), "priority, then newest first");
}

#[test]
fn task_heads_read_carries_no_body_text_cas_5461() {
    let (_temp, store) = create_test_store();
    let mut task = Task::new("cas-5461".into(), "Director row".into());
    task.notes = "n".repeat(64 * 1024);
    task.description = "body".into();
    task.status = TaskStatus::AwaitingMerge;
    task.assignee = Some("worker".into());
    store.add(&task).unwrap();

    let (tasks, _, _) = store.list_heads_with_parent_deps_and_start_gates().unwrap();
    let head = tasks.iter().find(|row| row.id == task.id).unwrap();
    assert_eq!((head.title.as_str(), head.status, head.assignee.as_deref()), ("Director row", TaskStatus::AwaitingMerge, Some("worker")));
    assert!(head.notes.is_empty() && head.description.is_empty(), "the factory director's per-refresh read must not copy task bodies");
}
