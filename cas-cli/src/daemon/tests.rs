use chrono::{Duration, Utc};
use std::sync::Arc;

use crate::daemon::decay::apply_memory_decay;
use crate::daemon::{CodeIndexResult, DaemonConfig, DaemonStatus, WatchEvent, run_once};
use crate::store::Store;
use crate::store::mock::MockStore;
use crate::types::{Entry, EntryType, MemoryTier};

#[test]
fn test_daemon_config_default() {
    let config = DaemonConfig::default();
    assert_eq!(config.interval_minutes, 30);
    assert_eq!(config.model, crate::light_lane::default_model());
    assert!(config.auto_prune);
}

#[test]
fn memory_decay_status_round_trips_atomically() {
    let temp = tempfile::tempdir().unwrap();

    super::MemoryDecayStatus::write(temp.path(), 7, 3).unwrap();

    let status = super::MemoryDecayStatus::read(temp.path()).unwrap();
    assert_eq!(status.curated_entries_protected, 7);
    assert_eq!(status.promoted_on_access, 3);
    assert!(status.recorded_at <= Utc::now());
}

fn make_entry(id: &str, entry_type: EntryType, tier: MemoryTier) -> Entry {
    Entry {
        id: id.to_string(),
        content: format!("Content for {id}"),
        entry_type,
        memory_tier: tier,
        created: Utc::now(),
        importance: 0.5,
        stability: 0.5,
        ..Default::default()
    }
}

fn make_store(entries: Vec<Entry>) -> Arc<dyn Store> {
    Arc::new(MockStore::with_entries(entries)) as Arc<dyn Store>
}

#[test]
fn test_observation_without_feedback_moves_to_cold() {
    let mut observation = make_entry("obs-001", EntryType::Observation, MemoryTier::Working);
    observation.helpful_count = 0;
    observation.harmful_count = 0;

    let store = make_store(vec![observation]);
    let count = apply_memory_decay(&store).unwrap();

    assert_eq!(count, 1);

    let updated = store.get("obs-001").unwrap();
    assert_eq!(updated.memory_tier, MemoryTier::Cold);
}

#[test]
fn test_observation_with_positive_feedback_stays_working() {
    let mut observation = make_entry("obs-001", EntryType::Observation, MemoryTier::Working);
    observation.helpful_count = 1;
    observation.harmful_count = 0;

    let store = make_store(vec![observation]);
    let _count = apply_memory_decay(&store).unwrap();

    let updated = store.get("obs-001").unwrap();
    assert_eq!(updated.memory_tier, MemoryTier::Working);
}

#[test]
fn test_low_importance_moves_to_cold() {
    let mut low_imp = make_entry("low-001", EntryType::Learning, MemoryTier::Working);
    low_imp.importance = 0.2;
    low_imp.helpful_count = 0;
    low_imp.harmful_count = 0;

    let store = make_store(vec![low_imp]);
    let count = apply_memory_decay(&store).unwrap();

    assert_eq!(count, 1);

    let updated = store.get("low-001").unwrap();
    assert_eq!(updated.memory_tier, MemoryTier::Cold);
}

#[test]
fn test_low_importance_with_feedback_stays_working() {
    let mut low_imp = make_entry("low-001", EntryType::Learning, MemoryTier::Working);
    low_imp.importance = 0.2;
    low_imp.helpful_count = 1;

    let store = make_store(vec![low_imp]);
    let _count = apply_memory_decay(&store).unwrap();

    let updated = store.get("low-001").unwrap();
    assert_eq!(updated.memory_tier, MemoryTier::Working);
}

#[test]
fn test_negative_feedback_moves_to_archive() {
    let mut negative = make_entry("neg-001", EntryType::Learning, MemoryTier::Working);
    negative.helpful_count = 0;
    negative.harmful_count = 2;

    let store = make_store(vec![negative]);
    let count = apply_memory_decay(&store).unwrap();

    assert_eq!(count, 1);

    let updated = store.get("neg-001").unwrap();
    assert_eq!(updated.memory_tier, MemoryTier::Archive);
}

#[test]
fn test_negative_feedback_from_cold_to_archive() {
    let mut negative = make_entry("neg-001", EntryType::Learning, MemoryTier::Cold);
    negative.helpful_count = 1;
    negative.harmful_count = 3;

    let store = make_store(vec![negative]);
    let count = apply_memory_decay(&store).unwrap();

    assert_eq!(count, 1);

    let updated = store.get("neg-001").unwrap();
    assert_eq!(updated.memory_tier, MemoryTier::Archive);
}

#[test]
fn test_non_expired_in_context_entries_are_skipped_by_decay() {
    let mut pinned = make_entry("pin-001", EntryType::Observation, MemoryTier::InContext);
    pinned.helpful_count = 0;
    pinned.harmful_count = 5;
    pinned.valid_until = Some(Utc::now() + Duration::seconds(1));

    let store = make_store(vec![pinned]);
    let count = apply_memory_decay(&store).unwrap();

    assert_eq!(count, 0);

    let updated = store.get("pin-001").unwrap();
    assert_eq!(updated.memory_tier, MemoryTier::InContext);
}

#[test]
fn test_expired_in_context_entries_demote_to_archive() {
    let mut working = make_entry("expired-working", EntryType::Learning, MemoryTier::Working);
    working.valid_until = Some(Utc::now() - Duration::seconds(1));

    let mut pinned = make_entry("expired-pinned", EntryType::Learning, MemoryTier::InContext);
    pinned.valid_until = Some(Utc::now() - Duration::seconds(1));

    let store = make_store(vec![working, pinned]);
    assert_eq!(apply_memory_decay(&store).unwrap(), 2);
    assert_eq!(
        store.get("expired-working").unwrap().memory_tier,
        MemoryTier::Archive
    );
    assert_eq!(
        store.get("expired-pinned").unwrap().memory_tier,
        MemoryTier::Archive,
        "expiry must override an old in-context pin"
    );
}

#[test]
fn test_low_stability_demotes_to_cold() {
    let mut low_stab = make_entry("stab-001", EntryType::Learning, MemoryTier::Working);
    low_stab.stability = 0.2;
    low_stab.importance = 0.5;

    let store = make_store(vec![low_stab]);
    let count = apply_memory_decay(&store).unwrap();

    assert!(count >= 1);

    let updated = store.get("stab-001").unwrap();
    assert_eq!(updated.memory_tier, MemoryTier::Cold);
}

#[test]
fn test_curated_high_importance_survives_stability_decay() {
    let mut curated = make_entry("curated-importance", EntryType::Learning, MemoryTier::Working);
    curated.importance = 0.95;
    curated.stability = 0.2;

    let store = make_store(vec![curated]);

    apply_memory_decay(&store).unwrap();

    assert_eq!(
        store.get("curated-importance").unwrap().memory_tier,
        MemoryTier::Working,
        "curated entries must not fall below working through stability decay"
    );
}

#[test]
fn test_curated_helpful_entry_survives_stability_decay() {
    let mut curated = make_entry("curated-helpful", EntryType::Learning, MemoryTier::Working);
    curated.helpful_count = 1;
    curated.stability = 0.1;

    let store = make_store(vec![curated]);

    apply_memory_decay(&store).unwrap();

    assert_eq!(
        store.get("curated-helpful").unwrap().memory_tier,
        MemoryTier::Working,
        "helpful entries must not fall below working through stability decay"
    );
}

#[test]
fn test_expired_curated_entry_still_archives() {
    let mut curated = make_entry("expired-curated", EntryType::Learning, MemoryTier::Working);
    curated.importance = 0.95;
    curated.valid_until = Some(Utc::now() - Duration::seconds(1));

    let store = make_store(vec![curated]);

    apply_memory_decay(&store).unwrap();

    assert_eq!(
        store.get("expired-curated").unwrap().memory_tier,
        MemoryTier::Archive,
        "expiry must override curated stability protection"
    );
}

#[test]
fn test_negative_curated_entry_still_archives() {
    let mut curated = make_entry("negative-curated", EntryType::Learning, MemoryTier::Working);
    curated.importance = 0.95;
    curated.harmful_count = 1;

    let store = make_store(vec![curated]);

    apply_memory_decay(&store).unwrap();

    assert_eq!(
        store.get("negative-curated").unwrap().memory_tier,
        MemoryTier::Archive,
        "negative feedback must override curated stability protection"
    );
}

#[test]
fn test_very_low_stability_demotes_cold_to_archive() {
    let mut very_low_stab = make_entry("stab-001", EntryType::Learning, MemoryTier::Cold);
    very_low_stab.stability = 0.1;

    let store = make_store(vec![very_low_stab]);
    let count = apply_memory_decay(&store).unwrap();

    assert!(count >= 1);

    let updated = store.get("stab-001").unwrap();
    assert_eq!(updated.memory_tier, MemoryTier::Archive);
}

