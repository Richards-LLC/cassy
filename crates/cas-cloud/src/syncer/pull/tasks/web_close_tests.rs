use super::{CloudSyncer, is_web_close_tombstone, merge_task_notes, reconcile_web_close};
use crate::cloud::syncer::{CloudSyncerConfig, ConflictResolution, UpsertResult};
use crate::cloud::{CloudConfig, EntityType, SyncOperation, SyncQueue};
use crate::store::{init_cas_dir, open_task_store};
use crate::types::{Task, TaskStatus};
use serde_json::json;
use std::sync::Arc;
use tempfile::TempDir;

fn closed_tombstone(id: &str) -> Task {
    let mut t = Task::new(id.to_string(), format!("title {id}"));
    t.status = TaskStatus::Closed;
    t.close_reason = Some("closed from web by teammate".to_string());
    t.closed_at = Some(chrono::Utc::now());
    t
}

#[test]
fn detects_web_close_marker() {
    assert!(is_web_close_tombstone(
        &json!({ "id": "t1", "closed_via": "web" })
    ));
    // Our own pushed closes never carry closed_via == "web".
    assert!(!is_web_close_tombstone(
        &json!({ "id": "t1", "status": "closed" })
    ));
    assert!(!is_web_close_tombstone(
        &json!({ "id": "t1", "closed_via": "cli" })
    ));
    assert!(!is_web_close_tombstone(
        &json!({ "id": "t1", "closed_via": null })
    ));
}

#[test]
fn reconcile_forces_close_on_open_task_even_if_local_is_newer() {
    let temp = TempDir::new().unwrap();
    let cas_dir = init_cas_dir(temp.path()).unwrap();
    let store = open_task_store(&cas_dir).unwrap();

    // Local in-progress task, assigned, with a NEWER updated_at than the
    // tombstone — a timestamp-gated upsert would skip it; the web close
    // must apply regardless.
    let mut local = Task::new("t-web".to_string(), "title".to_string());
    local.assignee = Some("agent-x".to_string());
    local.status = TaskStatus::InProgress;
    local.updated_at = chrono::Utc::now() + chrono::Duration::hours(1);
    store.add(&local).unwrap();

    let outcome = reconcile_web_close(
        &*store,
        closed_tombstone("t-web"),
        "sync-web",
        "personal_pull",
    )
    .unwrap();
    assert!(matches!(outcome, UpsertResult::Updated));

    let got = store.get("t-web").unwrap();
    assert_eq!(got.status, TaskStatus::Closed);
    assert_eq!(
        got.close_reason.as_deref(),
        Some("closed from web by teammate")
    );
    assert!(
        got.assignee.is_none(),
        "assignee must be cleared on web close"
    );
}

#[test]
fn reconcile_preserves_locally_authored_content() {
    // P1 (cas-71f7 review): a web close must NOT clobber local-only,
    // not-yet-pushed body content. Only the close signal is applied.
    let temp = TempDir::new().unwrap();
    let cas_dir = init_cas_dir(temp.path()).unwrap();
    let store = open_task_store(&cas_dir).unwrap();

    let mut local = Task::new("t-content".to_string(), "title".to_string());
    local.status = TaskStatus::InProgress;
    local.description = "local description not yet pushed".to_string();
    local.notes = "local working notes".to_string();
    local.updated_at = chrono::Utc::now() + chrono::Duration::hours(1);
    store.add(&local).unwrap();

    // Tombstone carries empty body fields (server snapshot) + the close.
    let outcome = reconcile_web_close(
        &*store,
        closed_tombstone("t-content"),
        "sync-web",
        "personal_pull",
    )
    .unwrap();
    assert!(matches!(outcome, UpsertResult::Updated));

    let got = store.get("t-content").unwrap();
    assert_eq!(got.status, TaskStatus::Closed);
    assert_eq!(
        got.close_reason.as_deref(),
        Some("closed from web by teammate")
    );
    // Local-authored content survives the close.
    assert_eq!(got.description, "local description not yet pushed");
    assert!(got.notes.starts_with("local working notes"));
    assert!(got.notes.contains("[CAS_SYNC_STATUS]"));
    assert!(got.assignee.is_none());
}

