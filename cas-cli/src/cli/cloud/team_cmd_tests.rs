use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use clap::Parser;
use tempfile::TempDir;
use wiremock::matchers::{header, method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::cli::Cli;
use crate::cloud::{CloudConfig, CloudSyncerConfig, SyncQueue, TeamInfo};
use crate::test_env_guard::TestEnvGuard;

use super::knowledge::LAST_KNOWLEDGE_PUSH_PROJECT_KEY;
use super::purge::{
    ForeignIdentityMetadataCleanup, clear_foreign_identity_metadata,
    foreign_identity_metadata_keys, metadata_cleanup_counts,
};
use super::queue::{execute_queue, execute_queue_migrate_to_team};
use super::status::{status_pull_watermarks, team_only_mismatch_line};
use super::summary::{SyncSummary, render_sync_summary, task_transition_summary};
use super::sync::{
    active_team_backlog, execute_push_with_output, execute_sync_with_summaries,
    refresh_team_linked_backlog, team_only_push_summary, team_registration_metadata_key,
    write_sync_summaries,
};
use super::team::{
    LoginTeamSelection, TeamProbeOutcome, TeamSetTarget, check_bucket_ambiguity, execute_team_auto,
    find_team_display, parse_team_uuid, probe_team_membership, resolve_team_set_target,
    select_cached_team_after_login,
};
use super::unlink::{
    UnlinkRemoteScope, collect_unlink_records, discover_unlink_remote_records, execute_unlink,
};
use super::{
    CloudPullArgs, CloudPushArgs, CloudQueueArgs, CloudQueueCommand, CloudSyncArgs,
    CloudTeamAutoCommands, CloudUnlinkArgs, execute_pull_with_output, require_complete_pull,
};

#[tokio::test]
async fn cas_8095_team_only_enqueue_and_standalone_push_pull_make_zero_personal_calls() {
    use clap::Parser;
    let server = MockServer::start().await;
    let team = "550e8400-e29b-41d4-a716-446655440000";
    Mock::given(method("POST"))
        .and(path(format!("/api/teams/{team}/sync/push")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "synced": {"entries": 1, "tasks": 1},
        })))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/api/teams/{team}/sync/pull")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": [], "tasks": [], "rules": [], "skills": [],
            "task_dependencies": [], "pulled_at": "2026-10-02T12:00:00Z",
        })))
        .expect(1)
        .mount(&server)
        .await;
    let temp = TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    crate::cloud::set_canonical_id_in_config_toml(&root, "cli-team-only").unwrap();
    let mut config = crate::config::Config::load(&root).unwrap();
    config.set("cloud.team_only", "true").unwrap();
    config.save(&root).unwrap();
    let mut cloud = CloudConfig::default();
    cloud.endpoint = server.uri();
    cloud.token = Some("synthetic-test-token".into());
    cloud.set_team(team, "fixture-team");
    cloud.save_to_cas_dir(&root).unwrap();
    let queue = SyncQueue::open(&root).unwrap();
    queue.init().unwrap();
    queue
        .set_metadata(&team_registration_metadata_key(team, "cli-team-only"), "1")
        .unwrap();
    crate::store::open_store(&root)
        .unwrap()
        .add(&crate::types::Entry::new(
            "p-cli-team-only".into(),
            "local entry".into(),
        ))
        .unwrap();
    crate::store::open_task_store(&root)
        .unwrap()
        .add(&crate::types::Task::new(
            "cas-cli-team-only".into(),
            "local task".into(),
        ))
        .unwrap();
    assert!(
        queue.pending(100, 5).unwrap().is_empty(),
        "local writes must not enqueue personal project rows"
    );
    assert_eq!(queue.pending_for_team(team, 100, 5).unwrap().len(), 2);
    let mut global = crate::types::Task::new("cas-held-global".into(), "held global".into());
    global.scope = crate::types::Scope::Global;
    crate::store::open_task_store(&root)
        .unwrap()
        .add(&global)
        .unwrap();
    assert_eq!(queue.pending(100, 5).unwrap().len(), 1);
    let root_bg = root.clone();
    tokio::task::spawn_blocking(move || {
        let cli = crate::cli::try_parse_from_with_wordmark(["cas", "--json", "cloud", "push"])
            .unwrap();
        let push = CloudPushArgs::try_parse_from(["push"]).unwrap();
        execute_push_with_output(&push, &cli, &root_bg, false).unwrap();
        let pull = CloudPullArgs::try_parse_from(["pull"]).unwrap();
        execute_pull_with_output(&pull, &cli, &root_bg, false).unwrap();
    })
    .await
    .unwrap();
    let held = queue.pending(100, 5).unwrap();
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].entity_id, "cas-held-global");
    assert!(queue.pending_for_team(team, 100, 5).unwrap().is_empty());
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 3);
    assert!(requests.iter().all(|request| {
        request
            .url
            .path()
            .starts_with(&format!("/api/teams/{team}/"))
    }));
    server.verify().await;
}

/// GH #3086: `--full` with a filter clears no pull position, and a dry run
/// writes nothing to a new store, whose optional tables do not exist yet.
#[tokio::test]
async fn filtered_and_dry_run_pulls_leave_every_pull_position() {
    use clap::Parser;
    assert!(CloudPullArgs::try_parse_from(["pull", "--tasks-only", "--entries-only"]).is_err());
    let team = "550e8400-e29b-41d4-a716-446655440000";
    for team_only in [false, true] {
        let server = MockServer::start().await;
        let project = "cli-filtered-pull";
        let row = |mut row: serde_json::Value| {
            row["origin_project"] = project.into();
            row["project_id"] = project.into();
            row
        };
        let task = crate::types::Task::new("cas-filtered".into(), "from Cloud".into());
        let entry = crate::types::Entry::new("p-filtered".into(), "from Cloud".into());
        let mut event = crate::types::Event::new(
            crate::types::EventType::TaskCreated, crate::types::EventEntityType::Task,
            "cas-filtered", "from Cloud",
        );
        event.id = 77;
        let event = row(serde_json::to_value(&event).unwrap());
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "tasks": [row(serde_json::to_value(&task).unwrap())],
                "entries": [row(serde_json::to_value(&entry).unwrap())],
                "events": [event],
                "pulled_at": "2026-12-02T00:00:00Z",
            })))
            .mount(&server)
            .await;
        let temp = TempDir::new().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        crate::cloud::set_canonical_id_in_config_toml(&root, project).unwrap();
        let mut config = crate::config::Config::load(&root).unwrap();
        config.set("cloud.team_only", &team_only.to_string()).unwrap();
        config.save(&root).unwrap();
        let mut cloud = CloudConfig::default();
        cloud.endpoint = server.uri();
        cloud.token = Some("synthetic-test-token".into());
        cloud.set_team(team, "fixture-team");
        cloud.save_to_cas_dir(&root).unwrap();
        tokio::task::spawn_blocking(move || {
            let args = |flags: &[&str]| {
                CloudPullArgs::try_parse_from([&["pull"], flags].concat()).unwrap()
            };
            // SQLite appends every write, also one to the schema, to the log.
            let files = || ["cas.db", "cas.db-wal"].map(|file| std::fs::read(root.join(file)).unwrap_or_default());
            let before = files();
            let preview = args(&["--dry-run", "--full", "--tasks-only"]);
            let scopes = super::pull_preview::preview_pull(&preview, &root).unwrap();
            assert_eq!(scopes.len(), if team_only { 1 } else { 2 });
            for scope in &scopes {
                assert!(scope.since.is_none() && scope.errors.is_empty(), "{scope:?}");
                let ids: Vec<_> = scope.rows.iter().map(|row| &*row.entity_id).collect();
                assert_eq!(ids, ["cas-filtered"]);
            }
            let everything = super::pull_preview::preview_pull(&args(&["--dry-run"]), &root).unwrap();
            let text = super::pull_preview::render(&everything);
            assert_eq!(text.contains("independent snapshot"), !team_only, "{text}");
            let report = super::pull_preview::report(&args(&["--dry-run"]), &everything);
            assert_eq!(report["independent_snapshots"], !team_only);
            assert_eq!(text.contains("event 77: create_local"), !team_only, "{text}");
            assert!(files() == before, "a dry run must not write");

            let queue = SyncQueue::open(&root).unwrap();
            queue.init().unwrap();
            let team_position = format!("last_team_pull_at_{team}_{project}");
            let positions = ["last_pull_at", "last_knowledge_pull_at", &team_position];
            for key in positions {
                queue.set_metadata(key, "2026-12-01T00:00:00Z").unwrap();
            }
            let cli = crate::cli::try_parse_from_with_wordmark(["cas", "--json", "cloud", "pull"]).unwrap();
            let summary = execute_pull_with_output(
                &args(&["--full", "--entries-only"]), &cli, &root, false).unwrap();
            require_complete_pull(&summary).unwrap();
            for key in positions {
                assert_eq!(queue.get_metadata(key).unwrap().as_deref(), Some("2026-12-01T00:00:00Z"), "{key}");
            }
            assert!(crate::store::open_store_local(&root).unwrap().get("p-filtered").is_ok());
            assert!(crate::store::open_task_store_local(&root).unwrap().get("cas-filtered").is_err());
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn sync_reports_a_held_knowledge_round_as_deferred_cas_2c75() {
    use clap::Parser;
    let server = MockServer::start().await;
    let team = "550e8400-e29b-41d4-a716-446655440000";
    Mock::given(method("POST"))
        .and(path(format!("/api/teams/{team}/sync/push")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"synced": {}})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/api/teams/{team}/sync/pull")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": [], "tasks": [], "rules": [], "skills": [],
            "task_dependencies": [], "pulled_at": "2026-11-21T12:00:00Z",
        })))
        .mount(&server)
        .await;
    let temp = TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    crate::cloud::set_canonical_id_in_config_toml(&root, "cli-deferred").unwrap();
    let mut cloud = CloudConfig::default();
    cloud.endpoint = server.uri();
    cloud.token = Some("synthetic-test-token".into());
    cloud.set_team(team, "fixture-team");
    cloud.save_to_cas_dir(&root).unwrap();
    let queue = SyncQueue::open(&root).unwrap();
    queue.init().unwrap();
    queue
        .set_metadata(&team_registration_metadata_key(team, "cli-deferred"), "1")
        .unwrap();
    let lease = crate::cloud::sync_lease::SyncLease::try_acquire_knowledge(&root).unwrap().unwrap();
    let root_bg = root.clone();
    let (pull, json) = tokio::task::spawn_blocking(move || {
        let cli = crate::cli::try_parse_from_with_wordmark(["cas", "--json", "cloud", "sync"]).unwrap();
        let args = CloudSyncArgs::try_parse_from(["sync"]).unwrap();
        let summaries = execute_sync_with_summaries(&args, &cli, &root_bg).unwrap();
        let mut printed = Vec::new();
        write_sync_summaries(&mut printed, &summaries, true, false).unwrap();
        let pull = summaries.into_iter().find(SyncSummary::is_pull).expect("a pull summary");
        (pull, serde_json::from_slice::<serde_json::Value>(&printed).unwrap())
    })
    .await
    .unwrap();
    drop(lease);
    assert!(pull.knowledge_deferred && pull.quality_deferred, "{pull:?}");
    assert_eq!(json["pull"]["knowledge_deferred"], true, "{json}");
    assert_eq!(json["pull"]["quality_deferred"], true, "{json}");
}