#[test]
fn test_access_promotes_archive_directly_to_working() {
    let mut archived = make_entry("accessed-archive", EntryType::Learning, MemoryTier::Archive);

    archived.promote_tier();

    assert_eq!(archived.memory_tier, MemoryTier::Working);
}

#[test]
fn test_normal_entry_no_immediate_tier_change() {
    let normal = make_entry("norm-001", EntryType::Learning, MemoryTier::Working);

    let store = make_store(vec![normal]);
    let _count = apply_memory_decay(&store).unwrap();

    let updated = store.get("norm-001").unwrap();
    assert_eq!(updated.memory_tier, MemoryTier::Working);
}

#[test]
fn test_multiple_entries_tiering() {
    let mut obs = make_entry("obs-001", EntryType::Observation, MemoryTier::Working);
    obs.helpful_count = 0;

    let mut negative = make_entry("neg-001", EntryType::Learning, MemoryTier::Working);
    negative.harmful_count = 1;

    let normal = make_entry("norm-001", EntryType::Learning, MemoryTier::Working);

    let store = make_store(vec![obs, negative, normal]);
    let count = apply_memory_decay(&store).unwrap();

    assert!(count >= 2);

    assert_eq!(store.get("obs-001").unwrap().memory_tier, MemoryTier::Cold);
    assert_eq!(
        store.get("neg-001").unwrap().memory_tier,
        MemoryTier::Archive
    );
    assert_eq!(
        store.get("norm-001").unwrap().memory_tier,
        MemoryTier::Working
    );
}

#[test]
fn test_already_archived_not_double_processed() {
    let mut archived = make_entry("arch-001", EntryType::Learning, MemoryTier::Archive);
    archived.harmful_count = 5;

    let store = make_store(vec![archived]);
    let count = apply_memory_decay(&store).unwrap();

    assert_eq!(count, 0);

    let updated = store.get("arch-001").unwrap();
    assert_eq!(updated.memory_tier, MemoryTier::Archive);
}

#[test]
fn test_decay_does_not_promote_archived_entry_from_historical_access() {
    let mut archived = make_entry(
        "historically-accessed-archive",
        EntryType::Learning,
        MemoryTier::Archive,
    );
    archived.last_accessed = Some(Utc::now() - Duration::days(10));

    let store = make_store(vec![archived]);
    let count = apply_memory_decay(&store).unwrap();

    assert_eq!(count, 0, "decay must not rewrite an already archived entry");
    assert_eq!(
        store
            .get("historically-accessed-archive")
            .unwrap()
            .memory_tier,
        MemoryTier::Archive,
        "historical access does not prove access after archival"
    );
}

#[test]
fn test_boundary_importance_value() {
    let mut boundary = make_entry("bound-001", EntryType::Learning, MemoryTier::Working);
    boundary.importance = 0.3;
    boundary.helpful_count = 0;

    let store = make_store(vec![boundary]);
    let _count = apply_memory_decay(&store).unwrap();

    let updated = store.get("bound-001").unwrap();
    assert_eq!(updated.memory_tier, MemoryTier::Working);
}

#[test]
fn test_boundary_stability_value() {
    let mut boundary = make_entry("bound-001", EntryType::Learning, MemoryTier::Working);
    boundary.stability = 0.3;

    let store = make_store(vec![boundary]);
    let _count = apply_memory_decay(&store).unwrap();

    let updated = store.get("bound-001").unwrap();
    assert_eq!(updated.memory_tier, MemoryTier::Working);
}

#[test]
fn test_observation_in_cold_stays_cold() {
    let mut obs_cold = make_entry("obs-001", EntryType::Observation, MemoryTier::Cold);
    obs_cold.helpful_count = 0;
    obs_cold.stability = 0.5;

    let store = make_store(vec![obs_cold]);
    let _count = apply_memory_decay(&store).unwrap();

    let updated = store.get("obs-001").unwrap();
    assert_eq!(updated.memory_tier, MemoryTier::Cold);
}

#[test]
fn test_code_index_result_tracks_deletions() {
    let result = CodeIndexResult {
        files_deleted: 5,
        files_indexed: 10,
        ..Default::default()
    };
    assert_eq!(result.files_deleted, 5);
    assert_eq!(result.files_indexed, 10);
}

#[test]
fn test_maintenance_cycle_runs_pruning_and_checkpoint() {
    use crate::daemon::maintenance::run_once;
    use tempfile::TempDir;

    let temp = TempDir::new().unwrap();
    let cas_root = temp.path().to_path_buf();

    // Initialize the stores so tables exist
    let _store = crate::store::open_store(&cas_root).unwrap();
    let _event_store = crate::store::open_event_store(&cas_root).unwrap();
    let _agent_store = crate::store::open_agent_store(&cas_root).unwrap();

    let config = DaemonConfig {
        cas_root: cas_root.clone(),
        auto_prune: true,
        process_observations: false,
        consolidate_memories: false,
        apply_decay: false,
        index_bm25: false,
        update_entity_summaries: false,
        agent_purge_age_hours: 0,
        ..DaemonConfig::default()
    };

    let result = run_once(&config).expect("maintenance cycle should succeed");

    // With empty tables, pruning should complete without error and prune 0 rows
    assert_eq!(result.events_pruned, 0);
    assert_eq!(result.lease_history_pruned, 0);
    assert!(
        result.errors.is_empty(),
        "unexpected errors: {:?}",
        result.errors
    );
}

/// cas-9d8a: the maintenance cycle runs prompt-queue retention on the same
/// schedule as the dead-agent purge, with the default 7-day window, and a
/// project can disable it with factory.prompt_retention_days = 0.
#[test]
fn maintenance_cycle_prunes_aged_terminal_prompts_with_the_dead_agent_purge_cas_9d8a() {
    use crate::daemon::maintenance::run_once;
    use tempfile::TempDir;

    let temp = TempDir::new().unwrap();
    let cas_root = temp.path().to_path_buf();
    let _store = crate::store::open_store(&cas_root).unwrap();
    let _event_store = crate::store::open_event_store(&cas_root).unwrap();
    let _agent_store = crate::store::open_agent_store(&cas_root).unwrap();
    let queue = crate::store::open_prompt_queue_store(&cas_root).unwrap();
    let pending = queue.enqueue("supervisor", "worker", "pending").unwrap();
    let aged = queue.enqueue("supervisor", "worker", "aged").unwrap();
    let recent = queue.enqueue("supervisor", "worker", "recent").unwrap();
    let age = |id: i64, days: i64| {
        let conn = rusqlite::Connection::open(cas_root.join("cas.db")).unwrap();
        let at = (chrono::Utc::now() - chrono::Duration::days(days)).to_rfc3339();
        conn.execute(
            "UPDATE prompt_queue SET processed_at = ?1 WHERE id = ?2",
            rusqlite::params![at, id],
        )
        .unwrap();
    };
    age(aged, 8);
    age(recent, 6);

    let config = DaemonConfig {
        cas_root: cas_root.clone(),
        auto_prune: false,
        process_observations: false,
        consolidate_memories: false,
        apply_decay: false,
        index_bm25: false,
        update_entity_summaries: false,
        agent_purge_age_hours: 24,
        ..DaemonConfig::default()
    };
    let result = run_once(&config).expect("maintenance cycle");
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(result.prompts_pruned, 1);
    assert!(queue.message_delivery_report(aged).unwrap().is_none());
    assert!(queue.message_delivery_report(recent).unwrap().is_some());
    assert_eq!(queue.pending_count().unwrap(), 1);
    assert!(queue.message_delivery_report(pending).unwrap().is_some());

    // Disabled by configuration: nothing more is pruned.
    std::fs::write(cas_root.join("config.toml"), "[factory]\nprompt_retention_days = 0\n").unwrap();
    age(recent, 30);
    let result = run_once(&config).expect("maintenance cycle");
    assert_eq!(result.prompts_pruned, 0);
    assert!(queue.message_delivery_report(recent).unwrap().is_some());
}