#[test]
fn reconcile_is_idempotent_on_already_closed() {
    let temp = TempDir::new().unwrap();
    let cas_dir = init_cas_dir(temp.path()).unwrap();
    let store = open_task_store(&cas_dir).unwrap();

    let mut local = Task::new("t-done".to_string(), "title".to_string());
    local.status = TaskStatus::Closed;
    local.close_reason = Some("already closed locally".to_string());
    store.add(&local).unwrap();

    let outcome = reconcile_web_close(
        &*store,
        closed_tombstone("t-done"),
        "sync-web",
        "personal_pull",
    )
    .unwrap();
    assert!(matches!(outcome, UpsertResult::Skipped(_)));
    // The no-op must not clobber the pre-existing local close_reason.
    let got = store.get("t-done").unwrap();
    assert_eq!(got.close_reason.as_deref(), Some("already closed locally"));
}

#[test]
fn reconcile_adds_unknown_closed_task() {
    let temp = TempDir::new().unwrap();
    let cas_dir = init_cas_dir(temp.path()).unwrap();
    let store = open_task_store(&cas_dir).unwrap();

    let outcome = reconcile_web_close(
        &*store,
        closed_tombstone("t-new"),
        "sync-web",
        "personal_pull",
    )
    .unwrap();
    assert!(matches!(outcome, UpsertResult::Created));
    assert_eq!(store.get("t-new").unwrap().status, TaskStatus::Closed);
}

#[test]
fn task_note_union_is_timestamp_ordered_and_deduplicated() {
    let local = "[2026-08-09 10:30] 📝 PROGRESS local follow-up\n\n[2026-08-09 11:30] 📝 PROGRESS shared";
    let remote =
        "[2026-08-09 09:30] 📝 PROGRESS remote first\n\n[2026-08-09 11:30] 📝 PROGRESS shared";

    assert_eq!(
        merge_task_notes(local, remote),
        "[2026-08-09 09:30] 📝 PROGRESS remote first\n\n[2026-08-09 10:30] 📝 PROGRESS local follow-up\n\n[2026-08-09 11:30] 📝 PROGRESS shared"
    );
    // A separately published metadata pointer is its own block, rather
    // than an enrichment of the preceding receipt.
    let receipt = "[2026-08-09 11:30] 📝 PROGRESS shared";
    let pointer = format!("{receipt}\n\nARTIFACT_PROOF: standalone metadata");
    assert_eq!(merge_task_notes(&pointer, receipt), pointer);

    // cas-3588 (cas-1214 incident): the same note arrives with an orphan
    // untimestamped tail on one machine and bare on the other. A pull of
    // notes the store already holds stores each note once, and repeats
    // change nothing.
    let note = "[2026-11-07 18:06] 📝 PROGRESS POST_COMMIT_OUTCOME: `close` answered COMMITTED";
    let local = format!("{note}\n\nRecord one ledger row per live journey.\n\n[2026-11-07 18:14] 📝 PROGRESS later");
    let remote = format!("[2026-11-07 18:05] START CONTEXT\n\n{note}\n\n[2026-11-07 18:14] 📝 PROGRESS later");
    let merged = merge_task_notes(&local, &remote);
    assert_eq!(merged.matches("POST_COMMIT_OUTCOME").count(), 1, "{merged}");
    assert!(merged.contains("Record one ledger row per live journey."), "{merged}");
    assert_eq!(merge_task_notes(&merged, &remote), merged);
    assert_eq!(merge_task_notes(&remote, &merged), merged);
}