#[tokio::test]
async fn sync_names_an_unsaved_knowledge_page_and_full_brings_it_back_cas_a272() {
    use cas_store::{KnowledgeStore, SqliteKnowledgeStore};
    let server = MockServer::start().await;
    let team = "550e8400-e29b-41d4-a716-446655440000";
    Mock::given(method("GET"))
        .and(path(format!("/api/teams/{team}/sync/pull")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": [], "tasks": [], "rules": [], "skills": [],
            "task_dependencies": [], "pulled_at": "2026-12-21T12:00:00Z",
        })))
        .mount(&server)
        .await;
    // `--full` confirms the team registration again.
    Mock::given(method("GET")).and(path(format!("/api/teams/{team}/projects")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"projects": [{
            "id": "project-uuid-1", "canonical_id": "cli-unsaved", "name": "Unsaved",
            "contributor_count": 1, "memory_count": 0,
        }]}))).mount(&server).await;
    // Cloud sends the page to a pull without `since`, and nothing after that.
    let page = cas_store::KnowledgePage::new("cas-kn900", "architecture", "Lost Page");
    let record = crate::cloud::KnowledgePageRecord::from_page_for_project(
        &page, "remote body".into(), cas_types::ShareScope::Team, Some("cli-unsaved".into()));
    let knowledge = |pages: serde_json::Value| ResponseTemplate::new(200).set_body_json(
        serde_json::json!({"knowledge_pages": pages, "pulled_at": "2026-12-21T12:00:00Z"}));
    Mock::given(method("GET")).and(path("/api/sync/pull")).and(query_param_is_missing("since"))
        .respond_with(knowledge(serde_json::json!([record]))).mount(&server).await;
    Mock::given(method("GET")).and(path("/api/sync/pull")).and(query_param("since", "2026-12-21T12:00:00Z"))
        .respond_with(knowledge(serde_json::json!([]))).mount(&server).await;

    let temp = TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    crate::cloud::set_canonical_id_in_config_toml(&root, "cli-unsaved").unwrap();
    let mut cloud = CloudConfig::default();
    cloud.endpoint = server.uri();
    cloud.token = Some("synthetic-test-token".into());
    cloud.set_team(team, "fixture-team");
    cloud.save_to_cas_dir(&root).unwrap();
    let queue = SyncQueue::open(&root).unwrap();
    queue.init().unwrap();
    queue.set_metadata(&team_registration_metadata_key(team, "cli-unsaved"), "1").unwrap();

    tokio::task::spawn_blocking(move || {
        let cli = crate::cli::try_parse_from_with_wordmark(["cas", "cloud", "sync"]).unwrap();
        let sync = |args: &[&str]| {
            let args = CloudSyncArgs::try_parse_from(args).unwrap();
            let summaries = execute_sync_with_summaries(&args, &cli, &root).unwrap();
            summaries.into_iter().find(SyncSummary::is_pull).expect("a pull summary").errors
        };
        let store = SqliteKnowledgeStore::open(&root).unwrap();
        let faults = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        faults.execute_batch(
            "CREATE TRIGGER fault BEFORE INSERT ON knowledge_pages BEGIN SELECT RAISE(ABORT, 'fault'); END;",
        ).unwrap();
        let errors = sync(&["sync"]);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("architecture/lost-page.md") && errors[0].contains("`cas cloud sync --full`"), "{errors:?}");

        faults.execute_batch("DROP TRIGGER fault;").unwrap();
        assert_eq!(sync(&["sync"]), Vec::<String>::new());
        assert!(store.get_page("cas-kn900").is_err(), "an ordinary sync does not retry the page");
        assert_eq!(sync(&["sync", "--full"]), Vec::<String>::new());
        assert!(store.get_page("cas-kn900").is_ok());
    })
    .await
    .unwrap();
}

#[test]
fn cas_cb74_retry_queue_ids_preserves_neighbors_and_diagnostics() {
    use clap::Parser;
    let temp = TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let queue = SyncQueue::open(&root).unwrap();
    queue.init().unwrap();
    for id in ["a:b:blocks", "a:c:blocks", "a:d:blocks"] {
        queue.enqueue_for_team(crate::cloud::EntityType::TaskDependency, id,
            crate::cloud::SyncOperation::Upsert, Some("{}"), "cb74-team").unwrap();
    }
    let rows = queue.list_all(10).unwrap();
    let selected = rows.iter().find(|row| row.entity_id == "a:b:blocks").unwrap();
    for row in &rows {
        if row.entity_id == "a:d:blocks" {
            queue.mark_failed(row.id, "Network error: timeout").unwrap();
        } else {
            queue.park_intentionally(row.id, "dependency_endpoint_foreign", 5).unwrap();
        }
    }
    let cli = crate::cli::try_parse_from_with_wordmark(["cas", "--json", "cloud", "queue"]).unwrap();
    let id = selected.id.to_string();
    let wrong_reason = CloudQueueArgs::try_parse_from([
        "queue", "--retry", "--ids", &id, "--retry-reason", "dependency_endpoint_deleted"
    ]).unwrap();
    execute_queue(&wrong_reason, &cli, &root).unwrap();
    assert_eq!(queue.pending_for_team("cb74-team", 10, 5).unwrap().len(), 1);
    let args = CloudQueueArgs::try_parse_from(["queue", "--retry", "--ids", &id]).unwrap();
    execute_queue(&args, &cli, &root).unwrap();
    execute_queue(&args, &cli, &root).unwrap();
    let after = queue.list_all(10).unwrap();
    assert_eq!(after.len(), 3);
    for row in after {
        match row.entity_id.as_str() {
            "a:b:blocks" => {
                assert_eq!(row.retry_count, 0);
                assert_eq!(row.last_reason.as_deref(), Some("dependency_endpoint_foreign"));
                assert_eq!(row.last_error.as_deref(), Some("dependency_endpoint_foreign"));
                assert_eq!(row.payload, selected.payload);
            }
            "a:c:blocks" => assert_eq!(row.retry_count, 5),
            "a:d:blocks" => assert_eq!(row.retry_count, 1),
            _ => unreachable!(),
        }
    }
}