/// cas-e193: the maintenance cycle prunes aged telemetry events without the
/// auto_prune opt-in (the embedded daemon hard-codes auto_prune=false), keeps
/// lifecycle events at any age, and factory.event_telemetry_retention_days = 0
/// disables it.
#[test]
fn maintenance_cycle_prunes_aged_telemetry_events_without_auto_prune_cas_e193() {
    use crate::daemon::maintenance::run_once;
    use cas_types::{Event, EventEntityType, EventType};
    use tempfile::TempDir;

    let temp = TempDir::new().unwrap();
    let cas_root = temp.path().to_path_buf();
    let _store = crate::store::open_store(&cas_root).unwrap();
    let _agent_store = crate::store::open_agent_store(&cas_root).unwrap();
    let events = crate::store::open_event_store(&cas_root).unwrap();
    let record = |event_type: EventType, days_old: i64, entity: &str| {
        let mut event = Event::new(event_type, EventEntityType::Agent, entity, entity);
        event.created_at = Utc::now() - Duration::days(days_old);
        events.record(&event).unwrap();
    };
    record(EventType::SupervisorInjected, 15, "aged-injection");
    record(EventType::WorkerFileEdited, 15, "aged-edit");
    record(EventType::SupervisorInjected, 13, "recent-injection");
    record(EventType::WorkerGitCommit, 200, "aged-commit");
    record(EventType::TaskCompleted, 200, "aged-task");

    let config = DaemonConfig {
        cas_root: cas_root.clone(),
        auto_prune: false,
        process_observations: false,
        consolidate_memories: false,
        apply_decay: false,
        index_bm25: false,
        update_entity_summaries: false,
        agent_purge_age_hours: 24,
        ..DaemonConfig::default()
    };
    let result = run_once(&config).expect("maintenance cycle");
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(result.telemetry_events_pruned, 2);
    assert_eq!(result.events_pruned, 0, "auto_prune archiving stays off");
    let mut kept: Vec<String> = events
        .list_recent(10)
        .unwrap()
        .into_iter()
        .map(|event| event.entity_id)
        .collect();
    kept.sort();
    assert_eq!(kept, ["aged-commit", "aged-task", "recent-injection"]);

    // Disabled by configuration: nothing more is pruned.
    std::fs::write(
        cas_root.join("config.toml"),
        "[factory]\nevent_telemetry_retention_days = 0\n",
    )
    .unwrap();
    record(EventType::SupervisorInjected, 90, "ancient-injection");
    let result = run_once(&config).expect("maintenance cycle");
    assert_eq!(result.telemetry_events_pruned, 0);
    assert_eq!(events.list_recent(10).unwrap().len(), 4);
}

/// cas-f207: one retention run trims aged prompt transcripts, deletes aged
/// terminal prompt-queue rows and finished supervisor-queue rows, never in a
/// transaction above the batch bound, and each window's 0 disables it.
#[test]
fn prompt_table_retention_trims_and_prunes_in_bounded_batches_cas_f207() {
    use cas_store::retention::RETENTION_MAX_BATCH;
    use cas_store::{NotificationPriority, NotifyIdempotentResult};
    use cas_types::{Message, Prompt};
    use tempfile::TempDir;

    let temp = TempDir::new().unwrap();
    let cas_root = temp.path().to_path_buf();
    let _store = crate::store::open_store(&cas_root).unwrap();
    let prompts = crate::store::open_prompt_store(&cas_root).unwrap();
    let queue = crate::store::open_prompt_queue_store(&cas_root).unwrap();
    let supervisor = crate::store::open_supervisor_queue_store(&cas_root).unwrap();
    let db = rusqlite::Connection::open(cas_root.join("cas.db")).unwrap();
    let days_ago = |days: i64| (Utc::now() - Duration::days(days)).to_rfc3339();

    let messages = vec![Message::user("transcript".to_string())];
    for (id, days) in [("aged", 20), ("fresh", 1)] {
        let mut prompt = Prompt::new(id.into(), format!("s-{id}"), "agent".into(), id.into());
        prompt.timestamp = Utc::now() - Duration::days(days);
        prompts.add(&prompt).unwrap();
        prompts.update_blame_fields(id, &messages, None, None).unwrap();
    }
    let aged_message = queue.enqueue("supervisor", "worker", "old").unwrap();
    let recent_message = queue.enqueue("supervisor", "worker", "new").unwrap();
    db.execute(
        "UPDATE prompt_queue SET processed_at = ?1 WHERE id = ?2",
        rusqlite::params![days_ago(10), aged_message],
    )
    .unwrap();
    db.execute(
        "UPDATE prompt_queue SET processed_at = ?1 WHERE id = ?2",
        rusqlite::params![days_ago(1), recent_message],
    )
    .unwrap();
    let notify = |key: &str| match supervisor
        .notify_idempotent("sup", "task_lifecycle", "{}", NotificationPriority::Normal, key)
        .unwrap()
    {
        NotifyIdempotentResult::Created(id) => id,
        other => panic!("{other:?}"),
    };
    let delivered = notify("cas-a:open:closed:s:task_closed:1");
    let undelivered = notify("cas-b:open:closed:s:task_closed:1");
    supervisor.mark_prompt_delivered(delivered).unwrap();
    db.execute(
        "UPDATE supervisor_queue SET created_at = ?1",
        rusqlite::params![days_ago(20)],
    )
    .unwrap();

    let report = crate::daemon::run_prompt_table_retention(&cas_root).expect("retention run");
    assert_eq!(report.transcripts.affected, 1, "{report:?}");
    assert_eq!(report.prompt_queue.affected, 1, "{report:?}");
    assert_eq!(report.supervisor_queue.affected, 1, "{report:?}");
    for table in [report.transcripts, report.prompt_queue, report.supervisor_queue] {
        assert!(table.complete, "{report:?}");
        assert!(table.largest_batch <= RETENTION_MAX_BATCH, "{report:?}");
    }
    assert!(prompts.get("aged").unwrap().unwrap().messages.is_empty());
    assert_eq!(prompts.get("fresh").unwrap().unwrap().messages.len(), 1);
    assert!(queue.message_delivery_report(aged_message).unwrap().is_none());
    assert!(queue.message_delivery_report(recent_message).unwrap().is_some());
    assert!(supervisor.get(delivered).unwrap().is_none());
    assert!(supervisor.get(undelivered).unwrap().is_some());

    // Each window's 0 disables its sweep.
    std::fs::write(
        cas_root.join("config.toml"),
        "[factory]\nprompt_retention_days = 0\nprompt_transcript_retention_days = 0\nsupervisor_queue_retention_days = 0\n",
    )
    .unwrap();
    prompts.update_blame_fields("aged", &messages, None, None).unwrap();
    db.execute(
        "UPDATE prompt_queue SET processed_at = ?1 WHERE id = ?2",
        rusqlite::params![days_ago(30), recent_message],
    )
    .unwrap();
    supervisor.mark_prompt_delivered(undelivered).unwrap();
    let disabled = crate::daemon::run_prompt_table_retention(&cas_root).expect("retention run");
    assert_eq!(disabled, Default::default());
    assert_eq!(prompts.get("aged").unwrap().unwrap().messages.len(), 1);
}