#[test]
fn local_task_conflict_unions_notes_and_journals_the_losing_row() {
    let temp = TempDir::new().unwrap();
    let cas_dir = init_cas_dir(temp.path()).unwrap();
    let store = open_task_store(&cas_dir).unwrap();
    let queue = Arc::new(SyncQueue::open(&cas_dir).unwrap());
    queue.init().unwrap();
    let syncer = CloudSyncer::new(
        queue.clone(),
        CloudConfig::default(),
        CloudSyncerConfig::default(),
    );

    let mut local = Task::new("cas-conflict".to_string(), "local title".to_string());
    local.notes = "[2026-08-09 09:00] 📝 PROGRESS local first".to_string();
    store.add(&local).unwrap();
    store
        .append_trusted_note(
            &local.id,
            "[2026-08-09 10:00] published\nARTIFACT_PROOF: trusted",
        )
        .unwrap();
    store
        .append_note(&local.id, "[2026-08-09 11:00] 📝 PROGRESS local last")
        .unwrap();
    let local = store.get(&local.id).unwrap();
    queue
        .enqueue(EntityType::Task, &local.id, SyncOperation::Upsert, None)
        .unwrap();

    let mut remote = local.clone();
    remote.title = "remote title".to_string();
    remote.notes = "[2026-08-09 10:30] 📝 PROGRESS remote note".to_string();
    remote.updated_at += chrono::Duration::minutes(1);
    assert!(matches!(
        syncer.upsert_task(&*store, remote, "sync-test", "personal_pull"),
        Ok(UpsertResult::Updated)
    ));

    let merged = store.get("cas-conflict").unwrap();
    assert_eq!(merged.title, "remote title");
    assert_eq!(
        merged.notes,
        "[2026-08-09 09:00] 📝 PROGRESS local first\n\n[2026-08-09 10:00] published\nARTIFACT_PROOF: trusted\n\n[2026-08-09 10:30] 📝 PROGRESS remote note\n\n[2026-08-09 11:00] 📝 PROGRESS local last"
    );
    assert!(
        merged
            .notes
            .lines()
            .any(|line| line == "ARTIFACT_PROOF: trusted")
    );
    let conflicts = queue.list_conflicts(1).unwrap();
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0].winner_side, "merged");
    assert!(conflicts[0].discarded_row_json.contains("local first"));
}

#[test]
fn next_note_write_compacts_legacy_gate_history_without_losing_decisions() {
    use cas_store::task_note_markers::{is_gate_snapshot, note_blocks};

    let temp = TempDir::new().unwrap();
    let store = open_task_store(&init_cas_dir(temp.path()).unwrap()).unwrap();
    let mut task = Task::new("cas-legacy-gates".into(), "Legacy gates".into());
    let first_head = "a".repeat(40);
    let latest_head = "b".repeat(40);
    let impact = |stamp: &str, head: &str| format!(
        "[{stamp}] Authoritative QA impact @{head}:\n\n| Journey | Status | Share | Invariants and evidence required |\n| --- | --- | --- | --- |\n| FIXTURE | live | unknown | fixture payload |\n\nRecord one ledger row per live journey: PASS, FAIL, NOT A ROUTE, or NOT EXERCISED: <reason>."
    );
    let decision = "[2026-11-10 12:02] ✅ DECISION  retain α exactly  \n\nThe second paragraph matters.";
    let blocker = "[2026-11-10 12:03] 🚧 BLOCKER Keep the physical proof on hold.";
    let operator = "[2026-11-10 12:04] operator:  Do not retry.\n\nKeep both lines.";
    let prediction = |value: &str| format!(
        "Predicted QA impact (paths named in title, description, design and proof targets; not a delivery diff):\n\n| Journey | Status | Share | Invariants and evidence required |\n| --- | --- | --- | --- |\n| FIXTURE | live | unknown | {value} |\n\nRecord one ledger row per live journey: PASS, FAIL, NOT A ROUTE, or NOT EXERCISED: <reason>."
    );
    let artifact = "[2026-11-10 11:58] Published artifact art-fixture";
    let start = "[2026-11-10 11:59] START CONTEXT\n\nComplete instructions beyond the response budget.";
    let start_tail = "Related context kept with the start instructions.";
    let current_prediction = prediction("second prediction");
    let standalone_prediction = format!("[2026-11-10 11:59] {current_prediction}");
    let current_impact = impact("2026-11-10 12:05", &latest_head);
    task.notes = [
        artifact, &prediction("first prediction"), start, &current_prediction, start_tail,
        impact("2026-11-10 12:00", &first_head).as_str(),
        decision, blocker, operator, &current_impact,
    ].join("\n\n");
    store.add(&task).unwrap();
    let next = "[2026-11-10 12:07] 📝 PROGRESS updated receipt";
    store.append_note(&task.id, next).unwrap();
    let compacted = store.get(&task.id).unwrap().notes;
    let snapshots = |notes: &str| note_blocks(notes).into_iter().filter(|block| is_gate_snapshot(block)).count();
    assert_eq!(snapshots(&compacted), 2);
    assert_eq!(compacted, [artifact, start, start_tail, decision, blocker, operator,
        &current_impact, next, &standalone_prediction].join("\n\n"));
    for merged in [merge_task_notes(&compacted, &task.notes), merge_task_notes(&task.notes, &compacted)] {
        assert_eq!(snapshots(&merged), 2);
        for note in [artifact, decision, blocker, operator, &current_impact, next, &standalone_prediction] {
            assert!(merged.contains(note));
        }
    }
}