#[test]
fn queue_rebuild_refreshes_stale_text_and_keeps_revision_guards() {
    use crate::cloud::{EntityType, SyncOperation};
    use clap::Parser;
    let temp = TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    crate::cloud::set_canonical_id_in_config_toml(&root, "rebuild").unwrap();
    let mut config = crate::cloud::CloudConfig::default();
    config.set_team("team-1", "team-1");
    config.save_to_cas_dir(&root).unwrap();
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    let queue = SyncQueue::open(&root).unwrap();
    queue.init().unwrap();
    for id in ["cas-conflict", "cas-other", "cas-gone"] {
        let mut task = crate::types::Task::new(id.into(), id.into());
        task.origin_project = Some("rebuild".into());
        task.notes = "old note".into();
        tasks.add(&task).unwrap();
        queue.enqueue_for_team(EntityType::Task, id, SyncOperation::Upsert,
            Some(&serde_json::to_string(&task).unwrap()), "team-1").unwrap();
        task.notes = "fresh note".into();
        tasks.update(&task).unwrap();
    }
    tasks.delete("cas-gone").unwrap();
    // Shared when it was queued, private now: its new text must not reach the team.
    let entries = crate::store::open_store_local(&root).unwrap();
    let mut entry = crate::types::Entry::new("private".into(), "shared text".into());
    entry.origin_project = Some("rebuild".into());
    queue.enqueue_for_team(EntityType::Entry, "private", SyncOperation::Upsert,
        Some(&serde_json::to_string(&entry).unwrap()), "team-1").unwrap();
    entry.content = "secret text".into();
    entry.share = Some(crate::types::ShareScope::Private);
    entries.add(&entry).unwrap();
    // Neither a team this project left nor a held rule may receive new text.
    let mut task = tasks.get("cas-other").unwrap();
    task.id = "cas-old-team".into();
    tasks.add(&task).unwrap();
    queue.enqueue_for_team(EntityType::Task, &task.id, SyncOperation::Upsert,
        Some(r#"{"scope":"project"}"#), "team-0").unwrap();
    let mut rule = crate::types::Rule::new("rule-held".into(), "queued rule".into());
    rule.origin_project = Some("rebuild".into());
    queue.enqueue_for_team(EntityType::Rule, &rule.id, SyncOperation::Upsert,
        Some(&serde_json::to_string(&rule).unwrap()), "team-1").unwrap();
    rule.content = "held edit".into();
    crate::store::open_rule_store_local(&root).unwrap().add(&rule).unwrap();
    let receipt = crate::store::SyncingRuleStore::receipt_path(temp.path(), &rule.id);
    std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
    std::fs::write(&receipt, r#"["held",""]"#).unwrap();

    let snapshot = || queue.list_all(10).unwrap().into_iter()
        .map(|row| (row.entity_id.clone(), row)).collect::<std::collections::BTreeMap<_, _>>();
    let conflict = snapshot()["cas-conflict"].id;
    queue.record_revision(EntityType::Task, "cas-conflict", 7).unwrap();
    queue.record_row_outcome(conflict, "reconciliation_required", Some("revision_conflict")).unwrap();
    queue.park_failed(conflict, "revision_reconciliation_required", 5).unwrap();
    let before = snapshot();
    let without_text = |row: &crate::cloud::QueuedSync| {
        let mut row = serde_json::to_value(row).unwrap();
        row.as_object_mut().unwrap().remove("payload");
        row
    };
    let run = |args: &[&str]| -> serde_json::Value {
        let args = CloudQueueArgs::try_parse_from([&["queue", "--rebuild"], args].concat()).unwrap();
        let mut out = Vec::new();
        super::queue::execute_queue_rebuild(&queue, &args, true, &mut out).unwrap();
        serde_json::from_slice(&out).unwrap()
    };

    let preview = run(&["--dry-run"]);
    assert_eq!((&preview["stale"], &preview["skipped"]), (&2.into(), &4.into()), "{preview}");
    for (id, row) in &snapshot() {
        assert_eq!(row.payload, before[id].payload, "a dry run must not write");
    }

    let applied = run(&["--ids", &format!("{conflict},9999")]);
    assert_eq!(applied["refreshed"], 1, "{applied}");
    assert_eq!(applied["unmatched_ids"], serde_json::json!([9999]));
    let after = snapshot();
    assert!(after["cas-conflict"].payload.as_deref().unwrap().contains("fresh note"));
    assert_eq!(after["cas-other"].payload, before["cas-other"].payload, "not selected");

    let all = run(&[]);
    assert_eq!((&all["refreshed"], &all["current"]), (&1.into(), &1.into()), "{all}");
    let after = snapshot();
    assert!(after["cas-other"].payload.as_deref().unwrap().contains("fresh note"));
    assert_eq!(after["cas-gone"].payload, before["cas-gone"].payload);
    for id in ["private", "cas-old-team", "rule-held"] {
        assert_eq!(after[id].payload, before[id].payload, "{id}");
    }
    let args = CloudQueueArgs::try_parse_from(["queue", "--rebuild", "--dry-run"]).unwrap();
    let mut text = Vec::new();
    super::queue::execute_queue_rebuild(&queue, &args, false, &mut text).unwrap();
    let text = String::from_utf8(text).unwrap();
    assert!(text.contains(&format!("{conflict} current: task cas-conflict")), "{text}");
    for (id, row) in &after {
        assert_eq!(without_text(row), without_text(&before[id]), "only the text may change");
    }
    assert_eq!(queue.revision(EntityType::Task, "cas-conflict").unwrap(), Some(7));

    for other in [&["--retry"][..], &["--clear"], &["--prune", "1"]] {
        assert!(CloudQueueArgs::try_parse_from([&["queue", "--rebuild"], other].concat()).is_err());
    }
}

#[test]
fn queue_previews_do_not_initialize_the_queue() {
    use clap::Parser;
    let temp = TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    conn.execute_batch("DROP TABLE IF EXISTS sync_queue").unwrap();
    let count = || conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE name = 'sync_queue'",
        [], |row| row.get::<_, i64>(0)).unwrap();
    let cli = crate::cli::try_parse_from_with_wordmark(["cas", "--json", "cloud", "queue"]).unwrap();
    for flag in ["--rebuild", "--purge-team-owned"] {
        let args = CloudQueueArgs::try_parse_from(["queue", flag, "--dry-run"]).unwrap();
        execute_queue(&args, &cli, &root).unwrap();
        assert_eq!(count(), 0, "{flag}");
    }
}

#[test]
fn cas_8095_queue_purge_flag_is_targeted_and_mutually_exclusive() {
    use clap::Parser;
    let args = CloudQueueArgs::try_parse_from(["queue", "--purge-team-owned"]).unwrap();
    assert!(args.purge_team_owned);
    let preview = CloudQueueArgs::try_parse_from([
        "queue",
        "--purge-team-owned",
        "--dry-run",
        "--ids",
        "1,3",
    ])
    .unwrap();
    assert!(preview.dry_run);
    assert_eq!(preview.ids, [1, 3]);
    assert!(CloudQueueArgs::try_parse_from(["queue", "--ids", "1"]).is_err());
    for other in ["--clear", "--retry"] {
        assert!(
            CloudQueueArgs::try_parse_from(["queue", "--purge-team-owned", other]).is_err()
        );
    }
    assert!(
        CloudQueueArgs::try_parse_from(["queue", "--purge-team-owned", "--prune", "1"])
            .is_err()
    );
}

#[test]
fn cas_8095_queue_purge_handler_keeps_local_task_and_team_row() {
    use clap::Parser;
    let temp = TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    crate::cloud::set_canonical_id_in_config_toml(&root, "purge-team-only").unwrap();
    let local = crate::store::open_task_store_local(&root).unwrap();
    let mut task = crate::types::Task::new("cas-purge-kept".into(), "keep local".into());
    task.origin_project = Some("purge-team-only".into());
    local.add(&task).unwrap();
    let queue = SyncQueue::open(&root).unwrap();
    queue.init().unwrap();
    queue
        .enqueue(
            crate::cloud::EntityType::Task,
            "cas-purge-kept",
            crate::cloud::SyncOperation::Upsert,
            Some("{}"),
        )
        .unwrap();
    queue
        .enqueue_for_team(
            crate::cloud::EntityType::Task,
            "cas-purge-kept",
            crate::cloud::SyncOperation::Upsert,
            Some("{}"),
            "team-1",
        )
        .unwrap();
    let row = queue.pending(10, 5).unwrap().remove(0);
    queue
        .record_row_outcome(row.id, "rejected", Some("team_owned_project"))
        .unwrap();
    let cli = crate::cli::try_parse_from_with_wordmark([
        "cas",
        "--json",
        "cloud",
        "queue",
        "--purge-team-owned",
    ])
    .unwrap();
    let args =
        CloudQueueArgs::try_parse_from(["queue", "--purge-team-owned", "--dry-run"]).unwrap();
    execute_queue(&args, &cli, &root).unwrap();
    assert_eq!(
        queue.pending(10, 5).unwrap().len(),
        1,
        "policy-only rejection remains"
    );
    let unscoped = CloudQueueArgs::try_parse_from(["queue", "--purge-team-owned"]).unwrap();
    assert!(execute_queue(&unscoped, &cli, &root).is_err());
    let id = row.id.to_string();
    let selected =
        CloudQueueArgs::try_parse_from(["queue", "--purge-team-owned", "--ids", &id]).unwrap();
    execute_queue(&selected, &cli, &root).unwrap();
    assert_eq!(
        queue.pending(10, 5).unwrap().len(),
        1,
        "explicit IDs still require proof"
    );
    assert_eq!(queue.pending_for_team("team-1", 10, 5).unwrap().len(), 1);
    assert_eq!(local.get("cas-purge-kept").unwrap().title, "keep local");
}

#[test]
fn foreign_identity_metadata_cleanup_keeps_current_scope_and_removes_foreign_markers() {
    let metadata = vec![
        (
            "last_team_pull_at_team_project-one".to_string(),
            "current".to_string(),
        ),
        (
            "last_team_pull_at_team_project-two".to_string(),
            "foreign".to_string(),
        ),
        (
            "team_project_registered_team_project-one".to_string(),
            "1".to_string(),
        ),
        (
            "team_project_registered_team_project-two".to_string(),
            "1".to_string(),
        ),
        (
            LAST_KNOWLEDGE_PUSH_PROJECT_KEY.to_string(),
            "project-two".to_string(),
        ),
    ];

    let keys = foreign_identity_metadata_keys(&metadata, "project-one");
    assert_eq!(
        keys,
        vec![
            "last_team_pull_at_team_project-one",
            "last_team_pull_at_team_project-two",
            "team_project_registered_team_project-two",
            LAST_KNOWLEDGE_PUSH_PROJECT_KEY,
        ]
    );
    assert_eq!(
        metadata_cleanup_counts(&metadata, "project-one"),
        ForeignIdentityMetadataCleanup {
            team_watermarks: 2,
            team_registrations: 1,
            knowledge_project: 1,
        }
    );
}

#[test]
fn clear_foreign_identity_metadata_deletes_only_foreign_rows() {
    let temp = TempDir::new().unwrap();
    let queue = crate::cloud::SyncQueue::open(temp.path()).unwrap();
    queue.init().unwrap();
    queue
        .set_metadata("last_team_pull_at_team_project-one", "current")
        .unwrap();
    queue
        .set_metadata("last_team_pull_at_team_project-two", "foreign")
        .unwrap();
    queue
        .set_metadata("team_project_registered_team_project-one", "1")
        .unwrap();
    queue
        .set_metadata("team_project_registered_team_project-two", "1")
        .unwrap();
    queue
        .set_metadata(LAST_KNOWLEDGE_PUSH_PROJECT_KEY, "project-two")
        .unwrap();

    let cleared = clear_foreign_identity_metadata(&queue, "project-one").unwrap();
    assert_eq!(cleared.team_watermarks, 2);
    assert_eq!(cleared.team_registrations, 1);
    assert_eq!(cleared.knowledge_project, 1);
    assert_eq!(
        queue.list_metadata().unwrap(),
        vec![(
            "team_project_registered_team_project-one".to_string(),
            "1".to_string(),
        )]
    );
}

#[test]
fn queue_retry_reason_is_available_as_a_targeted_retry_flag() {
    use clap::Parser;

    let args = CloudQueueArgs::try_parse_from([
        "queue",
        "--retry",
        "--retry-reason",
        "project_mismatch",
    ])
    .unwrap();
    assert!(args.retry);
    assert_eq!(args.retry_reason.as_deref(), Some("project_mismatch"));

    let nul_retry = CloudQueueArgs::try_parse_from([
        "queue",
        "--retry",
        "--retry-reason",
        "invalid_json_nul",
    ])
    .unwrap();
    assert_eq!(nul_retry.retry_reason.as_deref(), Some("invalid_json_nul"));

    let alias =
        CloudQueueArgs::try_parse_from(["queue", "--retry", "--reason", "timeout"]).unwrap();
    assert_eq!(alias.retry_reason.as_deref(), Some("timeout"));
}

#[test]
fn active_team_backlog_is_reported_with_sync_command() {
    let root = TempDir::new().unwrap();
    let queue = SyncQueue::open(root.path()).unwrap();
    queue.init().unwrap();
    queue
        .enqueue_for_team(
            crate::cloud::EntityType::Entry,
            "team-entry",
            crate::cloud::SyncOperation::Upsert,
            Some(r#"{"id":"team-entry"}"#),
            "team-42",
        )
        .unwrap();
    queue
        .enqueue_for_team(
            crate::cloud::EntityType::Task,
            "team-task",
            crate::cloud::SyncOperation::Upsert,
            Some(r#"{"id":"team-task"}"#),
            "team-42",
        )
        .unwrap();

    let config = CloudConfig {
        team_id: Some("team-42".to_string()),
        ..Default::default()
    };
    let backlog = active_team_backlog(&queue, &config).unwrap().unwrap();

    assert_eq!(backlog.team_id, "team-42");
    assert_eq!(backlog.pending, 2);
    assert_eq!(backlog.failed, 0);
    assert_eq!(backlog.command, "cas cloud sync");
    assert_eq!(backlog.total(), 2);
}

#[test]
fn local_unlink_removes_only_the_project_cloud_link() {
    let project = TempDir::new().unwrap();
    let cas_root = project.path().join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();
    let config = CloudConfig::default();
    config.save_to_cas_dir(&cas_root).unwrap();
    let db_path = cas_root.join("cas.db");
    std::fs::write(&db_path, b"local database bytes").unwrap();

    let cli = cli_json();
    execute_unlink(
        &CloudUnlinkArgs {
            purge_remote: false,
            dry_run: false,
        },
        &cli,
        &cas_root,
    )
    .unwrap();

    assert!(!cas_root.join("cloud.json").exists());
    assert_eq!(std::fs::read(&db_path).unwrap(), b"local database bytes");
}

#[test]
fn unlink_remote_discovery_rejects_unscoped_rows() {
    let mut records = BTreeSet::new();
    let error = collect_unlink_records(
        &mut records,
        &serde_json::json!({
            "entries": [{"id": "entry-1"}],
        }),
        "woodworking",
        UnlinkRemoteScope::Personal,
        &["entries"],
    )
    .unwrap_err();

    assert!(records.is_empty());
}

#[tokio::test]
async fn unlink_remote_discovery_collects_personal_and_team_rows() {
    use std::sync::Arc;

    use crate::cloud::{CloudSyncer, CloudSyncerConfig};

    let server = MockServer::start().await;
    let project_id = "github.com/example/woodworking";
    let team_id = "team-1";
    let row = |id: &str| serde_json::json!({"id": id, "project_id": project_id});

    Mock::given(method("GET"))
        .and(path("/api/sync/".to_owned() + "pull"))
        .and(query_param("types", "entries,tasks,knowledge_pages"))
        .and(query_param_is_missing("team_id"))
        .and(query_param("project_id", project_id))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": [row("personal-entry")],
            "tasks": [row("personal-task")],
            "knowledge_pages": [],
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/sync/".to_owned() + "pull"))
        .and(query_param("types", "entries,tasks,knowledge_pages"))
        .and(query_param("team_id", team_id))
        .and(query_param("project_id", project_id))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": [row("team-entry")],
            "tasks": [row("team-task")],
            "knowledge_pages": [],
        })))
        .mount(&server)
        .await;

    let project = TempDir::new().unwrap();
    let queue = Arc::new(SyncQueue::open(project.path()).unwrap());
    let mut config = CloudConfig::default();
    config.endpoint = server.uri();
    config.token = Some("token".to_string());
    let syncer = CloudSyncer::new_for_project(
        queue,
        config,
        CloudSyncerConfig::default(),
        project_id.to_string(),
        project.path(),
    );
    let records = discover_unlink_remote_records(&syncer, project_id, Some(team_id)).unwrap();

    assert_eq!(records.len(), 4);
    assert!(records.iter().any(|record| {
        record.scope == UnlinkRemoteScope::Personal && record.id == "personal-entry"
    }));
    assert!(records.iter().any(|record| {
        record.scope == UnlinkRemoteScope::Team(team_id.to_string()) && record.id == "team-task"
    }));
}