/// cas-3ade: session ends grew without bound (prowl gabber 41 MB, a supervisor
/// end is up to 4.5 MB). Retention removes superseded aged ends and keeps every
/// end a successor, a live claimer or a recovery check still reads.
#[test]
fn retention_prunes_superseded_session_ends_and_keeps_live_succession_cas_3ade() {
    use tempfile::TempDir;

    let temp = TempDir::new().unwrap();
    let cas_root = temp.path().to_path_buf();
    let _store = crate::store::open_store(&cas_root).unwrap();
    let _agents = crate::store::open_agent_store(&cas_root).unwrap();
    let db = rusqlite::Connection::open(cas_root.join("cas.db")).unwrap();
    let days_ago = |days: i64| (Utc::now() - Duration::days(days)).to_rfc3339();
    let live_epoch = days_ago(40);
    for (id, epoch) in [("live-successor", &live_epoch), ("still-registered", &live_epoch)] {
        db.execute(
            "INSERT INTO agents (id, name, role, status, registered_at, last_heartbeat)
             VALUES (?1, ?1, 'supervisor', 'active', ?2, ?2)",
            rusqlite::params![id, epoch],
        )
        .unwrap();
    }
    // (id, agent, role, machine, name, ended days ago, queued, claimed_by)
    let ends: [(&str, &str, &str, &str, &str, i64, bool, Option<&str>); 9] = [
        ("superseded", "s1", "supervisor", "m", "sup", 30, true, Some("gone")),
        ("chain-head", "s2", "supervisor", "m", "sup", 20, true, Some("gone")),
        ("unpublished", "s3", "supervisor", "m", "sup", 25, false, None),
        ("live-claim", "s4", "supervisor", "m", "sup", 28, true, Some("live-successor")),
        ("old-worker", "w1", "worker", "m", "swift-fox-1", 30, true, None),
        ("newest-worker", "w2", "worker", "m", "swift-fox-1", 20, true, None),
        ("registered", "still-registered", "worker", "m", "kind-owl-2", 30, true, None),
        ("fresh", "w3", "worker", "m", "kind-owl-3", 1, true, None),
        ("superseded-standard", "x1", "standard", "m", "x", 30, true, None),
    ];
    for (id, agent, role, machine, name, days, queued, claimed_by) in ends {
        db.execute(
            "INSERT INTO agent_session_ends
               (id, agent_id, registered_at, machine_id, role, reason, payload, ended_at,
                claimed_by, claimed_epoch, queued_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'exit', json_object('name', ?6), ?7, ?8, ?9, ?10)",
            rusqlite::params![
                id, agent, live_epoch, machine, role, name, days_ago(days), claimed_by,
                claimed_by.map(|_| live_epoch.clone()), queued.then(|| days_ago(days)),
            ],
        )
        .unwrap();
    }
    db.execute(
        "INSERT INTO agent_session_ends
           (id, agent_id, registered_at, machine_id, role, reason, payload, ended_at)
         VALUES ('newest-standard', 'x2', ?1, 'm', 'standard', 'exit', json_object('name', 'x'), ?2)",
        rusqlite::params![live_epoch, days_ago(20)],
    )
    .unwrap();

    crate::daemon::run_prompt_table_retention(&cas_root).expect("retention run");

    let mut kept: Vec<String> = db
        .prepare("SELECT id FROM agent_session_ends ORDER BY id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    kept.sort();
    assert_eq!(
        kept,
        ["chain-head", "fresh", "live-claim", "newest-standard", "newest-worker", "registered", "unpublished"]
    );
}

/// cas-3ade: the local operator-turn outbox has no production relay, so every
/// row stayed pending and kept its prompt from retention (soundwave cassy
/// 14,102 rows, none retained). Retention removes aged turns whose prompt was
/// processed and whose cloud lane is settled; pending ones stay.
#[test]
fn retention_prunes_settled_operator_turns_and_keeps_pending_ones_cas_3ade() {
    use cas_store::{OperatorTurn, OperatorTurnMetadata, QueueOrigin};
    use tempfile::TempDir;

    let temp = TempDir::new().unwrap();
    let cas_root = temp.path().to_path_buf();
    let _store = crate::store::open_store(&cas_root).unwrap();
    let queue = crate::store::open_prompt_queue_store(&cas_root).unwrap();
    let db = rusqlite::Connection::open(cas_root.join("cas.db")).unwrap();
    let days_ago = |days: i64| (Utc::now() - Duration::days(days)).to_rfc3339();
    static DAEMON: QueueOrigin = QueueOrigin::Daemon;
    let record = |prompt: &str| {
        queue
            .record_operator_turn(&OperatorTurn {
                source: "supervisor",
                target: "operator",
                prompt,
                factory_session: Some("session"),
                metadata: OperatorTurnMetadata { origin: Some(&DAEMON), ..Default::default() },
            })
            .unwrap()
            .id()
    };
    let settled = record("settled");
    let unread = record("unread");
    let recent = record("recent");
    let cloud_pending = record("cloud pending");
    // Snapshots are immutable; age them with the guard lifted, then restore it.
    db.execute_batch("DROP TRIGGER operator_delivery_immutable").unwrap();
    for (id, days, processed) in
        [(settled, 30, true), (unread, 30, false), (recent, 1, true), (cloud_pending, 30, true)]
    {
        db.execute(
            "UPDATE operator_delivery_outbox SET created_at = ?1 WHERE prompt_id = ?2",
            rusqlite::params![days_ago(days), id],
        )
        .unwrap();
        db.execute(
            "UPDATE prompt_queue SET created_at = ?1, processed_at = ?2 WHERE id = ?3",
            rusqlite::params![days_ago(days), processed.then(|| days_ago(days)), id],
        )
        .unwrap();
    }
    for statement in cas_store::OPERATOR_DELIVERY_SCHEMA_STATEMENTS {
        db.execute_batch(statement).unwrap();
    }
    db.execute(
        "INSERT INTO operator_cloud_outbox
           (event_id, account_id, machine_id, hub_id, project_id, session_id, created_at)
         SELECT event_id, 'a', 'm', 'h', 'p', 's', created_at
         FROM operator_delivery_outbox WHERE prompt_id = ?1",
        [cloud_pending],
    )
    .unwrap();

    crate::daemon::run_prompt_table_retention(&cas_root).expect("retention run");

    let kept: Vec<i64> = db
        .prepare("SELECT prompt_id FROM operator_delivery_outbox ORDER BY prompt_id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(kept, [unread, recent, cloud_pending]);
    assert!(
        queue.message_delivery_report(settled).unwrap().is_none(),
        "the settled turn's prompt is released to prompt retention in the same run"
    );
}

#[test]
fn daemon_index_cycle_repairs_the_legacy_tantivy_root_before_draining_pending_entries() {
    use crate::daemon::indexing::run_indexing_cycle;
    use crate::hybrid_search::{DocType, SearchIndex, SearchOptions};
    use tempfile::TempDir;

    let temp = TempDir::new().expect("tempdir");
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).expect("create .cas");
    let store = crate::store::open_store(&cas_root).expect("store");
    let entry = Entry::new(
        "daemon-repair-entry".to_string(),
        "daemonrepairquasar legacy root".to_string(),
    );
    store.add(&entry).expect("add entry");
    {
        let legacy = SearchIndex::open(&cas_root.join("index")).expect("legacy index");
        legacy.index_entry(&entry).expect("legacy write");
    }
    store
        .mark_indexed(&entry.id)
        .expect("incorrect indexed flag");

    let result = run_indexing_cycle(&DaemonConfig {
        cas_root: cas_root.clone(),
        ..DaemonConfig::default()
    })
    .expect("daemon index cycle");
    assert_eq!(result.indexed, 1);
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(!cas_root.join("index/meta.json").exists());

    let canonical = SearchIndex::open(&crate::hybrid_search::tantivy_index_dir(&cas_root))
        .expect("canonical index");
    let hits = canonical
        .search(
            &SearchOptions {
                query: "daemonrepairquasar".to_string(),
                doc_types: vec![DocType::Entry],
                ..Default::default()
            },
            &store.list().expect("entries"),
        )
        .expect("canonical search");
    assert_eq!(
        hits.first().map(|hit| hit.id.as_str()),
        Some(entry.id.as_str())
    );
}

#[test]
fn test_maintenance_archives_old_events() {
    use crate::store::{init_cas_dir, open_event_store};
    use cas_types::{Event, EventEntityType, EventType};
    use std::io::Read;
    use tempfile::TempDir;

    let temp = TempDir::new().unwrap();
    let cas_root = init_cas_dir(temp.path()).unwrap();
    let event_store = open_event_store(&cas_root).unwrap();
    let old = Utc::now() - Duration::days(31);

    let mut event = Event::new(
        EventType::TaskStarted,
        EventEntityType::Task,
        "cas-62a6",
        "old event",
    );
    event.created_at = old;
    event_store.record(&event).unwrap();

    let config = DaemonConfig {
        cas_root: cas_root.clone(),
        auto_prune: true,
        process_observations: false,
        consolidate_memories: false,
        apply_decay: false,
        index_bm25: false,
        update_entity_summaries: false,
        agent_purge_age_hours: 0,
        ..DaemonConfig::default()
    };

    let result = run_once(&config).expect("maintenance cycle should succeed");
    assert_eq!(result.events_pruned, 1);
    assert!(event_store.list_recent(10).unwrap().is_empty());

    let archive_dir = cas_root.join("archive");
    let archive_names: Vec<String> = std::fs::read_dir(archive_dir)
        .map(|entries| {
            entries
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    assert!(archive_names.iter().any(|name| name.starts_with("events-")));

    let listed =
        crate::store::list_archived_traces(&cas_root, old - Duration::seconds(1), Utc::now())
            .unwrap();
    assert_eq!(listed.len(), 1);
    assert!(listed.iter().all(|trace| trace.archive_path.exists()));
    let sample =
        crate::store::sample_archived_traces(&cas_root, old - Duration::seconds(1), Utc::now(), 1)
            .unwrap();
    assert_eq!(sample.len(), 1);

    let read_archive = |prefix: &str| {
        let name = archive_names
            .iter()
            .find(|name| name.starts_with(prefix))
            .unwrap();
        let file = std::fs::File::open(cas_root.join("archive").join(name)).unwrap();
        let mut decoded = String::new();
        zstd::stream::read::Decoder::new(file)
            .unwrap()
            .read_to_string(&mut decoded)
            .unwrap();
        serde_json::from_str::<serde_json::Value>(decoded.trim()).unwrap()
    };
    let event_archive = read_archive("events-");
    assert_eq!(event_archive["summary"], "old event");
}

#[test]
fn test_maintenance_enforces_trace_archive_size_cap() {
    use crate::store::{init_cas_dir, open_event_store};
    use cas_types::{Event, EventEntityType, EventType};
    use tempfile::TempDir;

    let temp = TempDir::new().unwrap();
    let cas_root = init_cas_dir(temp.path()).unwrap();
    let event_store = open_event_store(&cas_root).unwrap();
    let mut event = Event::new(
        EventType::TaskStarted,
        EventEntityType::Task,
        "cas-2b42",
        "size-capped event",
    );
    event.created_at = Utc::now() - Duration::days(31);
    event_store.record(&event).unwrap();

    let result = run_once(&DaemonConfig {
        cas_root: cas_root.clone(),
        auto_prune: true,
        archive_max_bytes: 1,
        process_observations: false,
        consolidate_memories: false,
        apply_decay: false,
        index_bm25: false,
        update_entity_summaries: false,
        agent_purge_age_hours: 0,
        ..DaemonConfig::default()
    })
    .expect("maintenance cycle should succeed");

    assert_eq!(result.events_pruned, 1);
    assert_eq!(result.trace_archives_evicted, 1);
    assert_eq!(
        crate::store::trace_archive_stats(&cas_root).unwrap().bytes,
        0
    );
    assert!(event_store.list_recent(10).unwrap().is_empty());
}

// ===== cas-499c: symbol index revival =====

/// `repository` used to be the file's parent-directory name, so `a/src/lib.rs` and
/// `b/src/lib.rs` collapsed onto repository = "src" and fought over `UNIQUE(repository, path)`.
#[test]
fn resolve_repository_uses_git_work_tree_root() {
    use crate::daemon::indexing::resolve_repository;

    let temp = tempfile::TempDir::new().expect("temp dir");
    let repo = temp.path().join("my-project");
    let nested = repo.join("crates/cas-code/src/parser");
    std::fs::create_dir_all(&nested).expect("nested dirs");
    std::fs::create_dir_all(repo.join(".git")).expect(".git dir");
    let file = nested.join("mod.rs");
    std::fs::write(&file, "pub fn parse() {}").expect("write file");

    let (root, name) = resolve_repository(&file);
    assert_eq!(root.as_deref(), Some(repo.as_path()));
    assert_eq!(
        name, "my-project",
        "must be the work-tree root, not `parser`"
    );
}

/// A linked worktree / submodule has `.git` as a *file*, so the walk must test existence.
#[test]
fn resolve_repository_handles_git_file_worktrees() {
    use crate::daemon::indexing::resolve_repository;

    let temp = tempfile::TempDir::new().expect("temp dir");
    let repo = temp.path().join("worktree-checkout");
    std::fs::create_dir_all(repo.join("src")).expect("src dir");
    std::fs::write(repo.join(".git"), "gitdir: /elsewhere/.git/worktrees/x").expect(".git file");
    let file = repo.join("src/lib.rs");
    std::fs::write(&file, "pub fn hello() {}").expect("write file");

    let (root, name) = resolve_repository(&file);
    assert_eq!(root.as_deref(), Some(repo.as_path()));
    assert_eq!(name, "worktree-checkout");
}

/// Outside any git tree there is nothing better than the old behaviour, so keep it.
#[test]
fn resolve_repository_falls_back_to_parent_dir_outside_git() {
    use crate::daemon::indexing::resolve_repository;

    let temp = tempfile::TempDir::new().expect("temp dir");
    let dir = temp.path().join("loose-files");
    std::fs::create_dir_all(&dir).expect("dir");
    let file = dir.join("thing.rs");
    std::fs::write(&file, "pub fn thing() {}").expect("write file");

    let (root, name) = resolve_repository(&file);
    assert!(root.is_none());
    assert_eq!(name, "loose-files");
}

/// The whole point of M2: indexing a file must leave behind searchable symbols AND the
/// `<cas_root>/index/code` BM25 index that `code_search` probes before answering.
#[test]
fn index_code_files_populates_symbols_and_code_search_index() {
    use crate::daemon::indexing::index_code_files;

    let temp = tempfile::TempDir::new().expect("temp dir");
    let repo = temp.path().join("demo-repo");
    std::fs::create_dir_all(repo.join("src")).expect("src dir");
    std::fs::create_dir_all(repo.join(".git")).expect(".git dir");
    let cas_root = repo.join(".cas");
    std::fs::create_dir_all(&cas_root).expect("cas root");

    let file = repo.join("src/lib.rs");
    std::fs::write(
        &file,
        "/// Adds two numbers.\npub fn quicksilver_add(a: i64, b: i64) -> i64 { a + b }\n",
    )
    .expect("write file");

    assert!(
        !crate::hybrid_search::code::code_search_available(&cas_root),
        "precondition: no code index yet"
    );

    let result = index_code_files(&[file], &cas_root).expect("indexing should succeed");
    assert!(
        result.errors.is_empty(),
        "unexpected errors: {:?}",
        result.errors
    );
    assert_eq!(result.files_indexed, 1);
    assert!(result.symbols_indexed > 0, "no symbols parsed");

    let store = crate::store::open_code_store(&cas_root).expect("code store");
    assert!(
        store.count_symbols().expect("count") > 0,
        "code_symbols stayed empty"
    );
    assert!(
        crate::hybrid_search::code::code_search_available(&cas_root),
        "`.cas/index/code` was never written, so code_search would still return the stub"
    );

    // And the index actually answers, rather than merely existing.
    let search = crate::hybrid_search::code::open_code_search(&cas_root).expect("open code search");
    let hits = search
        .search(&cas_search::CodeSearchOptions {
            query: "quicksilver_add".to_string(),
            limit: 5,
            ..Default::default()
        })
        .expect("search");
    assert!(
        !hits.is_empty(),
        "code search returned nothing for an indexed symbol"
    );
}

/// `commit_hash` was hardcoded `None` on every row; the git watermark now lands.
#[test]
fn index_code_files_records_head_commit_hash() {
    use crate::daemon::indexing::index_code_files;

    let temp = tempfile::TempDir::new().expect("temp dir");
    let repo = temp.path().join("git-repo");
    std::fs::create_dir_all(repo.join("src")).expect("src dir");

    let git = |args: &[&str]| {
        crate::bounded_process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .output()
    };
    if !git(&["init", "-q"])
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        eprintln!("git unavailable; skipping commit-hash assertion");
        return;
    }
    let _ = git(&["config", "user.email", "t@example.com"]);
    let _ = git(&["config", "user.name", "T"]);

    let file = repo.join("src/lib.rs");
    std::fs::write(&file, "pub fn tracked() {}\n").expect("write file");
    let _ = git(&["add", "-A"]);
    let _ = git(&["commit", "-qm", "seed"]);

    let head = String::from_utf8(git(&["rev-parse", "HEAD"]).expect("rev-parse").stdout)
        .expect("utf8")
        .trim()
        .to_string();
    assert_eq!(head.len(), 40, "expected a full sha, got {head:?}");

    let cas_root = repo.join(".cas");
    std::fs::create_dir_all(&cas_root).expect("cas root");
    index_code_files(&[file], &cas_root).expect("indexing should succeed");

    let store = crate::store::open_code_store(&cas_root).expect("code store");
    let files = store.list_files("git-repo", None).expect("list files");
    assert_eq!(files.len(), 1, "expected one indexed file: {files:?}");
    assert_eq!(files[0].commit_hash.as_deref(), Some(head.as_str()));
}

#[test]
fn full_tree_reconciliation_retires_files_deleted_while_daemon_was_stopped() {
    use crate::cloud::embeddings::{EmbeddingMeta, KnowledgeVectorCache, code_symbol_key};
    use crate::daemon::indexing::reconcile_code_tree;
    use cas_search::Bm25Index;
    use cas_store::SqliteCodeVectorStore;

    let temp = tempfile::TempDir::new().expect("temp dir");
    let repo = temp.path().join("reconcile-repo");
    std::fs::create_dir_all(repo.join("src")).expect("src dir");
    std::fs::create_dir_all(repo.join(".git")).expect("git marker");
    let cas_root = repo.join(".cas");
    std::fs::create_dir_all(&cas_root).expect("cas root");
    let old = repo.join("src/old.rs");
    std::fs::write(&old, "pub fn removed_symbol() {}\n").expect("old file");

    reconcile_code_tree(
        std::slice::from_ref(&old),
        std::slice::from_ref(&repo),
        &cas_root,
        false,
    )
    .expect("initial scan");
    let store = crate::store::open_code_store(&cas_root).expect("code store");
    let removed = store
        .search_symbols("%removed_symbol%", None, None, 10)
        .expect("removed symbol before delete")
        .pop()
        .expect("removed symbol was initially indexed");
    let vectors = SqliteCodeVectorStore::open(&cas_root).expect("vector state");
    let cache =
        KnowledgeVectorCache::open_code(&cas_root, EmbeddingMeta::new("test", "test-code", 2))
            .expect("code vector cache");
    cache
        .put(&code_symbol_key(&removed.id), &[1.0, 0.0])
        .expect("seed code vector");
    assert!(
        vectors
            .mark_vectorized(&removed.id, &removed.content_hash)
            .expect("mark vectorized")
    );
    let bm25 =
        Bm25Index::open(&crate::daemon::indexing::code_index_dir(&cas_root)).expect("code bm25");
    assert!(bm25.exists(&removed.id).expect("bm25 contains removed"));

    std::fs::remove_file(&old).expect("delete while stopped");
    let new = repo.join("src/new.rs");
    std::fs::write(&new, "pub fn surviving_symbol() {}\n").expect("new file");
    let result = reconcile_code_tree(
        std::slice::from_ref(&new),
        std::slice::from_ref(&repo),
        &cas_root,
        false,
    )
    .expect("restart reconciliation");

    assert_eq!(result.files_deleted, 1);
    let files = store.list_files("reconcile-repo", None).expect("files");
    assert_eq!(files.len(), 1);
    assert!(files[0].path.ends_with("src/new.rs"));
    assert!(
        store
            .search_symbols("%removed_symbol%", None, None, 10)
            .expect("symbols")
            .is_empty(),
        "deleted symbol survived SQLite reconciliation"
    );
    let reopened_bm25 = Bm25Index::open(&crate::daemon::indexing::code_index_dir(&cas_root))
        .expect("reopen code bm25 after retirement");
    assert!(
        !reopened_bm25.exists(&removed.id).expect("bm25 retirement"),
        "deleted symbol survived BM25 reconciliation"
    );
    assert_eq!(
        cache
            .get(&code_symbol_key(&removed.id))
            .expect("cached vector retirement"),
        None,
        "deleted symbol survived vector-cache reconciliation"
    );
    assert_eq!(vectors.stats().expect("vector stats").eligible, 1);
    let scan = vectors
        .index_state(&crate::daemon::indexing::code_scan_key(&repo))
        .expect("scan receipt")
        .expect("recorded scan receipt");
    assert_eq!(scan.eligible_files, 1);
    assert_eq!(scan.indexed_files, 1);
    assert_eq!(scan.failed_files, 0);
    assert_eq!(scan.last_error, None);
}

#[test]
fn full_tree_reconciliation_retires_repository_when_eligible_set_becomes_empty() {
    use crate::cloud::embeddings::{EmbeddingMeta, KnowledgeVectorCache, code_symbol_key};
    use crate::daemon::indexing::{reconcile_code_tree, run_code_index_cycle};
    use crate::daemon::{CodeWatcher, WatcherConfig};
    use cas_search::Bm25Index;
    use cas_store::SqliteCodeVectorStore;

    let temp = tempfile::TempDir::new().expect("temp dir");
    let repo = temp.path().join("empty-repo");
    std::fs::create_dir_all(repo.join("src")).expect("src dir");
    std::fs::create_dir_all(repo.join(".git")).expect("git marker");
    let cas_root = repo.join(".cas");
    std::fs::create_dir_all(&cas_root).expect("cas root");
    let old = repo.join("src/old.rs");
    std::fs::write(&old, "pub fn retired_with_last_file() {}\n").expect("old file");

    reconcile_code_tree(
        std::slice::from_ref(&old),
        std::slice::from_ref(&repo),
        &cas_root,
        false,
    )
    .expect("initial scan");
    let store = crate::store::open_code_store(&cas_root).expect("code store");
    let removed = store
        .search_symbols("%retired_with_last_file%", None, None, 10)
        .expect("removed symbol before delete")
        .pop()
        .expect("removed symbol was initially indexed");
    let vectors = SqliteCodeVectorStore::open(&cas_root).expect("vector state");
    let cache =
        KnowledgeVectorCache::open_code(&cas_root, EmbeddingMeta::new("test", "test-code", 2))
            .expect("code vector cache");
    cache
        .put(&code_symbol_key(&removed.id), &[1.0, 0.0])
        .expect("seed code vector");
    assert!(
        vectors
            .mark_vectorized(&removed.id, &removed.content_hash)
            .expect("mark vectorized")
    );

    std::fs::remove_file(&old).expect("delete last eligible file");
    let watcher = CodeWatcher::new(WatcherConfig {
        watch_paths: vec![repo.clone()],
        extensions: vec!["rs".to_string()],
        debounce_ms: 20,
        ignore_patterns: Vec::new(),
    });
    watcher.seed_initial(Vec::new());
    let result = run_code_index_cycle(&watcher, &cas_root).expect("empty startup reconciliation");

    assert_eq!(result.files_deleted, 1);
    assert!(
        store
            .list_files("empty-repo", None)
            .expect("files")
            .is_empty()
    );
    assert!(
        store
            .search_symbols("%retired_with_last_file%", None, None, 10)
            .expect("symbols")
            .is_empty(),
        "last symbol survived SQLite reconciliation"
    );
    let bm25 = Bm25Index::open(&crate::daemon::indexing::code_index_dir(&cas_root))
        .expect("reopen code bm25 after retirement");
    assert!(!bm25.exists(&removed.id).expect("bm25 retirement"));
    assert_eq!(
        cache
            .get(&code_symbol_key(&removed.id))
            .expect("cached vector retirement"),
        None
    );
    assert_eq!(vectors.stats().expect("vector stats").eligible, 0);
    let scan = vectors
        .index_state(&crate::daemon::indexing::code_scan_key(&repo))
        .expect("scan receipt")
        .expect("recorded scan receipt");
    assert_eq!(
        (scan.eligible_files, scan.indexed_files, scan.failed_files),
        (0, 0, 0)
    );
    assert_eq!(scan.last_error, None);
}

/// cas-25a9 P1-B: a legacy-repair failure must not disable background indexing.
///
/// Before the fix, `generate_bm25_index` returned as soon as
/// `repair_legacy_index` errored, so a legacy root that could never be retired
/// (malformed `.managed.json`, EPERM, a lock held by a pre-fix daemon)
/// permanently stopped ALL background memory indexing — and `doctor --fix` hit
/// the same error, leaving no self-heal short of hand-deleting
/// `.cas/index/meta.json`. Repair is best-effort per cycle; the cycle continues.
#[test]
fn a_failing_legacy_repair_still_indexes_pending_entries() {
    use crate::hybrid_search::SearchIndex;

    let temp = tempfile::tempdir().expect("tempdir");
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).expect("create .cas");
    let store = crate::store::open_store(&cas_root).expect("store");

    // One entry stranded in the legacy root, one ordinary pending entry that
    // has nothing to do with the legacy problem.
    let stranded = Entry::new(
        "legacy-stranded".to_string(),
        "legacyquasar stranded in the old root".to_string(),
    );
    store.add(&stranded).expect("add stranded");
    {
        let legacy = SearchIndex::open(&cas_root.join("index")).expect("legacy index");
        legacy.index_entry(&stranded).expect("index legacy");
    }
    store.mark_indexed(&stranded.id).expect("mark indexed");

    let healthy = Entry::new(
        "ordinary-pending".to_string(),
        "ordinarypending entry awaiting the canonical index".to_string(),
    );
    store.add(&healthy).expect("add healthy");

    // Poison retirement: `.managed.json` no longer parses, so repair fails
    // every single cycle, forever.
    std::fs::write(cas_root.join("index/.managed.json"), b"{ not json ]")
        .expect("poison managed list");

    let config = DaemonConfig {
        cas_root: cas_root.clone(),
        index_bm25: true,
        ..DaemonConfig::default()
    };
    let store: Arc<dyn Store> = store;
    let result =
        crate::daemon::indexing::generate_bm25_index(&store, &config).expect("cycle must not fail");

    assert!(
        result
            .errors
            .iter()
            .any(|(id, _)| id == "legacy-index-repair"),
        "the repair failure must be reported, not swallowed: {:?}",
        result.errors
    );
    assert!(
        result.indexed >= 1,
        "the cycle must still index pending entries despite the repair failure; \
         indexed {} errors {:?}",
        result.indexed,
        result.errors
    );
    assert!(
        store
            .list_pending_index(10)
            .expect("pending")
            .iter()
            .all(|entry| entry.id != healthy.id),
        "the unrelated pending entry must have reached the canonical index"
    );
}

/// cas-25a9 AC1 at the DAEMON call site: a held legacy lock must not wedge the
/// maintenance cycle.
///
/// This is the site that matters most — `run_maintenance` awaits the indexing
/// cycle inside the daemon's `select!`, so a block here stalls agent reaping,
/// lease reclaim and worktree cleanup for every session on the box. The
/// companion `doctor_fix_against_a_held_legacy_lock_warns_within_a_bounded_time`
/// covers the other call site.
#[test]
fn a_held_legacy_lock_does_not_wedge_the_daemon_cycle() {
    use crate::hybrid_search::SearchIndex;
    use std::time::{Duration, Instant};
    use tantivy::directory::Directory;

    let temp = tempfile::tempdir().expect("tempdir");
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).expect("create .cas");
    let store = crate::store::open_store(&cas_root).expect("store");

    let stranded = Entry::new(
        "daemon-locked-stranded".to_string(),
        "daemonlocked stranded in the legacy root".to_string(),
    );
    store.add(&stranded).expect("add stranded");
    {
        let legacy = SearchIndex::open(&cas_root.join("index")).expect("legacy index");
        legacy.index_entry(&stranded).expect("index legacy");
    }
    store.mark_indexed(&stranded.id).expect("mark indexed");

    // An unrelated entry that the cycle must still index while the legacy root
    // is unavailable.
    let healthy = Entry::new(
        "daemon-locked-healthy".to_string(),
        "daemonhealthy entry awaiting the canonical index".to_string(),
    );
    store.add(&healthy).expect("add healthy");

    // A pre-fix `cas serve` is holding the legacy root.
    let holder = tantivy::Index::open_in_dir(cas_root.join("index")).expect("open legacy root");
    let held = holder
        .directory()
        .acquire_lock(&tantivy::directory::META_LOCK)
        .expect("hold the meta lock");

    let config = DaemonConfig {
        cas_root: cas_root.clone(),
        index_bm25: true,
        ..DaemonConfig::default()
    };
    let store_arc: Arc<dyn Store> = store.clone();

    let started = Instant::now();
    let result = crate::daemon::indexing::generate_bm25_index(&store_arc, &config)
        .expect("the cycle must not fail");
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_secs(30),
        "a held legacy lock must not wedge the maintenance cycle; took {elapsed:?}"
    );
    assert!(
        result
            .errors
            .iter()
            .any(|(id, message)| id == "legacy-index-repair" && message.contains("skipped")),
        "the skipped repair must be recorded: {:?}",
        result.errors
    );
    assert!(
        result.indexed >= 1,
        "the cycle must keep indexing while the legacy root is busy; indexed {} errors {:?}",
        result.indexed,
        result.errors
    );
    assert!(
        store
            .list_pending_index(10)
            .expect("pending")
            .iter()
            .all(|entry| entry.id != healthy.id),
        "the unrelated entry must have reached the canonical index"
    );

    // Release before anything opens a tantivy reader: `IndexReader` acquires
    // META_LOCK itself, so touching the root while still holding it would
    // deadlock this test against itself.
    drop(held);
}