#[test]
fn stale_active_remote_row_cannot_resurrect_closed_task_and_is_retained_as_conflict() {
    let temp = TempDir::new().unwrap();
    let cas_dir = init_cas_dir(temp.path()).unwrap();
    let store = open_task_store(&cas_dir).unwrap();
    let queue = Arc::new(SyncQueue::open(&cas_dir).unwrap());
    queue.init().unwrap();
    let syncer = CloudSyncer::new(
        queue.clone(),
        CloudConfig::default(),
        CloudSyncerConfig::default(),
    );

    let mut local = Task::new("cas-gh451".to_string(), "closed incident".to_string());
    local.status = TaskStatus::Closed;
    local.closed_at = Some(chrono::Utc::now() - chrono::Duration::hours(2));
    local.close_reason = Some("production incident remediated".to_string());
    store.add(&local).unwrap();

    // Mirrors GH #451: a cloud row is stamped newer, but contains only an
    // active status and no authorised reopen record.
    let mut stale_remote = local.clone();
    stale_remote.status = TaskStatus::Open;
    stale_remote.closed_at = None;
    stale_remote.close_reason = None;
    stale_remote.updated_at = chrono::Utc::now();
    assert!(matches!(
        syncer.upsert_task(&*store, stale_remote, "sync-gh451", "personal_pull"),
        Ok(UpsertResult::Skipped(_))
    ));

    let retained = store.get("cas-gh451").unwrap();
    assert_eq!(retained.status, TaskStatus::Closed);
    assert_eq!(
        retained.close_reason.as_deref(),
        Some("production incident remediated")
    );
    let conflicts = queue.list_conflicts(1).unwrap();
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0].winner_side, "local");
    assert_eq!(conflicts[0].strategy, "terminal_status_guard");
    assert!(conflicts[0].discarded_row_json.contains("rejected_remote"));
}

#[test]
fn team_remote_wins_cannot_bypass_terminal_status_guard() {
    let temp = TempDir::new().unwrap();
    let cas_dir = init_cas_dir(temp.path()).unwrap();
    let store = open_task_store(&cas_dir).unwrap();
    let queue = Arc::new(SyncQueue::open(&cas_dir).unwrap());
    queue.init().unwrap();
    let syncer = CloudSyncer::new(queue, CloudConfig::default(), CloudSyncerConfig::default());

    let mut local = Task::new("cas-team-terminal".to_string(), "closed task".to_string());
    local.status = TaskStatus::Cancelled;
    local.closed_at = Some(chrono::Utc::now() - chrono::Duration::hours(1));
    store.add(&local).unwrap();

    let mut remote = local.clone();
    remote.status = TaskStatus::InProgress;
    remote.updated_at = chrono::Utc::now();
    assert!(matches!(
        syncer.upsert_task_with_strategy(
            &*store,
            remote,
            crate::cloud::syncer::ConflictResolution::RemoteWins,
            "sync-team",
            "team_pull",
        ),
        Ok(UpsertResult::Skipped(_))
    ));
    assert_eq!(
        store.get("cas-team-terminal").unwrap().status,
        TaskStatus::Cancelled
    );
}

#[test]
fn explicit_remote_reopen_applies_and_has_machine_provenance() {
    let temp = TempDir::new().unwrap();
    let cas_dir = init_cas_dir(temp.path()).unwrap();
    let store = open_task_store(&cas_dir).unwrap();
    let queue = Arc::new(SyncQueue::open(&cas_dir).unwrap());
    queue.init().unwrap();
    let syncer = CloudSyncer::new(queue, CloudConfig::default(), CloudSyncerConfig::default());

    let mut local = Task::new("cas-reopen".to_string(), "closed task".to_string());
    local.status = TaskStatus::Closed;
    local.closed_at = Some(chrono::Utc::now() - chrono::Duration::hours(1));
    local.close_reason = Some("original delivery merged".to_string());
    store.add(&local).unwrap();

    let mut remote = local.clone();
    remote.status = TaskStatus::Open;
    remote.closed_at = None;
    remote.close_reason = None;
    remote.updated_at = chrono::Utc::now() + chrono::Duration::minutes(1);
    remote.notes = format!(
        "[{}] Reopened: actor=remote-supervisor reason=regression found after deployment",
        chrono::Utc::now().format("%Y-%m-%d %H:%M")
    );
    assert!(matches!(
        syncer.upsert_task(&*store, remote, "sync-reopen", "personal_pull"),
        Ok(UpsertResult::Updated)
    ));

    let reopened = store.get("cas-reopen").unwrap();
    assert_eq!(reopened.status, TaskStatus::Open);
    assert!(reopened.notes.contains("[CAS_SYNC_STATUS]"));
    assert!(reopened.notes.contains("sync_id=sync-reopen"));
    assert!(reopened.notes.contains("source=personal_pull"));
    assert!(reopened.notes.contains("prior_status=closed"));
    assert!(
        reopened
            .notes
            .contains("prior_close_reason=original delivery merged")
    );
}