#[test]
fn cas_e29c_pull_warns_with_remedy_and_preserves_team_warning_ids() {
    let _locale = TestEnvGuard::with_vars(&[("LC_ALL", "C.UTF-8")]);
    let result = crate::cloud::SyncResult {
        memory_fold_conflicts: vec!["source-fold0123456789ab".into()],
        conflicts_resolved: 1,
        conflicts_resolved_local: 1,
        ..Default::default()
    };
    let mut summary = SyncSummary::pull(&crate::cloud::SyncResult::default(), false);
    summary.merge_team_pull(&result);
    assert_eq!(summary.memory_fold_conflicts, result.memory_fold_conflicts);
    for verbose in [false, true] {
        let mut tf = crate::ui::components::test_helpers::TestFormatter::plain(80);
        render_sync_summary(&mut tf.fmt(), &summary, verbose).unwrap();
        let output = tf.output();
        assert!(
            output
                .lines()
                .next()
                .unwrap()
                .contains("both copies retained")
        );
        assert!(
            output
                .lines()
                .nth(1)
                .unwrap()
                .contains("cas cloud conflicts --json")
        );
        assert!(!output.contains("Pull incomplete"));
        assert!(output.lines().all(|line| line.chars().count() <= 80));
    }
}

#[test]
fn sync_summary_renders_zero_pull_as_one_quiet_line() {
    let mut env = TestEnvGuard::with_vars(&[("LC_ALL", "C.UTF-8")]);
    for (locale, expected) in [
        ("C.UTF-8", [
            "[OK] Pull complete · nothing newer · personal only\n",
            "[OK] Pull complete · team 1 task · team + personal\n",
        ]),
        ("C", [
            "[OK] Pull complete - nothing newer - personal only\n",
            "[OK] Pull complete - team 1 task - team + personal\n",
        ]),
    ] {
        env.set("LC_ALL", locale);
        for (team_tasks, expected) in expected.into_iter().enumerate() {
            let mut summary = SyncSummary::pull(&crate::cloud::SyncResult::default(), false);
            if team_tasks > 0 {
                summary.merge_team_pull(&crate::cloud::SyncResult {
                    pulled_tasks: team_tasks,
                    ..Default::default()
                });
            }
            let mut tf = crate::ui::components::test_helpers::TestFormatter::plain(80);
            render_sync_summary(&mut tf.fmt(), &summary, false).unwrap();
            assert_eq!(tf.output(), expected, "locale={locale}");
        }
    }
}

#[test]
fn sync_summary_renders_only_nonzero_pull_kinds() {
    let _locale = TestEnvGuard::with_vars(&[("LC_ALL", "C.UTF-8")]);
    let summary = SyncSummary::pull(
        &crate::cloud::SyncResult {
            pulled_entries: 3,
            pulled_tasks: 12,
            pulled_rules: 1,
            pulled_skills: 0,
            ..Default::default()
        },
        true,
    );
    let mut tf = crate::ui::components::test_helpers::TestFormatter::plain(80);

    render_sync_summary(&mut tf.fmt(), &summary, false).unwrap();

    assert_eq!(
        tf.output(),
        "[OK] Pull complete · 3 entries, 12 tasks, 1 rule · team + personal\n"
    );
}

#[test]
fn sync_summary_prints_pull_errors_in_non_verbose_mode() {
    let _locale = TestEnvGuard::with_vars(&[("LC_ALL", "C.UTF-8")]);
    let summary = SyncSummary::pull(
        &crate::cloud::SyncResult {
            errors: vec!["task deserialize error (id=cas-bad): invalid status".to_string()],
            conflicts_resolved: 1,
            ..Default::default()
        },
        true,
    );
    let mut tf = crate::ui::components::test_helpers::TestFormatter::plain(80);

    render_sync_summary(&mut tf.fmt(), &summary, false).unwrap();

    assert!(tf.output().contains("Pull incomplete · 1 errors"));
    assert!(!tf.output().contains("nothing newer"));
    assert!(require_complete_pull(&summary).is_err());
    assert!(require_complete_pull(&SyncSummary::pull(&Default::default(), true)).is_ok());
    assert!(tf.output().lines().all(|line| line.chars().count() <= 80));
    assert!(
        tf.output()
            .contains("- task deserialize error (id=cas-bad)")
    );
}

#[test]
fn sync_summary_merges_team_counts_conflicts_and_healed_edges() {
    let _locale = TestEnvGuard::with_vars(&[("LC_ALL", "C.UTF-8")]);
    let mut summary = SyncSummary::pull(
        &crate::cloud::SyncResult {
            pulled_entries: 3,
            conflicts_resolved: 4,
            healed_task_dependencies_to_cloud: 6,
            ..Default::default()
        },
        true,
    );
    summary.merge_team_pull(&crate::cloud::SyncResult {
        pulled_entries: 2,
        pulled_tasks: 1,
        conflicts_resolved: 8,
        conflicts_resolved_local: 3,
        conflicts_resolved_remote: 5,
        healed_task_dependencies_from_cloud: 10,
        ..Default::default()
    });
    summary.add_memory_transfers(false, 1);
    summary.add_memory_transfers(true, 1);
    let mut tf = crate::ui::components::test_helpers::TestFormatter::plain(120);

    render_sync_summary(&mut tf.fmt(), &summary, false).unwrap();

    assert_eq!(
        tf.output(),
        "[OK] Pull complete · 4 entries · 12 conflicts resolved · team 3 entries, 1 task · edges 6 pushed, 10 pulled · team + personal\n"
    );

    let guard = "Task cas-peer: remote closed skipped; local awaiting_merge";
    let result = crate::cloud::SyncResult {
        errors: vec![guard.to_string()],
        ..Default::default()
    };
    let mut combined = SyncSummary::pull(&result, true);
    combined.merge_team_pull(&result);
    let mut tf = crate::ui::components::test_helpers::TestFormatter::plain(80);
    render_sync_summary(&mut tf.fmt(), &combined, false).unwrap();
    assert!(tf.output().contains("Pull incomplete · 1 errors"));
    assert_eq!(tf.output().matches(guard).count(), 1);
}

#[test]
fn sync_summary_names_edge_deletes_and_tombstone_skips() {
    let _locale = TestEnvGuard::with_vars(&[("LC_ALL", "C.UTF-8")]);
    let summary = SyncSummary::pull(
        &crate::cloud::SyncResult {
            healed_task_dependencies_to_cloud: 2,
            deleted_task_dependencies: 3,
            skipped_task_dependencies_by_tombstone: 4,
            ..Default::default()
        },
        false,
    );
    let mut tf = crate::ui::components::test_helpers::TestFormatter::plain(120);

    render_sync_summary(&mut tf.fmt(), &summary, false).unwrap();

    assert_eq!(
        tf.output(),
        "[OK] Pull complete · nothing newer · edges 2 pushed, 3 deleted, 4 skipped (tombstoned) · personal only\n"
    );
}

#[test]
fn sync_summary_verbose_renders_counted_conflict_details() {
    let _locale = TestEnvGuard::with_vars(&[("LC_ALL", "C.UTF-8")]);
    let now = chrono::Utc::now();
    let mut result = crate::cloud::SyncResult::default();
    result.record_conflict(crate::cloud::SyncConflict {
        entity_type: "entry".to_string(),
        entity_id: "cas-conflict".to_string(),
        local_updated: now,
        remote_updated: now,
        local_revision: None,
        remote_revision: None,
        resolution: crate::cloud::ConflictResolution::RemoteWins,
        action: crate::cloud::ConflictAction::UseRemote,
    });
    let summary = SyncSummary::pull(&result, false);
    let mut tf = crate::ui::components::test_helpers::TestFormatter::plain(120);

    render_sync_summary(&mut tf.fmt(), &summary, true).unwrap();

    assert!(tf.output().contains("1 conflict(s) resolved"));
    assert!(tf.output().contains("entry cas-conflict"));
}