// ---------------------------------------------------------------------------
// cas-bd9df (GH #698): BOM-marked source files.
//
// The reporter's repo carried UTF-16 LE files with CRLF. `read_to_string`
// failed on them, they were counted as index failures, and `cas index code` —
// the remediation doctor itself printed — re-read the same bytes and failed
// identically, so the warning could never clear.
// ---------------------------------------------------------------------------

fn utf16_le_bytes(text: &str) -> Vec<u8> {
    let mut bytes = vec![0xFF, 0xFE];
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

#[test]
fn a_utf16_source_file_indexes_instead_of_failing_forever() {
    use crate::daemon::indexing::index_code_files;

    let temp = tempfile::TempDir::new().expect("temp dir");
    let repo = temp.path().join("bom-repo");
    std::fs::create_dir_all(repo.join("src")).expect("src dir");
    std::fs::create_dir_all(repo.join(".git")).expect(".git dir");
    let cas_root = repo.join(".cas");
    std::fs::create_dir_all(&cas_root).expect("cas root");

    // The reporter's exact shape: UTF-16 LE with CRLF line endings.
    let file = repo.join("src/admin.ts");
    std::fs::write(
        &file,
        utf16_le_bytes(
            "export function quicksilverAdmin(a: number): number {\r\n  return a + 1;\r\n}\r\n",
        ),
    )
    .expect("write utf-16 file");

    let result = index_code_files(&[file], &cas_root).expect("indexing should succeed");
    assert!(
        result.errors.is_empty(),
        "a UTF-16 file must not be an error: {:?}",
        result.errors
    );
    assert!(
        result.skipped.is_empty(),
        "a decodable UTF-16 file must be indexed, not skipped: {:?}",
        result.skipped
    );
    assert_eq!(result.files_indexed, 1);
    assert!(
        result.symbols_indexed > 0,
        "the decoded UTF-16 source must yield real symbols"
    );
}

#[test]
fn a_utf8_bom_file_indexes_without_the_bom_reaching_the_parser() {
    use crate::daemon::indexing::index_code_files;

    let temp = tempfile::TempDir::new().expect("temp dir");
    let repo = temp.path().join("bom8-repo");
    std::fs::create_dir_all(repo.join("src")).expect("src dir");
    std::fs::create_dir_all(repo.join(".git")).expect(".git dir");
    let cas_root = repo.join(".cas");
    std::fs::create_dir_all(&cas_root).expect("cas root");

    // The quiet half of GH #698: read_to_string ACCEPTED this (a BOM is valid
    // UTF-8), so the BOM reached the parser glued to the first token.
    let file = repo.join("src/lib.rs");
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice(b"pub fn quicksilver_bom(a: i64) -> i64 { a }\n");
    std::fs::write(&file, bytes).expect("write utf-8-bom file");

    let result = index_code_files(&[file], &cas_root).expect("indexing should succeed");
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(result.files_indexed, 1);

    let store = crate::store::open_code_store(&cas_root).expect("code store");
    let symbols = store
        .search_symbols("quicksilver_bom", None, None, 10)
        .unwrap_or_default();
    assert!(
        symbols.iter().any(|s| s.name == "quicksilver_bom"),
        "the first symbol must be findable by its real name, not with a BOM \
         attached: {:?}",
        symbols.iter().map(|s| s.name.clone()).collect::<Vec<_>>()
    );
}

#[test]
fn a_binary_file_is_skipped_with_a_reason_and_is_not_an_error() {
    use crate::daemon::indexing::index_code_files;

    let temp = tempfile::TempDir::new().expect("temp dir");
    let repo = temp.path().join("bin-repo");
    std::fs::create_dir_all(repo.join("src")).expect("src dir");
    std::fs::create_dir_all(repo.join(".git")).expect(".git dir");
    let cas_root = repo.join(".cas");
    std::fs::create_dir_all(&cas_root).expect("cas root");

    // A .rs path holding PNG bytes: eligible by extension, undecodable in fact.
    let file = repo.join("src/not-really.rs");
    std::fs::write(&file, [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0xFF]).expect("write");

    let result = index_code_files(&[file.clone()], &cas_root).expect("indexing should succeed");
    assert!(
        result.errors.is_empty(),
        "an undecodable file is a skip, not a failure — counting it as a failure \
         is what made the warning permanent: {:?}",
        result.errors
    );
    assert_eq!(result.files_indexed, 0);
    assert_eq!(result.skipped.len(), 1);
    assert_eq!(result.skipped[0].0, file);
    assert!(
        result.skipped[0].1.contains("not valid UTF-8"),
        "the skip must name its reason: {}",
        result.skipped[0].1
    );
}

#[test]
fn skipped_files_leave_the_eligible_denominator_so_coverage_can_reach_100_percent() {
    use crate::daemon::indexing::reconcile_code_tree;

    let temp = tempfile::TempDir::new().expect("temp dir");
    let repo = temp.path().join("cov-repo");
    std::fs::create_dir_all(repo.join("src")).expect("src dir");
    std::fs::create_dir_all(repo.join(".git")).expect(".git dir");
    let cas_root = repo.join(".cas");
    std::fs::create_dir_all(&cas_root).expect("cas root");

    let good = repo.join("src/good.rs");
    std::fs::write(&good, "pub fn quicksilver_good() -> i64 { 1 }\n").expect("write good");
    let binary = repo.join("src/binary.rs");
    std::fs::write(&binary, [0x89, b'P', b'N', b'G', 0xFF, 0x00]).expect("write binary");

    let result = reconcile_code_tree(
        &[good, binary.clone()],
        std::slice::from_ref(&repo),
        &cas_root,
        true,
    )
    .expect("reconcile should succeed");
    assert_eq!(result.skipped.len(), 1);

    let state = cas_store::SqliteCodeVectorStore::open(&cas_root).expect("state store");
    let repositories = [crate::daemon::indexing::code_scan_key(&repo)];
    let scan = repositories
        .iter()
        .find_map(|repository| state.index_state(repository).ok().flatten())
        .expect("a scan receipt must have been recorded");

    // The whole point of GH #698: the undecodable file leaves the denominator
    // rather than sitting in it as a failure no rerun can clear.
    assert_eq!(
        scan.failed_files, 0,
        "an undecodable file must not be counted as a failure"
    );
    assert_eq!(scan.eligible_files, scan.indexed_files, "coverage must reach 100% of eligible");
    assert_eq!(scan.skipped_files, 1);
    let detail = scan.skipped_detail.expect("the skip must be named");
    assert!(detail.contains("binary.rs"), "{detail}");
    assert!(detail.contains("not valid UTF-8"), "{detail}");
}

/// cas-8a03, the reported symptom end to end: doctor names orphaned rows,
/// never-queued symbols and failed rows, and tells the operator to run
/// `cas index code`. The tree is unchanged on disk, so the run indexes zero
/// files — and before the closing reconcile it changed nothing at all, leaving
/// the same three counters and the same instruction forever.
#[test]
fn a_no_op_reconcile_run_still_clears_orphaned_failed_and_never_queued_rows() {
    use crate::daemon::indexing::reconcile_code_tree;
    use cas_store::CodeStore;

    let temp = tempfile::TempDir::new().expect("temp dir");
    let repo = temp.path().join("queue-repo");
    std::fs::create_dir_all(repo.join("src")).expect("src dir");
    std::fs::create_dir_all(repo.join(".git")).expect(".git dir");
    let cas_root = repo.join(".cas");
    std::fs::create_dir_all(&cas_root).expect("cas root");
    let source = repo.join("src/lib.rs");
    std::fs::write(
        &source,
        "pub fn alpha() -> i64 { 1 }\npub fn beta() -> i64 { 2 }\npub fn gamma() -> i64 { 3 }\n",
    )
    .expect("write source");

    reconcile_code_tree(
        std::slice::from_ref(&source),
        std::slice::from_ref(&repo),
        &cas_root,
        false,
    )
    .expect("initial index");

    let code_store = crate::store::open_code_store(&cas_root).expect("code store");
    let vectors = cas_store::SqliteCodeVectorStore::open(&cas_root).expect("vector state");
    let mut symbols = code_store
        .search_symbols("%", None, None, 50)
        .expect("indexed symbols");
    symbols.sort_by(|a, b| a.name.cmp(&b.name));
    let named = |name: &str| {
        symbols
            .iter()
            .find(|symbol| symbol.name == name)
            .unwrap_or_else(|| panic!("{name} was not indexed"))
            .clone()
    };
    let (orphan, failure, unqueued) = (named("alpha"), named("beta"), named("gamma"));

    // Three ways the queue drifts from the symbol table, none of which the
    // incremental pass revisits: the file's bytes never change again.
    code_store
        .delete_symbol(&orphan.id)
        .expect("delete symbol out from under its queue row");
    assert!(
        vectors
            .mark_failed(&failure.id, &failure.content_hash, "provider request failed: 503")
            .expect("mark failed")
    );
    vectors
        .retire(&[unqueued.id.clone()])
        .expect("drop the queue row the indexer once wrote");

    let before = vectors.coverage().expect("coverage before");
    assert_eq!(before.orphaned, 1);
    assert_eq!(before.failed, 1);
    assert_eq!(before.unqueued, 1);

    let result = reconcile_code_tree(
        std::slice::from_ref(&source),
        std::slice::from_ref(&repo),
        &cas_root,
        false,
    )
    .expect("second run");

    assert_eq!(
        result.files_indexed, 0,
        "the tree is unchanged: this is the 'Indexed 0 file(s)' run from the report"
    );
    let reconcile = result
        .vector_reconcile
        .expect("every run must end with a reconcile receipt");
    assert_eq!(reconcile.orphaned_dropped, 1);
    assert_eq!(reconcile.failed_rearmed, 1);
    assert_eq!(reconcile.requeued, 1);
    assert_eq!(reconcile.failed_retained, 0);

    let after = vectors.coverage().expect("coverage after");
    assert_eq!(after.orphaned, 0, "doctor would still name orphaned rows");
    assert_eq!(after.failed, 0, "doctor would still name failed rows");
    assert_eq!(after.unqueued, 0, "doctor would still name never-queued symbols");
    assert!(
        result.errors.is_empty(),
        "reconcile must not manufacture errors: {:?}",
        result.errors
    );
}

/// cas-8a03: a BM25 writer lock held by a concurrent `cas serve` is contention,
/// not a permanent file failure — but the wait is bought once per run, not once
/// per retired file, so a run retiring hundreds of files cannot stall on it.
#[test]
fn writer_lock_budget_retries_contention_once_per_run_and_passes_other_errors_through() {
    use crate::daemon::indexing::WriterLockBudget;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    let attempts = AtomicUsize::new(0);
    let mut budget = WriterLockBudget::new(Duration::from_millis(300));
    let outcome: Result<&str, String> = budget.run(|| {
        if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
            Err("index error: Failed to acquire Lockfile: LockBusy".to_string())
        } else {
            Ok("retired")
        }
    });
    assert_eq!(outcome, Ok("retired"));
    assert_eq!(attempts.load(Ordering::SeqCst), 2, "contention must be retried");

    // A writer held for the whole run: the budget is spent once and the rest of
    // the run stops waiting instead of multiplying the stall per file.
    let started = Instant::now();
    let held: Result<(), String> =
        budget.run(|| Err("index error: Failed to acquire Lockfile: LockBusy".to_string()));
    assert!(held.is_err());
    let next: Result<(), String> =
        budget.run(|| Err("index error: Failed to acquire Lockfile: LockBusy".to_string()));
    assert!(next.is_err());
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "an exhausted budget must not keep waiting: {:?}",
        started.elapsed()
    );

    // Anything that is not contention fails immediately: retrying a real error
    // would only hide it.
    let calls = AtomicUsize::new(0);
    let mut fresh = WriterLockBudget::new(Duration::from_secs(5));
    let other: Result<(), String> = fresh.run(|| {
        calls.fetch_add(1, Ordering::SeqCst);
        Err("schema mismatch".to_string())
    });
    assert!(other.is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

/// cas-8a03 (review follow-up): the whole retirement chain under a foreign
/// `BEGIN IMMEDIATE` held past a full busy_timeout window — the queue retire,
/// the code-store deletes and the scan receipt — must wait and land, with no
/// file failure recorded for a file that no longer exists.
///
/// Scope note: this guards the chain end to end, but it is not the pin for the
/// code-store statements specifically. The queue retire runs first and waits out
/// the holder, so by the time `delete_symbols_in_file` / `delete_file` execute
/// the lock is usually already free. The deterministic pin for those two
/// statements is `sqlite_code_store::tests::
/// code_store_writes_wait_out_a_foreign_writer_past_one_busy_timeout_window`,
/// which fails without the bounded retry.
#[test]
fn retiring_a_deleted_file_waits_out_a_foreign_writer_instead_of_failing() {
    use crate::daemon::indexing::reconcile_code_tree;
    use std::sync::mpsc;
    use std::time::Duration;

    let temp = tempfile::TempDir::new().expect("temp dir");
    let repo = temp.path().join("busy-repo");
    std::fs::create_dir_all(repo.join("src")).expect("src dir");
    std::fs::create_dir_all(repo.join(".git")).expect(".git dir");
    let cas_root = repo.join(".cas");
    std::fs::create_dir_all(&cas_root).expect("cas root");
    let source = repo.join("src/old.rs");
    std::fs::write(&source, "pub fn retired_symbol() -> i64 { 1 }\n").expect("write source");

    reconcile_code_tree(
        std::slice::from_ref(&source),
        std::slice::from_ref(&repo),
        &cas_root,
        false,
    )
    .expect("initial index");
    std::fs::remove_file(&source).expect("delete the file while nothing is watching");

    // Hold the pooled connection so the shortened window survives, and shorten
    // it so "outlives one busy_timeout window" costs 300ms, not 5s.
    let db_path = cas_root.join("cas.db");
    let shared = cas_store::shared_db::shared_connection(&db_path).expect("shared connection");
    shared
        .lock()
        .expect("shared connection lock")
        .busy_timeout(Duration::from_millis(50))
        .expect("shorten busy timeout");

    let holder_path = db_path.clone();
    let (holding, held) = mpsc::channel();
    let blocker = std::thread::spawn(move || {
        let conn = rusqlite::Connection::open(&holder_path).expect("foreign connection");
        conn.busy_timeout(Duration::from_millis(50))
            .expect("timeout");
        conn.execute_batch("BEGIN IMMEDIATE")
            .expect("take the write lock");
        conn.execute(
            "INSERT OR REPLACE INTO code_vector_queue
                 (symbol_id, content_hash, status, last_error, updated_at)
             VALUES ('foreign-row', 'h', 'pending', NULL, '2026-01-01T00:00:00Z')",
            [],
        )
        .expect("foreign write");
        holding.send(()).expect("signal");
        std::thread::sleep(Duration::from_millis(300));
        conn.execute_batch("COMMIT")
            .expect("release the write lock");
    });

    held.recv().expect("foreign writer holding");
    let result = reconcile_code_tree(&[], std::slice::from_ref(&repo), &cas_root, false)
        .expect("reconcile under contention");
    blocker.join().expect("blocker thread");

    assert_eq!(result.files_deleted, 1, "the deleted file was not retired");
    assert!(
        result.errors.is_empty(),
        "contention was recorded as a file failure: {:?}",
        result.errors
    );
    let scan = cas_store::SqliteCodeVectorStore::open(&cas_root)
        .expect("vector state")
        .index_state(&crate::daemon::indexing::code_scan_key(&repo))
        .expect("scan receipt")
        .expect("recorded scan receipt");
    assert_eq!(
        scan.failed_files, 0,
        "a waited-out lock must not count as a failure"
    );
    assert_eq!(scan.last_error, None);
    drop(shared);
}