#[test]
fn terminal_sync_rejects_unattributed_reopen_note() {
    let temp = TempDir::new().unwrap();
    let cas_dir = init_cas_dir(temp.path()).unwrap();
    let store = open_task_store(&cas_dir).unwrap();
    let queue = Arc::new(SyncQueue::open(&cas_dir).unwrap());
    queue.init().unwrap();
    let syncer = CloudSyncer::new(queue, CloudConfig::default(), CloudSyncerConfig::default());

    let mut local = Task::new("cas-unattributed-reopen".into(), "closed task".into());
    local.status = TaskStatus::Closed;
    local.closed_at = Some(chrono::Utc::now() - chrono::Duration::hours(1));
    store.add(&local).unwrap();

    let mut remote = local.clone();
    remote.status = TaskStatus::Open;
    remote.closed_at = None;
    remote.updated_at = chrono::Utc::now() + chrono::Duration::minutes(1);
    remote.notes = format!(
        "[{}] Reopened: regression found after deployment",
        chrono::Utc::now().format("%Y-%m-%d %H:%M")
    );

    assert!(matches!(
        syncer.upsert_task(&*store, remote, "sync-unattributed", "personal_pull"),
        Ok(UpsertResult::Skipped(_))
    ));
    assert_eq!(
        store.get("cas-unattributed-reopen").unwrap().status,
        TaskStatus::Closed,
        "sync must not accept a terminal exit lacking actor and reason"
    );
}

#[test]
fn all_task_upsert_routes_guard_stale_lifecycle_but_keep_body_strategy() {
    for route in 0..3 {
        let temp = TempDir::new().unwrap();
        let cas_dir = init_cas_dir(temp.path()).unwrap();
        let store = open_task_store(&cas_dir).unwrap();
        let queue = Arc::new(SyncQueue::open(&cas_dir).unwrap());
        queue.init().unwrap();
        let syncer = CloudSyncer::new(
            queue.clone(),
            CloudConfig::default(),
            CloudSyncerConfig::default(),
        );
        let mut local = Task::new("cas-86eb-paths".into(), "parked".into());
        local.status = TaskStatus::AwaitingMerge;
        local.deliverables.factory_branch_anchor = Some("a".repeat(40));
        local.deliverables.parked_branch = Some("factory/replay".into());
        store.add(&local).unwrap();
        let mut remote = local.clone();
        remote.status = TaskStatus::InProgress;
        remote.updated_at -= chrono::Duration::seconds(1);
        let outcome = match route {
            0 => syncer.upsert_owner_task(&*store, remote, "stale-owner", "team_pull"),
            1 => syncer.upsert_task(&*store, remote, "stale-personal", "personal_pull"),
            _ => syncer.upsert_task_with_strategy(
                &*store,
                remote,
                ConflictResolution::RemoteWins,
                "stale-team",
                "team_pull",
            ),
        }
        .unwrap();
        assert!(matches!(outcome, UpsertResult::Skipped(_)));
        let retained = store.get(&local.id).unwrap();
        assert!(retained.lifecycle_matches(&local));
        assert_eq!(retained.updated_at, local.updated_at);
        let conflicts = queue.list_conflicts(10).unwrap();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].strategy, "task_lifecycle_guard");
        // Body resolution is still configurable; stale RemoteWins/owner
        // bodies can apply when they preserve the lifecycle exactly.
        let mut remote = local.clone();
        remote.title = "owner body update".into();
        remote.updated_at -= chrono::Duration::seconds(1);
        let outcome = match route {
            0 => syncer.upsert_owner_task(&*store, remote, "body-owner", "team_pull"),
            1 => syncer.upsert_task(&*store, remote, "body-personal", "personal_pull"),
            _ => syncer.upsert_task_with_strategy(
                &*store,
                remote,
                ConflictResolution::RemoteWins,
                "body-team",
                "team_pull",
            ),
        }
        .unwrap();
        assert_eq!(matches!(outcome, UpsertResult::Updated), route != 1);
        assert_eq!(
            store.get(&local.id).unwrap().title,
            if route == 1 {
                "parked"
            } else {
                "owner body update"
            }
        );
        let mut imported = local.clone();
        imported.id = format!("imported-{route}");
        let outcome = match route {
            0 => syncer.upsert_owner_task(&*store, imported.clone(), "import-owner", "team_pull"),
            1 => syncer.upsert_task(&*store, imported.clone(), "import-personal", "personal_pull"),
            _ => syncer.upsert_task_with_strategy(&*store, imported.clone(), ConflictResolution::RemoteWins, "import-team", "team_pull"),
        }.unwrap();
        assert!(matches!(outcome, UpsertResult::Created));
        let recorded = store.get(&imported.id).unwrap();
        assert_eq!(recorded.status, TaskStatus::AwaitingMerge);
        let fields: std::collections::BTreeMap<_, _> = recorded.notes.lines().last().unwrap().split_whitespace()
            .filter_map(|word| word.split_once('=')).collect();
        assert_eq!(fields["observer_machine"], cas_types::Agent::get_or_generate_machine_id());
        assert!(chrono::DateTime::parse_from_rfc3339(fields["observed_at"]).is_ok());
        assert_eq!(fields["prior_status"], "not_present");
    }
}