#[test]
fn cas_db92_migration_cli_defaults_to_read_only_preview_and_requires_team_only_apply() {
    let parsed = CloudQueueArgs::try_parse_from(["queue", "migrate-to-team"]).unwrap();
    assert!(matches!(parsed.command, Some(CloudQueueCommand::MigrateToTeam { apply: false })));
    let temp = TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    crate::cloud::set_canonical_id_in_config_toml(&root, "migration-cli").unwrap();
    let mut config = CloudConfig::default();
    config.set_team("550e8400-e29b-41d4-a716-446655440000", "fixture");
    config.save_to_cas_dir(&root).unwrap();
    let task_id = "cas-long-identifier-preserved-in-json";
    let mut task = crate::types::Task::new(task_id.into(), "fixture".into());
    task.origin_project = Some("migration-cli".into());
    crate::store::open_task_store_local(&root).unwrap().add(&task).unwrap();
    let queue = SyncQueue::open(&root).unwrap(); queue.init().unwrap();
    queue.enqueue(crate::cloud::EntityType::Task, task_id, crate::cloud::SyncOperation::Upsert, Some(&serde_json::to_string(&task).unwrap())).unwrap();
    let before_config = fs::read(root.join("cloud.json")).unwrap();
    let before_queue = serde_json::to_value(queue.list_all(10).unwrap()).unwrap();
    let mut output = Vec::new();
    execute_queue_migrate_to_team(&root, true, false, None, &mut output).unwrap();
    let preview: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(preview["dry_run"], true); assert_eq!(preview["enqueued"], 0);
    assert_eq!(preview["eligible"], 1); assert_eq!(preview["rows"][0]["entity_id"], task_id);
    let _ = execute_queue_migrate_to_team(&root, true, true, None, &mut Vec::new()).unwrap_err();
    assert_eq!(fs::read(root.join("cloud.json")).unwrap(), before_config);
    assert_eq!(serde_json::to_value(queue.list_all(10).unwrap()).unwrap(), before_queue);
    let mut plain = Vec::new();
    execute_queue_migrate_to_team(&root, false, false, None, &mut plain).unwrap();
    assert!(plain.is_ascii());
    assert!(String::from_utf8(plain).unwrap().lines().all(|l|l.len() <= 80));
    let mut local = crate::config::Config::load(&root).unwrap();
    local.set("cloud.team_only", "true").unwrap(); local.save(&root).unwrap();
    let mut applied = Vec::new();
    execute_queue_migrate_to_team(&root, true, true, None, &mut applied).unwrap();
    let applied: serde_json::Value = serde_json::from_slice(&applied).unwrap();
    assert_eq!(applied["enqueued"], 1); assert_eq!(applied["personal_retired"], 0);
    assert_eq!(queue.personal_row_count().unwrap(), 1);
}

#[test]
fn cas_db92_sync_json_reports_held_personal_queue_and_recovery_command() {
    let (temp, _queue) = cas_25c1_queue_with_held_rejections(false);
    let mut summary = team_only_push_summary();
    refresh_team_linked_backlog(&mut summary, temp.path(), "team-1", false).unwrap();
    let mut output = Vec::new();
    write_sync_summaries(&mut output, &[summary], true, false).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(value["operation"], "sync_summary");
    assert_eq!(value["push"]["held_personal_pending"], 1);
    assert_eq!(value["push"]["held_personal_failed"], 3);
    assert_eq!(value["push"]["held_personal_rejected"]["team_owned_project"], 2);
    assert_eq!(value["push"]["team_backlog_pending"], 0);
    assert_eq!(value["recovery_command"], "cas cloud queue migrate-to-team");

    let mut empty_summary = team_only_push_summary();
    empty_summary.held_personal_pending = 0;
    empty_summary.held_personal_failed = 0;
    let mut empty_output = Vec::new();
    write_sync_summaries(&mut empty_output, &[empty_summary], true, false).unwrap();
    let empty: serde_json::Value = serde_json::from_slice(&empty_output).unwrap();
    assert!(empty.get("recovery_command").is_none(), "{empty}");
}

fn cas_25c1_queue_with_held_rejections(
    team_row_pending: bool,
) -> (TempDir, crate::cloud::SyncQueue) {
    use crate::cloud::{EntityType, SyncOperation};
    let temp = TempDir::new().unwrap();
    let queue = crate::cloud::SyncQueue::open(temp.path()).unwrap();
    queue.init().unwrap();
    let max_retries = CloudSyncerConfig::default().max_retries;
    for (id, reason) in [
        ("owned-a", "team_owned_project"),
        ("owned-b", "team_owned_project"),
        ("orphan", "orphan_dependency"),
    ] {
        queue
            .enqueue(EntityType::Task, id, SyncOperation::Upsert, Some("{}"))
            .unwrap();
        let row = queue
            .list_all(100)
            .unwrap()
            .into_iter()
            .find(|row| row.entity_id == id)
            .unwrap();
        queue
            .park_failed(row.id, "cloud rejected", max_retries)
            .unwrap();
        queue
            .record_row_outcome(row.id, "rejected", Some(reason))
            .unwrap();
    }
    queue
        .enqueue(
            EntityType::Task,
            "still-pending",
            SyncOperation::Upsert,
            Some("{}"),
        )
        .unwrap();
    if team_row_pending {
        queue
            .enqueue_for_team(
                EntityType::Task,
                "team-row",
                SyncOperation::Upsert,
                Some("{}"),
                "team-1",
            )
            .unwrap();
    }
    (temp, queue)
}

#[test]
fn cas_fd42_team_summary_names_intentional_memory_parks() {
    let _locale = TestEnvGuard::with_vars(&[("LC_ALL", "C.UTF-8")]);
    use crate::cloud::{EntityType, SyncOperation};
    let temp = tempfile::tempdir().unwrap();
    let queue = SyncQueue::open(temp.path()).unwrap();
    queue.init().unwrap();
    for id in ["legacy-a", "legacy-b", "legacy-c"] {
        queue
            .enqueue_for_team(
                EntityType::Entry,
                id,
                SyncOperation::Upsert,
                Some("{}"),
                "team-1",
            )
            .unwrap();
        let row = queue
            .list_all(10)
            .unwrap()
            .into_iter()
            .find(|row| row.entity_id == id)
            .unwrap();
        queue
            .park_intentionally(row.id, "unattributed_origin", 5)
            .unwrap();
    }
    let mut summary = team_only_push_summary();
    refresh_team_linked_backlog(&mut summary, temp.path(), "team-1", true).unwrap();
    assert_eq!(summary.team_backlog_failed, 0);
    assert_eq!(
        summary.intentional_parks.get("unattributed_origin"),
        Some(&3)
    );
    let stats = queue.stats(5).unwrap();
    assert_eq!(stats.failed, 0);
    assert_eq!(stats.parked_by_reason.get("unattributed_origin"), Some(&3));
    for verbose in [false, true] {
        let mut rendered = crate::ui::components::test_helpers::TestFormatter::plain(400);
        render_sync_summary(&mut rendered.fmt(), &summary, verbose).unwrap();
        let output = rendered.output();
        assert!(
            output.contains("Retained intentionally: unattributed_origin ×3"),
            "{output}"
        );
        assert!(!output.contains("3 rows failed"), "{output}");
    }
}

#[test]
fn cas_25c1_team_linked_push_receipt_reports_held_personal_rejections() {
    let mut locale_guard = TestEnvGuard::with_vars(&[("LC_ALL", "C.UTF-8")]);
    let (temp, _queue) = cas_25c1_queue_with_held_rejections(false);
    let mut summary = team_only_push_summary();

    refresh_team_linked_backlog(&mut summary, temp.path(), "team-1", false).unwrap();

    assert_eq!(summary.held_personal_pending, 1);
    assert_eq!(summary.held_personal_failed, 3);
    assert_eq!(
        summary.held_personal_rejected,
        BTreeMap::from([
            ("orphan_dependency".to_string(), 1),
            ("team_owned_project".to_string(), 2),
        ])
    );
    assert_eq!(summary.team_only_mismatch, 2);
    assert_eq!(summary.team_backlog_pending, 0);
    assert_eq!(summary.team_backlog_failed, 0);

    let mut compact = crate::ui::components::test_helpers::TestFormatter::plain(400);
    render_sync_summary(&mut compact.fmt(), &summary, false).unwrap();
    let compact = compact.output();
    assert!(compact.starts_with("[OK] Push complete"), "{compact}");
    assert!(compact.contains("[WARN] Personal queue held"), "{compact}");
    assert!(compact.contains("1 pending, 3 failed/parked"), "{compact}");
    assert!(
        compact.contains("orphan_dependency \u{d7}1, team_owned_project \u{d7}2"),
        "{compact}"
    );
    assert!(
        compact.contains(
            "cloud.team_only is off but 2 row(s) were rejected as team_owned_project"
        ),
        "{compact}"
    );
    assert!(
        compact.contains(
            "ownership is policy, not proof of an equivalent remote copy"
        ),
        "{compact}"
    );

    let mut verbose = crate::ui::components::test_helpers::TestFormatter::plain(400);
    render_sync_summary(&mut verbose.fmt(), &summary, true).unwrap();
    let verbose = verbose.output();
    assert!(
        verbose.contains("remaining: 0 pending, 0 failed/parked"),
        "{verbose}"
    );
    assert!(
        verbose.contains("    Personal queue held (team-linked sync pushes team rows only): 1 pending, 3 failed/parked"),
        "{verbose}"
    );
    locale_guard.set("LC_ALL", "C");
    let mut ascii = crate::ui::components::test_helpers::TestFormatter::plain(400);
    render_sync_summary(&mut ascii.fmt(), &summary, false).unwrap();
    let output = ascii.output();
    assert!(output.contains(" - cloud.team_only is off but 2 row(s)"), "{output}");
    assert!(!output.contains('·'), "{output}");
}

