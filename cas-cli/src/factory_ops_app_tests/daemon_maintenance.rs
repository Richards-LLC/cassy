//! Daemon maintenance cycle tests, moved from `cas_factory_ops::daemon`:
//! a cycle files expired review cleanups and retired-rule cleanups through
//! the application host.

use chrono::{Duration, Utc};

use crate::daemon::{DaemonConfig, run_maintenance, run_once};
use crate::test_env_guard::TestEnvGuard;

#[test]
fn test_maintenance_cycle_runs_pruning_and_checkpoint() {
    use tempfile::TempDir;

    let _env = TestEnvGuard::temp_home();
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

#[test]
fn maintenance_leaves_other_registered_projects_untouched_in_unit_tests() {
    use crate::artifacts::retention::host;
    use crate::store::{init_cas_dir, known_repos};
    use std::fs;
    use std::time::{Duration, SystemTime};

    let env = TestEnvGuard::temp_home();
    known_repos::ensure_host_schema().unwrap();
    let cas_root = init_cas_dir(&env.home().join("current")).unwrap();
    let other = env.home().join("other");
    let root = init_cas_dir(&other).unwrap();
    fs::write(root.join("config.toml"), "[project]\ncanonical_id = 'other'\n").unwrap();
    known_repos::register_repo_strict(&other).unwrap();

    let scratch = root.join("scratch/expired");
    fs::create_dir_all(&scratch).unwrap();
    let payload = scratch.join("inventory");
    fs::write(&payload, b"keep").unwrap();
    let old = SystemTime::now() - Duration::from_secs(2 * 86400);
    for path in [&payload, &scratch] {
        fs::File::open(path).unwrap().set_times(fs::FileTimes::new().set_modified(old)).unwrap();
    }
    // Prove the other project is visible and eligible for deletion before the cycle.
    let candidates = host::reclaimable_by_size(&cas_root, Duration::from_secs(20));
    assert!(candidates.iter().any(|(path, _)| path == &scratch), "{candidates:?}");

    run_once(&DaemonConfig {
        cas_root,
        process_observations: false,
        consolidate_memories: false,
        apply_decay: false,
        index_bm25: false,
        update_entity_summaries: false,
        ..DaemonConfig::default()
    }).unwrap();
    assert_eq!(fs::read(payload).unwrap(), b"keep");
    assert!(host::last_report().is_none());
}

/// cas-9d8a: the maintenance cycle runs prompt-queue retention on the same
/// schedule as the dead-agent purge, with the default 7-day window, and a
/// project can disable it with factory.prompt_retention_days = 0.
#[test]
fn maintenance_cycle_prunes_aged_terminal_prompts_with_the_dead_agent_purge_cas_9d8a() {
    use tempfile::TempDir;

    let _env = TestEnvGuard::temp_home();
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
    use cas_types::{Event, EventEntityType, EventType};
    use tempfile::TempDir;

    let _env = TestEnvGuard::temp_home();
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

#[test]
fn test_maintenance_archives_old_events() {
    use crate::store::{init_cas_dir, open_event_store};
    use cas_types::{Event, EventEntityType, EventType};
    use std::io::Read;
    use tempfile::TempDir;

    let _env = TestEnvGuard::temp_home();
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

    let _env = TestEnvGuard::temp_home();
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

#[test]
fn maintenance_retires_unpromoted_drafts_and_keeps_history() {
    use crate::store::{RuleStore, open_rule_store};
    use cas_types::{Rule, RuleStatus};
    let mut env = TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    env.set("CAS_ROOT", &root);
    let store = open_rule_store(&root).unwrap();
    for (id, age, status) in [("expired", 31, RuleStatus::Draft), ("fresh", 29, RuleStatus::Draft), ("proven", 60, RuleStatus::Proven)] {
        let mut rule = Rule::new(id.into(), format!("Fixture policy {id}"));
        rule.created = Utc::now() - chrono::Duration::days(age);
        rule.status = status;
        rule.helpful_count = if status == RuleStatus::Proven { 2 } else { 0 };
        store.add(&rule).unwrap();
    }
    let proven = serde_json::to_value(store.get("proven").unwrap()).unwrap();
    let config = DaemonConfig { cas_root: root.clone(), process_observations: false,
        consolidate_memories: false, auto_prune: false, apply_decay: false,
        update_entity_summaries: false, index_code: false, index_bm25: false,
        agent_purge_age_hours: 0, ..DaemonConfig::default() };
    let pass = run_maintenance(&config).unwrap();
    assert!(!pass.errors.iter().any(|e| e.starts_with("Draft rule expiry failed")), "{:?}", pass.errors);
    assert_eq!(store.get("expired").unwrap().status, RuleStatus::Retired);
    assert_eq!(store.get("fresh").unwrap().status, RuleStatus::Draft);
    assert_eq!(serde_json::to_value(store.get("proven").unwrap()).unwrap(), proven);
    let history = cas_store::SqliteRuleStore::open(&root).unwrap();
    let versions = history.list_versions("expired").unwrap();
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[0].change_note, "auto-retired: not promoted within 30 days");
    assert_eq!(versions[1].status, RuleStatus::Draft);
    // The existing pass reads the configured window anew, rather than a cached default.
    let mut settings = crate::config::Config::load(&root).unwrap();
    settings.set("rules.draft_ttl_days", "7").unwrap();
    settings.save(&root).unwrap();
    let pass = run_maintenance(&config).unwrap();
    assert!(!pass.errors.iter().any(|e| e.starts_with("Draft rule expiry failed")), "{:?}", pass.errors);
    assert_eq!(store.get("fresh").unwrap().status, RuleStatus::Retired);
    assert_eq!(serde_json::to_value(store.get("proven").unwrap()).unwrap(), proven);
    assert_eq!(history.list_versions("expired").unwrap().len(), 2);
}

/// Incident-shaped cas-66fd regression: a Codex worker on a named account
/// can go 10+ minutes without a heartbeat because Codex has no hooks, but
/// its live process still carries `CAS_AGENT_NAME`. Maintenance must not
/// revoke its lease or park its task on heartbeat staleness alone.
#[cfg(unix)]
#[test]
fn maintenance_keeps_named_account_codex_worker_with_live_env_identity() {
    use crate::store::{init_cas_dir, open_agent_store};
    use crate::bounded_process::Command;

    let _env = TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().expect("temp CAS root");
    let cas_root = init_cas_dir(temp.path()).expect("initialize CAS root");
    let worker_name = format!("cas-66fd-live-{}", std::process::id());
    let mut child = Command::new("sleep")
        .arg("60")
        .env("CAS_AGENT_NAME", &worker_name)
        .spawn()
        .expect("spawn identifiable worker process");

    let store = open_agent_store(&cas_root).expect("open agent store");
    let mut worker = crate::types::Agent::new(
        "cas-66fd-live-session".to_string(),
        worker_name.clone(),
    );
    worker.role = crate::types::AgentRole::Worker;
    worker.pid = Some(child.id());
    worker.last_heartbeat = Utc::now() - chrono::Duration::seconds(601);
    worker.metadata.insert("worker_cli".to_string(), "codex".to_string());
    worker.metadata.insert(
        "worker_account_dir".to_string(),
        "/home/operator/.codex-support@example.test".to_string(),
    );
    store.register(&worker).expect("register stale worker");

    let config = DaemonConfig {
        cas_root: cas_root.clone(),
        process_observations: false,
        consolidate_memories: false,
        auto_prune: false,
        apply_decay: false,
        update_entity_summaries: false,
        index_code: false,
        index_bm25: false,
        agent_purge_age_hours: 0,
        ..DaemonConfig::default()
    };
    let result = run_maintenance(&config).expect("maintenance succeeds");

    assert_eq!(result.agents_cleaned, 0);
    assert_eq!(
        store.get(&worker.id).expect("read worker after maintenance").status,
        crate::types::AgentStatus::Active,
        "a live env-identified Codex worker must not be reaped solely for heartbeat age"
    );
    child.kill().expect("stop fixture worker");
    child.wait().expect("reap fixture worker");
    let dead_result = run_maintenance(&config).expect("maintenance handles dead worker");
    assert_eq!(dead_result.agents_cleaned, 1);
    assert_eq!(
        store.get(&worker.id).expect("read worker after cleanup").status,
        crate::types::AgentStatus::Stale,
        "ESRCH on a tracked PID must allow cleanup"
    );
}