// The application supplies its note writers. Keep the private upsert paths here.
impl CloudSyncer {
    pub(crate) fn check_compacted_note_pulls(
        compact_task_notes: fn(
            &dyn cas_store::TaskStore,
            &std::path::Path,
            &str,
        ) -> anyhow::Result<String>,
    ) {
        fn peer(notes: &str) -> (TempDir, Arc<dyn cas_store::TaskStore>, CloudSyncer) {
            let temp = TempDir::new().unwrap();
            let cas_dir = init_cas_dir(temp.path()).unwrap();
            let store = open_task_store(&cas_dir).unwrap();
            let queue = Arc::new(SyncQueue::open(&cas_dir).unwrap());
            queue.init().unwrap();
            let syncer = CloudSyncer::new(queue, CloudConfig::default(), CloudSyncerConfig::default());
            let mut task = Task::new("cas-gh2309".to_string(), "oversized notes".to_string());
            task.notes = notes.to_string();
            store.add(&task).unwrap();
            (temp, store, syncer)
        }
        let lines = (0..30)
            .map(|i| format!("[2026-11-20 10:{i:02}] 📝 PROGRESS bulk {i}"))
            .collect::<Vec<_>>();
        let concurrent = "[2026-12-01 10:00] 📝 PROGRESS concurrent";
        let decision = cas_store::request_changes_audit_note(
            chrono::DateTime::parse_from_rfc3339("2026-11-19T10:00:00Z").unwrap().with_timezone(&chrono::Utc),
            "Preserve the review decision", "Keep prior commits",
        );
        let initial = format!("{decision}\n\n{}", lines.join("\n\n"));
        for compacted_peer_pulls in [false, true] {
            let (_a, compacted, compacted_sync) = peer(&initial);
            let (_b, stale, stale_sync) = peer(&initial);
            let archive = TempDir::new().unwrap();
            compact_task_notes(&*compacted, archive.path(), "cas-gh2309").unwrap();
            let compacted_notes = compacted.get("cas-gh2309").unwrap().notes;
            assert!(cas_store::task_note_markers::note_blocks(&compacted_notes).contains(&decision.as_str()));
            stale.append_note("cas-gh2309", concurrent).unwrap();

            let (receiver, receiver_sync, sender) = if compacted_peer_pulls {
                (&compacted, &compacted_sync, &stale)
            } else {
                (&stale, &stale_sync, &compacted)
            };
            let mut remote = sender.get("cas-gh2309").unwrap();
            remote.updated_at = receiver.get("cas-gh2309").unwrap().updated_at + chrono::Duration::minutes(1);
            let sent = remote.notes.clone();
            assert!(matches!(
                receiver_sync.upsert_task(&**receiver, remote, "sync-gh2309", "personal_pull"),
                Ok(UpsertResult::Updated)
            ));

            let notes = receiver.get("cas-gh2309").unwrap().notes;
            let blocks = cas_store::task_note_markers::note_blocks(&notes);
            for (i, line) in lines.iter().enumerate() {
                assert_eq!(blocks.contains(&line.as_str()), i >= 10, "bulk {i}, compacted_peer_pulls={compacted_peer_pulls}");
            }
            assert_eq!(blocks.iter().filter(|block| **block == concurrent).count(), 1);
            assert_eq!(blocks.iter().filter(|block| **block == decision.as_str()).count(), 1);
            assert_eq!(blocks.iter().filter(|block| block.contains("NOTES_COMPACTED")).count(), 1);
            assert_eq!(merge_task_notes(&notes, &sent), notes);
        }
    }