#[test]
fn cas_25c1_team_only_receipt_counts_team_backlog_without_the_fix_hint() {
    let mut locale_guard = TestEnvGuard::with_vars(&[("LC_ALL", "C.UTF-8")]);
    let (temp, _queue) = cas_25c1_queue_with_held_rejections(true);
    let mut summary = team_only_push_summary();

    refresh_team_linked_backlog(&mut summary, temp.path(), "team-1", true).unwrap();

    assert_eq!(summary.team_backlog_pending, 1);
    assert_eq!(summary.team_only_mismatch, 0);
    assert!(!summary.push_complete());
    let mut tf = crate::ui::components::test_helpers::TestFormatter::plain(400);
    render_sync_summary(&mut tf.fmt(), &summary, false).unwrap();
    let output = tf.output();
    assert!(output.contains("[WARN] Push incomplete"), "{output}");
    assert!(output.contains("3 failed/parked"), "{output}");
    assert!(output.contains("see `cas cloud queue`"), "{output}");
    assert!(!output.contains("cloud.team_only is off"), "{output}");
    locale_guard.set("LC_ALL", "C");
    let mut ascii = crate::ui::components::test_helpers::TestFormatter::plain(400);
    render_sync_summary(&mut ascii.fmt(), &summary, false).unwrap();
    let output = ascii.output();
    assert!(output.contains(" - see `cas cloud queue`"), "{output}");
    assert!(!output.contains('·'), "{output}");
}

#[test]
fn cas_25c1_status_reports_the_team_pull_watermark_when_team_linked() {
    let temp = TempDir::new().unwrap();
    let queue = crate::cloud::SyncQueue::open(temp.path()).unwrap();
    queue.init().unwrap();
    queue
        .set_metadata("last_pull_at", "2026-10-05T11:14:40Z")
        .unwrap();
    queue
        .set_metadata(
            "last_team_pull_at_team-1_github.com/acme/app",
            "2026-10-05T12:12:03Z",
        )
        .unwrap();

    assert_eq!(
        status_pull_watermarks(&queue, None, None).unwrap(),
        vec![(
            "Last successful pull".to_string(),
            "2026-10-05T11:14:40Z".to_string()
        )]
    );
    assert_eq!(
        status_pull_watermarks(&queue, Some("team-1"), Some("github.com/acme/app")).unwrap(),
        vec![
            (
                "Last successful pull (team)".to_string(),
                "2026-10-05T12:12:03Z".to_string()
            ),
            (
                "Personal pull watermark".to_string(),
                "2026-10-05T11:14:40Z (team-linked: personal scope is not pulled)".to_string()
            ),
        ]
    );
    assert_eq!(
        status_pull_watermarks(&queue, Some("team-2"), Some("github.com/acme/app")).unwrap()[0]
            .1,
        "never"
    );
}

#[test]
fn cas_25c1_team_only_mismatch_line_names_the_fix_only_when_off() {
    let (_temp, queue) = cas_25c1_queue_with_held_rejections(false);

    let line = team_only_mismatch_line(&queue, false).expect("mismatch is flagged");
    assert!(
        line.contains("2 personal row(s) were rejected as team_owned_project"),
        "{line}"
    );
    assert!(
        line.contains("not proof of an equivalent remote copy"),
        "{line}"
    );
    assert!(
        line.contains("cas cloud queue --purge-team-owned"),
        "{line}"
    );
    assert_eq!(team_only_mismatch_line(&queue, true), None);

    assert_eq!(
        queue
            .purge_team_owned_personal_rejections("team-1", "p", &[], true)
            .unwrap()
            .len(),
        2
    );
    assert!(
        team_only_mismatch_line(&queue, false).is_some(),
        "preview retains policy rejections"
    );
}

#[test]
fn sync_summary_renders_successful_push_with_batch_and_pending_counts() {
    let mut locale_guard = TestEnvGuard::with_vars(&[("LC_ALL", "C.UTF-8")]);
    let summary = SyncSummary::push(
        &crate::cloud::SyncResult {
            batches_run: 2,
            ..Default::default()
        },
        crate::cloud::PushScope::All,
        None,
    );
    for (locale, expected) in [
        ("C.UTF-8", "[OK] Push complete · 2 batches · 0 pending\n"),
        ("C", "[OK] Push complete - 2 batches - 0 pending\n"),
    ] {
        locale_guard.set("LC_ALL", locale);
        let mut tf = crate::ui::components::test_helpers::TestFormatter::plain(80);
        render_sync_summary(&mut tf.fmt(), &summary, false).unwrap();
        assert_eq!(tf.output(), expected, "locale={locale}");
    }
}

#[test]
fn push_row_outcomes_and_dependency_edge_outcomes_both_render() {
    let _locale = TestEnvGuard::with_vars(&[("LC_ALL", "C.UTF-8")]);
    let mut backlog = crate::cloud::PushBacklog {
        pending: 0,
        failed: 1,
        ..Default::default()
    };
    backlog
        .rejected_by_reason
        .insert("project_mismatch".to_string(), 1);
    let result = crate::cloud::SyncResult {
        batches_run: 1,
        skipped_lww_acked: 4,
        requeued_after_upgrade: 860,
        remaining_backlog: backlog,
        deleted_task_dependencies: 3,
        skipped_task_dependencies_by_tombstone: 9,
        pulled_task_dependencies: 2,
        ..Default::default()
    };

    let push = SyncSummary::push(&result, crate::cloud::PushScope::All, None);
    let mut tf = crate::ui::components::test_helpers::TestFormatter::plain(400);
    render_sync_summary(&mut tf.fmt(), &push, false).unwrap();
    let push_output = tf.output();
    assert!(
        push_output.contains("4 kept newer by cloud"),
        "{push_output}"
    );
    assert!(
        push_output.contains("1 rejected by cloud (project_mismatch ×1)"),
        "{push_output}"
    );

    let pull = SyncSummary::pull(&result, false);
    let mut tf = crate::ui::components::test_helpers::TestFormatter::plain(400);
    render_sync_summary(&mut tf.fmt(), &pull, false).unwrap();
    let pull_output = tf.output();
    assert!(
        pull_output.contains("edges 3 deleted, 9 skipped (tombstoned)"),
        "{pull_output}"
    );
}

#[test]
fn sync_summary_separates_lww_skips_from_named_cloud_rejections() {
    let _locale = TestEnvGuard::with_vars(&[("LC_ALL", "C.UTF-8")]);
    let mut backlog = crate::cloud::PushBacklog {
        pending: 4,
        failed: 3,
        ..Default::default()
    };
    backlog
        .rejected_by_reason
        .insert("project_mismatch".to_string(), 2);
    backlog
        .rejected_by_reason
        .insert("revision_conflict".to_string(), 1);
    let summary = SyncSummary::push(
        &crate::cloud::SyncResult {
            batches_run: 1,
            skipped_lww_acked: 7,
            remaining_backlog: backlog,
            ..Default::default()
        },
        crate::cloud::PushScope::All,
        None,
    );
    let mut tf = crate::ui::components::test_helpers::TestFormatter::plain(400);

    render_sync_summary(&mut tf.fmt(), &summary, false).unwrap();

    let output = tf.output();
    assert!(output.contains("7 kept newer by cloud"), "{output}");
    assert!(
        output.contains("3 rejected by cloud (project_mismatch ×2, revision_conflict ×1)"),
        "{output}"
    );
    assert!(output.contains("cas cloud projects"), "{output}");
    assert!(
        !output.contains("rows failed"),
        "every terminal row here has a named reason: {output}"
    );

    for (reason, retry_now) in [
        ("invalid_json_nul", false),
        ("version_gate", false),
        ("unknown_server_reason", false),
        ("timeout", true),
    ] {
        let mut backlog = crate::cloud::PushBacklog {
            pending: 0,
            failed: 1,
            ..Default::default()
        };
        backlog.rejected_by_reason.insert(reason.into(), 1);
        let summary = SyncSummary::push(
            &crate::cloud::SyncResult {
                remaining_backlog: backlog,
                ..Default::default()
            },
            crate::cloud::PushScope::All,
            None,
        );
        let mut tf = crate::ui::components::test_helpers::TestFormatter::plain(400);
        render_sync_summary(&mut tf.fmt(), &summary, false).unwrap();
        let output = tf.output();
        assert_eq!(
            output.contains(" · run cas cloud queue --retry"),
            retry_now,
            "{reason}: blocked-only rejection advice must not prescribe an immediate broad retry: {output}"
        );
        assert!(output.contains(crate::cloud::push_reason_hint(reason)), "{output}");
    }
}

/// Verbose output spends a line per reason so each refusal carries its own
/// remediation, and reports the post-upgrade requeue it performed.
#[test]
fn verbose_push_summary_lists_each_rejection_reason_with_its_remediation() {
    let _locale = TestEnvGuard::with_vars(&[("LC_ALL", "C.UTF-8")]);
    let mut backlog = crate::cloud::PushBacklog {
        pending: 0,
        failed: 1,
        ..Default::default()
    };
    backlog
        .rejected_by_reason
        .insert("scope_mismatch".to_string(), 1);
    let summary = SyncSummary::push(
        &crate::cloud::SyncResult {
            batches_run: 1,
            skipped_lww_acked: 2,
            requeued_after_upgrade: 705,
            remaining_backlog: backlog,
            ..Default::default()
        },
        crate::cloud::PushScope::All,
        None,
    );
    let mut tf = crate::ui::components::test_helpers::TestFormatter::plain(400);

    render_sync_summary(&mut tf.fmt(), &summary, true).unwrap();

    let output = tf.output();
    assert!(output.contains("kept newer by cloud"), "{output}");
    assert!(
        output.contains("requeued after client upgrade: 705"),
        "{output}"
    );
    assert!(
        output.contains("rejected by cloud: 1 row(s) reason=scope_mismatch"),
        "{output}"
    );
    assert!(output.contains("push it from the owning scope"), "{output}");
}

#[test]
fn sync_summary_groups_identical_push_failures_once_with_retry_hint() {
    let mut locale_guard = TestEnvGuard::with_vars(&[("LC_ALL", "C.UTF-8")]);
    let message = "Client version 3.7.7 is below minimum 3.8.0";
    let mut summary = SyncSummary::push(
        &crate::cloud::SyncResult {
            batches_run: 2,
            ..Default::default()
        },
        crate::cloud::PushScope::All,
        None,
    );
    summary.failed = 43;
    summary.failures = (0..43).map(|_| message.to_string()).collect();
    let mut tf = crate::ui::components::test_helpers::TestFormatter::plain(120);

    render_sync_summary(&mut tf.fmt(), &summary, false).unwrap();

    assert_eq!(
        tf.output(),
        "[WARN] Push incomplete · 43 rows failed (Client version 3.7.7 is below minimum 3.8.0) · run cas cloud queue --retry\n"
    );
    locale_guard.set("LC_ALL", "C");
    let mut ascii = crate::ui::components::test_helpers::TestFormatter::plain(400);
    render_sync_summary(&mut ascii.fmt(), &summary, false).unwrap();
    let output = ascii.output();
    assert!(output.contains("[WARN] Push incomplete - 43 rows failed (Client version 3.7.7 is below minimum 3.8.0) - run cas cloud queue --retry"), "{output}");
    assert!(!output.contains('·'), "{output}");
}