    pub(crate) fn check_repark_after_close(
        closed_note: fn(chrono::DateTime<chrono::Utc>, &str) -> String,
        parked_note: fn(chrono::DateTime<chrono::Utc>, &str) -> String,
    ) {
        use chrono::TimeZone;
        let at = |h: u32, m: u32, s: u32| chrono::Utc.with_ymd_and_hms(2026, 12, 5, h, m, s).unwrap();
        let temp = TempDir::new().unwrap();
        let cas_dir = init_cas_dir(temp.path()).unwrap();
        let store = open_task_store(&cas_dir).unwrap();
        let queue = Arc::new(SyncQueue::open(&cas_dir).unwrap());
        queue.init().unwrap();
        let syncer = CloudSyncer::new(queue, CloudConfig::default(), CloudSyncerConfig::default());

        let close_note = closed_note(at(0, 34, 0), "PASS delivered");
        let park_note = parked_note(at(11, 18, 46), "MERGE REQUIRED");
        for park_note_already_local in [false, true] {
            let (closed_anchor, parked_anchor) = ("a".repeat(40), "b".repeat(40));
            let mut closed = Task::new(format!("cas-c959-closed-{park_note_already_local}"), "closed on one machine".into());
            closed.status = TaskStatus::Closed;
            closed.assignee = Some("golden-panda-6".into());
            closed.updated_at = at(0, 34, 0);
            closed.closed_at = Some(at(0, 34, 0));
            closed.close_reason = Some("PASS delivered".into());
            closed.notes = if park_note_already_local { format!("{close_note}\n\n{park_note}") } else { close_note.clone() };
            closed.deliverables.factory_branch_anchor = Some(closed_anchor.clone());
            closed.deliverables.green_merge_commit = Some("c".repeat(40));
            store.add(&closed).unwrap();
            let stale_close = store.get(&closed.id).unwrap();

            let mut reparked = stale_close.clone();
            reparked.status = TaskStatus::AwaitingMerge;
            reparked.assignee = Some("vivid-tiger-80".into());
            reparked.updated_at = at(11, 20, 10);
            reparked.closed_at = None;
            reparked.close_reason = None;
            reparked.deliverables = Default::default();
            reparked.deliverables.record_park(Some("factory/vivid-tiger-80"), Some(&parked_anchor), Some("vivid-tiger-80"));
            reparked.notes = format!("{close_note}\n\n{park_note}");

            let applied = syncer.upsert_task_with_owner_preference(&*store, reparked, true, None, "sync-c959", "team_pull");
            assert!(matches!(applied, Ok(UpsertResult::Updated)), "the re-park never replaced the close (park note already local: {park_note_already_local})");
            let adopted = store.get(&closed.id).unwrap();
            assert_eq!(adopted.status, TaskStatus::AwaitingMerge);
            assert_eq!(adopted.assignee.as_deref(), Some("vivid-tiger-80"));
            assert_eq!(adopted.deliverables.factory_branch_anchor.as_deref(), Some(parked_anchor.as_str()));
            assert_eq!(adopted.deliverables.parked_branch.as_deref(), Some("factory/vivid-tiger-80"));
            assert!(adopted.closed_at.is_none());

            let mut replay = stale_close;
            replay.updated_at = at(11, 30, 0);
            let replayed = syncer.upsert_task_with_owner_preference(&*store, replay, true, None, "sync-replay", "team_pull");
            assert!(matches!(replayed, Ok(UpsertResult::Skipped(_))), "the stale close ended the new park");
            let kept = store.get(&closed.id).unwrap();
            assert_eq!(kept.status, TaskStatus::AwaitingMerge);
            assert_eq!(kept.deliverables.factory_branch_anchor.as_deref(), Some(parked_anchor.as_str()));
        }
    }
}