#[test]
fn sync_summary_styled_output_uses_formatter_status_color() {
    let _locale = TestEnvGuard::with_vars(&[("LC_ALL", "C.UTF-8")]);
    let summary = SyncSummary::pull(&crate::cloud::SyncResult::default(), false);
    let mut tf = crate::ui::components::test_helpers::TestFormatter::styled(80);

    render_sync_summary(&mut tf.fmt(), &summary, false).unwrap();

    assert!(tf.output().contains('\x1b'));
    assert_eq!(
        tf.output_plain(),
        "✓ Pull complete · nothing newer · personal only\n"
    );
}

#[test]
fn task_transition_receipt_groups_status_changes_by_project_and_source() {
    let result = crate::cloud::SyncResult {
        task_status_transitions: vec![crate::cloud::TaskStatusTransition {
            task_id: "cas-gh451".to_string(),
            project_id: "gabber-studio".to_string(),
            source: "personal_pull".to_string(),
            from: crate::types::TaskStatus::Closed,
            to: crate::types::TaskStatus::Open,
        }],
        ..Default::default()
    };

    assert_eq!(
        task_transition_summary(&result).as_deref(),
        Some(
            "Task status transitions: 1 task(s) — project=gabber-studio source=personal_pull closed→open (1)"
        )
    );
}

#[test]
fn team_pull_task_transition_survives_the_combined_sync_receipt() {
    let transition = |source: &str, folds: &[&str]| crate::cloud::SyncResult {
        task_status_transitions: vec![crate::cloud::TaskStatusTransition {
            task_id: "cas-t1".to_string(),
            project_id: "proj".to_string(),
            source: source.to_string(),
            from: crate::types::TaskStatus::InProgress,
            to: crate::types::TaskStatus::Closed,
        }],
        memory_fold_conflicts: folds.iter().map(|fold| fold.to_string()).collect(),
        ..Default::default()
    };
    // Team-linked sync (empty personal summary) and a combined personal+team pull,
    // each also with a folded memory conflict, whose warning replaces the one-line receipt.
    let mut team_only = SyncSummary::pull(&crate::cloud::SyncResult::default(), true);
    team_only.merge_team_pull(&transition("team_pull", &[]));
    let mut combined = SyncSummary::pull(&transition("personal_pull", &[]), true);
    combined.merge_team_pull(&transition("team_pull", &[]));
    let mut team_only_folded = SyncSummary::pull(&crate::cloud::SyncResult::default(), true);
    team_only_folded.merge_team_pull(&transition("team_pull", &["fold-a"]));
    let mut combined_folded = SyncSummary::pull(&transition("personal_pull", &[]), true);
    combined_folded.merge_team_pull(&transition("team_pull", &["fold-a"]));

    for (summary, sources) in [
        (&team_only, vec!["team_pull"]),
        (&combined, vec!["personal_pull", "team_pull"]),
        (&team_only_folded, vec!["team_pull"]),
        (&combined_folded, vec!["personal_pull", "team_pull"]),
    ] {
        let mut json = Vec::new();
        write_sync_summaries(&mut json, std::slice::from_ref(summary), true, false).unwrap();
        let json = String::from_utf8(json).unwrap();
        let mut tf = crate::ui::components::test_helpers::TestFormatter::plain(200);
        render_sync_summary(&mut tf.fmt(), summary, false).unwrap();
        for source in sources {
            let needle = format!("source={source} in_progress→closed");
            assert!(json.contains(&needle), "json receipt lost {source}: {json}");
            assert!(tf.output().contains(&needle), "human receipt lost {source}");
        }
    }
}

#[test]
fn task_transition_receipt_is_quiet_without_status_changes() {
    assert_eq!(
        task_transition_summary(&crate::cloud::SyncResult::default()),
        None
    );
}

#[test]
fn parse_team_uuid_accepts_canonical() {
    let uuid = parse_team_uuid("550e8400-e29b-41d4-a716-446655440000").unwrap();
    assert_eq!(uuid, "550e8400-e29b-41d4-a716-446655440000");
}

#[test]
fn parse_team_uuid_normalises_uppercase() {
    let uuid = parse_team_uuid("550E8400-E29B-41D4-A716-446655440000").unwrap();
    assert_eq!(uuid, "550e8400-e29b-41d4-a716-446655440000");
}

#[test]
fn parse_team_uuid_rejects_slug() {
    let err = parse_team_uuid("petra-stella").unwrap_err();

    assert!(err.contains("petra-stella"));
}

#[test]
fn parse_team_uuid_rejects_empty() {
    assert!(parse_team_uuid("").is_err());
}

#[test]
fn parse_team_uuid_rejects_too_short() {
    assert!(parse_team_uuid("abc-123").is_err());
}

#[test]
fn parse_team_uuid_rejects_no_hyphen_form() {
    // uuid crate would parse this as a simple form; our length gate
    // rejects it so the stored value never drifts from canonical.
    let err = parse_team_uuid("550e8400e29b41d4a716446655440000").unwrap_err();
}

#[test]
fn parse_team_uuid_rejects_braced_form() {
    let err = parse_team_uuid("{550e8400-e29b-41d4-a716-446655440000}").unwrap_err();
}

#[test]
fn parse_team_uuid_rejects_urn_form() {
    let err = parse_team_uuid("urn:uuid:550e8400-e29b-41d4-a716-446655440000").unwrap_err();
}

fn make_team_info(id: &str, slug: &str, name: &str) -> TeamInfo {
    TeamInfo {
        id: id.to_string(),
        slug: slug.to_string(),
        name: name.to_string(),
        role: "member".to_string(),
    }
}

fn config_with_teams(teams: Vec<TeamInfo>) -> CloudConfig {
    let mut config = CloudConfig::default();
    config.teams = teams;
    config
}

fn cli_json() -> Cli {
    Cli {
        json: true,
        full: false,
        verbose: false,
        command: None,
    }
}

#[test]
fn team_set_resolution_uuid_passthrough() {
    let config = config_with_teams(vec![]);
    let target =
        resolve_team_set_target(Some("550e8400-e29b-41d4-a716-446655440000"), &config, true)
            .unwrap();
    assert_eq!(
        target,
        TeamSetTarget::Uuid("550e8400-e29b-41d4-a716-446655440000".to_string())
    );
}

#[test]
fn team_set_resolution_slug_hit() {
    let team = make_team_info(
        "550e8400-e29b-41d4-a716-446655440000",
        "petra-stella",
        "Petra Stella",
    );
    let config = config_with_teams(vec![team.clone()]);
    let target = resolve_team_set_target(Some("petra-stella"), &config, true).unwrap();
    assert_eq!(
        target,
        TeamSetTarget::CachedTeam {
            query: Some("petra-stella".to_string()),
            team,
        }
    );
}

#[test]
fn team_set_resolution_slug_miss_lists_cached_slugs() {
    let config = config_with_teams(vec![make_team_info(
        "550e8400-e29b-41d4-a716-446655440000",
        "petra-stella",
        "Petra Stella",
    )]);
    let err = resolve_team_set_target(Some("missing-team"), &config, true)
        .unwrap_err()
        .to_string();
    assert!(err.contains("missing-team"));
    assert!(err.contains("petra-stella"));
}

#[test]
fn team_set_resolution_zero_arg_single_team() {
    let team = make_team_info(
        "550e8400-e29b-41d4-a716-446655440000",
        "petra-stella",
        "Petra Stella",
    );
    let config = config_with_teams(vec![team.clone()]);
    let target = resolve_team_set_target(None, &config, true).unwrap();
    assert_eq!(target, TeamSetTarget::CachedTeam { query: None, team });
}

#[test]
fn team_set_resolution_zero_arg_multi_team_errors_with_options() {
    let config = config_with_teams(vec![
        make_team_info(
            "550e8400-e29b-41d4-a716-446655440000",
            "petra-stella",
            "Petra Stella",
        ),
        make_team_info(
            "650e8400-e29b-41d4-a716-446655440000",
            "ozer-health",
            "Ozer Health",
        ),
    ]);
    let err = resolve_team_set_target(None, &config, true)
        .unwrap_err()
        .to_string();

    assert!(err.contains("petra-stella"));
    assert!(err.contains("ozer-health"));
}

#[test]
fn team_set_resolution_empty_cache_errors_with_login_hint() {
    let config = config_with_teams(vec![]);
    let err = resolve_team_set_target(None, &config, true)
        .unwrap_err()
        .to_string();
}

#[test]
fn login_team_selection_activates_the_single_cached_team() {
    let team = make_team_info(
        "550e8400-e29b-41d4-a716-446655440000",
        "petra-stella",
        "Petra Stella",
    );
    let user_config = config_with_teams(vec![team.clone()]);
    let mut project_config = CloudConfig::default();

    let outcome = select_cached_team_after_login(&mut project_config, &user_config);

    assert_eq!(outcome, LoginTeamSelection::Activated(team.clone()));
    assert_eq!(project_config.team_id.as_deref(), Some(team.id.as_str()));
    assert_eq!(
        project_config.team_slug.as_deref(),
        Some(team.slug.as_str())
    );
}

#[test]
fn login_team_selection_keeps_existing_team_for_zero_or_many_memberships() {
    let mut project_config = CloudConfig::default();
    project_config.set_team("existing-team", "existing-slug");

    assert_eq!(
        select_cached_team_after_login(&mut project_config, &config_with_teams(vec![])),
        LoginTeamSelection::NoMembership
    );
    assert_eq!(project_config.team_id.as_deref(), Some("existing-team"));

    let many = config_with_teams(vec![
        make_team_info("team-one", "one", "Team One"),
        make_team_info("team-two", "two", "Team Two"),
    ]);
    assert_eq!(
        select_cached_team_after_login(&mut project_config, &many),
        LoginTeamSelection::MultipleMemberships
    );
    assert_eq!(project_config.team_id.as_deref(), Some("existing-team"));
    assert_eq!(project_config.team_slug.as_deref(), Some("existing-slug"));
}

#[test]
fn team_auto_on_writes_true_and_resolves_effective_team() {
    let mut _guard = TestEnvGuard::new();
    let project = TempDir::new().unwrap();
    let user = TempDir::new().unwrap();

    let project_cfg = CloudConfig::default();
    project_cfg.save_to_cas_dir(project.path()).unwrap();

    let mut user_cfg = CloudConfig::default();
    user_cfg.default_team_id = Some("team-1".to_string());
    user_cfg.teams = vec![make_team_info("team-1", "petra-stella", "Petra Stella")];
    user_cfg.save_to_cas_dir(user.path()).unwrap();

    let user_cloud_json = user.path().join("cloud.json");
    _guard.set("CAS_USER_CLOUD_JSON", &user_cloud_json);
    execute_team_auto(&CloudTeamAutoCommands::On, &cli_json(), project.path()).unwrap();
    let saved = CloudConfig::load_from_cas_dir(project.path()).unwrap();
    assert_eq!(saved.team_auto_promote, Some(true));
    assert_eq!(
        saved
            .active_team_id_with_user_config(Some(&user_cfg))
            .as_deref(),
        Some("team-1")
    );
    _guard.remove("CAS_USER_CLOUD_JSON");
}

#[test]
fn team_auto_off_writes_false_kill_switch() {
    let _guard = TestEnvGuard::new();
    let project = TempDir::new().unwrap();
    let mut project_cfg = CloudConfig::default();
    project_cfg.set_team("team-1", "petra-stella");
    project_cfg.team_auto_promote = Some(true);
    project_cfg.save_to_cas_dir(project.path()).unwrap();

    execute_team_auto(&CloudTeamAutoCommands::Off, &cli_json(), project.path()).unwrap();
    let saved = CloudConfig::load_from_cas_dir(project.path()).unwrap();
    assert_eq!(saved.team_auto_promote, Some(false));
    assert_eq!(saved.active_team_id_with_user_config(None), None);
}

#[test]
fn team_auto_clear_writes_none() {
    let _guard = TestEnvGuard::new();
    let project = TempDir::new().unwrap();
    let mut project_cfg = CloudConfig::default();
    project_cfg.team_auto_promote = Some(false);
    project_cfg.save_to_cas_dir(project.path()).unwrap();

    execute_team_auto(&CloudTeamAutoCommands::Clear, &cli_json(), project.path()).unwrap();
    let saved = CloudConfig::load_from_cas_dir(project.path()).unwrap();
    assert_eq!(saved.team_auto_promote, None);
}

#[test]
fn find_team_display_prefers_project_slug_for_direct_team_match() {
    let mut project = CloudConfig::default();
    project.set_team("team-1", "project-slug");
    let user = config_with_teams(vec![make_team_info(
        "team-1",
        "user-cache-slug",
        "User Cache Name",
    )]);

    let (slug, name) = find_team_display("team-1", &project, &user);
    assert_eq!(slug, Some("project-slug"));
    assert_eq!(name, None);
}

// These probe_membership tests use `tokio::task::spawn_blocking` to call
// the synchronous `ureq`-based `probe_team_membership` from inside
// `#[tokio::test]` (which runs on a current-thread runtime). `wiremock`
// binds the MockServer on the test's tokio runtime; the blocking call
// executes on tokio's separate blocking pool. `await`-ing the join
// handle drives the runtime so the mock can serve the request — if you
// ever replace this pattern, be sure the HTTP call still has a live
// runtime to answer it on the other side.
#[tokio::test]
async fn probe_membership_returns_member_on_200() {
    let server = MockServer::start().await;
    let uuid = "550e8400-e29b-41d4-a716-446655440000";
    Mock::given(method("GET"))
        .and(path(format!("/api/teams/{uuid}/projects")))
        .and(header("Authorization", "Bearer test-token"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({ "projects": [] })),
        )
        .mount(&server)
        .await;
    let endpoint = server.uri();

    let outcome = tokio::task::spawn_blocking(move || {
        probe_team_membership(&endpoint, "test-token", uuid)
    })
    .await
    .unwrap();

    assert_eq!(outcome, TeamProbeOutcome::Member);
}

#[tokio::test]
async fn probe_membership_returns_unauthorized_on_401() {
    let server = MockServer::start().await;
    let uuid = "550e8400-e29b-41d4-a716-446655440000";
    Mock::given(method("GET"))
        .and(path(format!("/api/teams/{uuid}/projects")))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    let endpoint = server.uri();

    let outcome = tokio::task::spawn_blocking(move || {
        probe_team_membership(&endpoint, "bad-token", uuid)
    })
    .await
    .unwrap();

    assert_eq!(outcome, TeamProbeOutcome::Unauthorized);
}

#[tokio::test]
async fn probe_membership_returns_not_a_member_on_403() {
    let server = MockServer::start().await;
    let uuid = "550e8400-e29b-41d4-a716-446655440000";
    Mock::given(method("GET"))
        .and(path(format!("/api/teams/{uuid}/projects")))
        .respond_with(ResponseTemplate::new(403))
        .mount(&server)
        .await;
    let endpoint = server.uri();

    let outcome = tokio::task::spawn_blocking(move || {
        probe_team_membership(&endpoint, "test-token", uuid)
    })
    .await
    .unwrap();

    assert_eq!(outcome, TeamProbeOutcome::NotAMember);
}

#[tokio::test]
async fn probe_membership_returns_not_found_on_404() {
    let server = MockServer::start().await;
    let uuid = "00000000-0000-0000-0000-000000000000";
    Mock::given(method("GET"))
        .and(path(format!("/api/teams/{uuid}/projects")))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    let endpoint = server.uri();

    let outcome = tokio::task::spawn_blocking(move || {
        probe_team_membership(&endpoint, "test-token", uuid)
    })
    .await
    .unwrap();

    assert_eq!(outcome, TeamProbeOutcome::NotFound);
}

#[tokio::test]
async fn probe_membership_returns_error_on_500() {
    let server = MockServer::start().await;
    let uuid = "550e8400-e29b-41d4-a716-446655440000";
    Mock::given(method("GET"))
        .and(path(format!("/api/teams/{uuid}/projects")))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    let endpoint = server.uri();

    let outcome = tokio::task::spawn_blocking(move || {
        probe_team_membership(&endpoint, "test-token", uuid)
    })
    .await
    .unwrap();

    match outcome {
        TeamProbeOutcome::Error(msg) => assert_eq!(msg, "unexpected HTTP 500"),
        other => panic!("expected Error, got {other:?}"),
    }
}

#[tokio::test]
async fn probe_membership_returns_error_on_network_failure() {
    // Port 1 is never open on a normal machine; ureq will fail with a
    // transport error. We don't pin the exact wording because ureq's
    // Display differs across platforms, but the prefix is ours.
    let endpoint = "http://127.0.0.1:1".to_string();
    let uuid = "550e8400-e29b-41d4-a716-446655440000";

    let outcome = tokio::task::spawn_blocking(move || {
        probe_team_membership(&endpoint, "test-token", uuid)
    })
    .await
    .unwrap();

    match outcome {
        TeamProbeOutcome::Error(msg) => {
            assert!(
                msg.starts_with("network error:"),
                "expected `network error: ...`, got: {msg}"
            );
        }
        other => panic!("expected Error, got {other:?}"),
    }
}


fn make_project(canonical_id: &str, memory_count: u32) -> crate::cloud::TeamProject {
    crate::cloud::TeamProject {
        id: format!("id-{canonical_id}"),
        canonical_id: canonical_id.to_string(),
        name: canonical_id.to_string(),
        contributor_count: 1,
        memory_count,
    }
}

#[test]
fn bucket_ambiguity_warns_when_resolved_is_underpopulated() {
    // Scenario from the ozer bug: git-remote slug has 666 memories while
    // the short-name bucket has 19 285. 666 / 19285 ≈ 3.4 % → warn.
    let projects = vec![
        make_project("github.com/Richards-LLC/ozer-health", 666),
        make_project("ozer", 19_285),
    ];
    let result = check_bucket_ambiguity("github.com/Richards-LLC/ozer-health", &projects);
    let (richer_id, resolved_count, richer_count) =
        result.expect("should warn when resolved bucket is < 10% of richest");
    assert_eq!(richer_id, "ozer");
    assert_eq!(resolved_count, 666);
    assert_eq!(richer_count, 19_285);
}

#[test]
fn bucket_ambiguity_no_warn_when_resolved_is_richest() {
    // The resolved bucket IS the richest — no warning.
    let projects = vec![
        make_project("cas-src", 5_000),
        make_project("github.com/foo/cas-src", 10),
    ];
    assert!(
        check_bucket_ambiguity("cas-src", &projects).is_none(),
        "should not warn when resolved bucket is richest"
    );
}

#[test]
fn bucket_ambiguity_no_warn_when_resolved_not_in_list() {
    // If the resolved canonical_id isn't in the team projects list yet
    // (brand-new project that hasn't synced), skip the warning.
    let projects = vec![make_project("other-project", 10_000)];
    assert!(
        check_bucket_ambiguity("new-project", &projects).is_none(),
        "should not warn when resolved id is absent from project list"
    );
}

#[test]
fn bucket_ambiguity_matches_project_aliases_case_insensitively() {
    let projects = vec![
        make_project("https://GitHub.com/Richards-LLC/gabber-studio.git", 20),
        make_project("other-project", 1_000),
    ];

    let result = check_bucket_ambiguity("gabber-studio", &projects);
    let (richer_id, resolved_count, richer_count) =
        result.expect("remote project alias must match the resolved slug");
    assert_eq!(richer_id, "other-project");
    assert_eq!(resolved_count, 20);
    assert_eq!(richer_count, 1_000);
}

#[test]
fn bucket_ambiguity_no_warn_when_richest_below_threshold() {
    // All projects are small; the 50-memory guard suppresses the warning
    // so new teams don't see noise on early setup.
    let projects = vec![make_project("slug-a", 5), make_project("slug-b", 40)];
    assert!(
        check_bucket_ambiguity("slug-a", &projects).is_none(),
        "should not warn when richest other project is < 50 memories"
    );
}

#[test]
fn bucket_ambiguity_no_warn_at_10_pct_boundary() {
    // resolved = 10, richest = 100. 10/100 = 10%. The check is
    // `resolved * 10 < richest`, i.e. `100 < 100` = false → no warn.
    let projects = vec![
        make_project("slug-small", 10),
        make_project("slug-big", 100),
    ];
    assert!(
        check_bucket_ambiguity("slug-small", &projects).is_none(),
        "should not warn at exactly the 10% boundary"
    );
}

#[test]
fn bucket_ambiguity_warns_just_below_10_pct_boundary() {
    // resolved = 9, richest = 100. 9 * 10 = 90 < 100 → warn.
    let projects = vec![make_project("slug-small", 9), make_project("slug-big", 100)];
    assert!(
        check_bucket_ambiguity("slug-small", &projects).is_some(),
        "should warn when resolved count * 10 < richest count"
    );
}
