use std::sync::Arc;
use std::time::Duration;

use super::team_task_fixture;
use crate::SyncQueue;
use crate::syncer::*;
use crate::types::TaskStatus;

/// cas-9b5d: one automatic daemon sync (`sync_with_sessions`) against a mock
/// cloud, for a store that is personal, team-linked, or team-only. Returns the
/// requests per endpoint, the queue and the sync result.
async fn cas_9b5d_daemon_sync(
    team_id: Option<&str>,
    team_only: bool,
) -> (
    std::collections::BTreeMap<&'static str, usize>,
    tempfile::TempDir,
    Arc<SyncQueue>,
    SyncResult,
) {
    use crate::{CloudConfig, EntityType, SyncOperation};
    use crate::store::{
        open_commit_link_store, open_event_store, open_file_change_store, open_prompt_store,
        open_rule_store_local, open_skill_store_local, open_spec_store, open_store_local,
        open_task_store_local,
    };
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/sync/push"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "tasks": {"inserted": 1, "updated": 0, "skipped": 0}
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(crate::syncer::pull::PULL_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": [], "tasks": [], "rules": [], "skills": [],
            "pulled_at": "2026-10-16T12:00:00Z",
        })))
        .mount(&server)
        .await;
    if let Some(team_id) = team_id {
        Mock::given(method("GET"))
            .and(path(format!("/api/teams/{team_id}/sync/pull")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "entries": [], "tasks": [], "rules": [], "skills": [],
                "task_dependencies": [],
                "pulled_at": "2026-10-16T12:00:00Z",
                "team_id": team_id,
                "status": "ok",
            })))
            .mount(&server)
            .await;
    }

    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    let store = open_store_local(temp.path()).unwrap();
    let task_store = open_task_store_local(temp.path()).unwrap();
    let rule_store = open_rule_store_local(temp.path()).unwrap();
    let skill_store = open_skill_store_local(temp.path()).unwrap();
    let spec_store = open_spec_store(temp.path()).unwrap();
    let event_store = open_event_store(temp.path()).unwrap();
    let prompt_store = open_prompt_store(temp.path()).unwrap();
    let file_change_store = open_file_change_store(temp.path()).unwrap();
    let commit_link_store = open_commit_link_store(temp.path()).unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    queue
        .enqueue(
            EntityType::Task,
            "personal-row",
            SyncOperation::Upsert,
            Some(r#"{"id":"personal-row","title":"personal-row","origin_project":"p"}"#),
        )
        .unwrap();
    // petra-stella-cloud's frozen personal watermark (cas-59d9 preflight).
    queue
        .set_metadata("last_pull_at", "2026-10-02T14:27:08.386Z")
        .unwrap();
    if let Some(team_id) = team_id {
        // gabber-studio's stuck team watermark (cas-59d9 preflight).
        queue
            .set_metadata(
                &format!("last_team_pull_at_{team_id}_p"),
                "2026-10-15T21:52:10.801Z",
            )
            .unwrap();
    }

    let syncer = CloudSyncer::new_for_project(
        queue.clone(),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".into()),
            team_id: team_id.map(str::to_string),
            team_only,
            ..Default::default()
        },
        CloudSyncerConfig::default(),
        "p".into(),
        temp.path(),
    );
    let result = syncer
        .sync_with_sessions(
            store.as_ref(),
            task_store.as_ref(),
            rule_store.as_ref(),
            skill_store.as_ref(),
            spec_store.as_ref(),
            event_store.as_ref(),
            prompt_store.as_ref(),
            file_change_store.as_ref(),
            commit_link_store.as_ref(),
            &[],
        )
        .unwrap();

    let mut calls = std::collections::BTreeMap::new();
    for request in server.received_requests().await.unwrap() {
        let key = match (request.method.as_str(), request.url.path()) {
            ("POST", "/api/sync/push") => "personal_push",
            ("GET", crate::syncer::pull::PULL_PATH) => "personal_pull",
            ("GET", p) if p.ends_with("/sync/pull") => "team_pull",
            ("POST", p) if p.ends_with("/sync/push") => "team_push",
            _ => "other",
        };
        *calls.entry(key).or_default() += 1;
    }
    (calls, temp, queue, result)
}

/// cas-9b5d: prowl's team-linked stores (team_id set, team_only off) pushed
/// personal rows the cloud refused as team_owned_project every daemon tick,
/// and never pulled team scope, so gabber-studio's team watermark stayed at
/// a manual sync from the day before. The daemon must follow cas-421e: team
/// scope only, personal rows left queued and untouched.
#[tokio::test]
async fn cas_9b5d_team_linked_daemon_sync_uses_team_scope_only() {
    let (calls, _temp, queue, result) = cas_9b5d_daemon_sync(Some("team-1"), false).await;

    assert_eq!(calls.get("personal_push"), None, "{calls:?}");
    assert_eq!(calls.get("personal_pull"), None, "{calls:?}");
    assert!(calls.get("team_pull").is_some_and(|n| *n >= 1), "{calls:?}");
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(
        queue
            .get_metadata("last_team_pull_at_team-1_p")
            .unwrap()
            .as_deref(),
        Some("2026-10-16T12:00:00Z"),
        "the team watermark advances"
    );
    assert_eq!(
        queue.get_metadata("last_pull_at").unwrap().as_deref(),
        Some("2026-10-02T14:27:08.386Z"),
        "the personal watermark is untouched"
    );
    let rows = queue.list_all(10).unwrap();
    assert_eq!(rows.len(), 1, "the personal row stays queued");
    assert_eq!(rows[0].entity_id, "personal-row");
    assert_eq!(rows[0].team_id.as_deref().unwrap_or(""), "");
    assert_eq!(rows[0].retry_count, 0);
    assert_eq!(rows[0].last_error, None);
}

/// cas-9b5d control: team-only stores already synced in team scope.
#[tokio::test]
async fn cas_9b5d_team_only_daemon_sync_stays_team_scoped() {
    let (calls, _temp, queue, result) = cas_9b5d_daemon_sync(Some("team-1"), true).await;

    assert_eq!(calls.get("personal_push"), None, "{calls:?}");
    assert_eq!(calls.get("personal_pull"), None, "{calls:?}");
    assert!(calls.get("team_pull").is_some_and(|n| *n >= 1), "{calls:?}");
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(
        queue.personal_row_count().unwrap(),
        1,
        "team-only routing cannot erase unacknowledged personal transport"
    );
    assert_eq!(
        queue
            .get_metadata("last_team_pull_at_team-1_p")
            .unwrap()
            .as_deref(),
        Some("2026-10-16T12:00:00Z")
    );
}

/// cas-9b5d control: a personal store keeps its personal push and pull.
#[tokio::test]
async fn cas_9b5d_personal_daemon_sync_is_unchanged() {
    let (calls, _temp, queue, result) = cas_9b5d_daemon_sync(None, false).await;

    assert_eq!(calls.get("personal_push"), Some(&1), "{calls:?}");
    assert_eq!(calls.get("personal_pull"), Some(&1), "{calls:?}");
    assert_eq!(calls.get("team_pull"), None, "{calls:?}");
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(result.pushed_tasks, 1);
    assert!(queue.list_all(10).unwrap().is_empty());
    assert_eq!(
        queue.get_metadata("last_pull_at").unwrap().as_deref(),
        Some("2026-10-16T12:00:00Z")
    );
}

/// cas-581f: another process holding the write lock past the queue
/// connection's own busy wait failed the whole team pull on its first
/// occurrence ("database is locked") while the CLI exited 0. The pull retries.
#[tokio::test]
async fn team_pull_survives_a_write_lock_held_past_the_busy_wait_cas_581f() {
    use crate::{CloudConfig, CloudSyncer, CloudSyncerConfig};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (project, team) = ("busy-pull-project", "busy-pull-team");
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    std::fs::write(root.join("config.toml"), format!("[project]\ncanonical_id = \"{project}\"\n")).unwrap();
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    let queue = Arc::new(SyncQueue::open(&root).unwrap());
    queue.init().unwrap();

    // A foreign row is parked through the queue connection's write path.
    let foreign = team_task_fixture("cas-busy-foreign", TaskStatus::Open, "another-project", "another-project", chrono::Utc::now());
    let server = MockServer::start().await;
    Mock::given(method("GET")).and(path(format!("/api/teams/{team}/sync/pull")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "tasks": [foreign], "task_dependencies": [], "team_id": team,
            "pulled_at": "2026-11-22T23:00:00Z", "status": "ok"
        }))).mount(&server).await;
    let syncer = CloudSyncer::new_for_project(Arc::clone(&queue), CloudConfig {
        endpoint: server.uri(), token: Some("test-token".into()), ..Default::default()
    }, CloudSyncerConfig::default(), project.into(), &root);

    // Open every store first: opening one can write, and must not meet the lock.
    let (entries, rules, skills) = (
        crate::store::open_store_local(&root).unwrap(),
        crate::store::open_rule_store_local(&root).unwrap(),
        crate::store::open_skill_store_local(&root).unwrap(),
    );
    let holder = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    holder.execute_batch("BEGIN IMMEDIATE").unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(5_500));
        holder.execute_batch("COMMIT").unwrap();
    });

    let pulled = syncer.pull_team(team, project, &*entries, &*tasks, &*rules, &*skills);
    release.join().unwrap();

    let pulled = pulled.expect("a lock held past one busy wait must not fail the pull");
    assert!(pulled.errors.is_empty(), "{:?}", pulled.errors);
    assert!(queue.list_conflicts(10).unwrap().iter().any(|row| row.entity_id == "cas-busy-foreign"),
        "foreign row was not parked after the retry");
}

/// cas-4b3a2: a pulled row whose local write failed was an anonymous error, and
/// the saved position moved past it. The position still moves; the row must be
/// named and kept once in the conflict journal, and never applied from there.
async fn unsaved_pulled_rows_are_reported(team: bool) {
    use crate::store::{
        open_commit_link_store, open_event_store, open_file_change_store, open_prompt_store,
        open_rule_store_local, open_skill_store_local, open_spec_store, open_store_local,
        open_task_store_local,
    };
    use crate::types::{Entry, Rule, Skill};
    use crate::{CloudConfig, CloudSyncer, CloudSyncerConfig};
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const PROJECT: &str = "unsaved-rows";
    const TEAM: &str = "team-1";
    const PULLED_AT: &str = "2026-12-01T12:10:00Z";
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let owned = |mut row: serde_json::Value| {
        row["project_id"] = serde_json::json!(PROJECT);
        row["origin_project"] = serde_json::json!(PROJECT);
        row
    };
    let entry = owned(serde_json::to_value(Entry::new("mem-lost".into(), "memory".into())).unwrap());
    let rule = owned(serde_json::to_value(Rule::new("rule-901".into(), "rule".into())).unwrap());
    let skill = owned(serde_json::to_value(Skill::new("skill-lost".into(), "skill".into())).unwrap());
    let task = |id: &str| team_task_fixture(id, TaskStatus::Open, PROJECT, PROJECT, chrono::Utc::now());
    let (lost_task, good_task) = (task("cas-lost"), task("cas-good"));
    let lost = [&entry, &lost_task, &rule, &skill].map(|row| (row["id"].as_str().unwrap().to_owned(), row.clone()));

    // Cloud sends the rows to a pull without `since`, and nothing after that.
    let server = MockServer::start().await;
    Mock::given(method("GET")).respond_with(move |request: &wiremock::Request| {
        if !request.url.path().ends_with("/sync/pull") {
            return ResponseTemplate::new(404);
        }
        let mut body = serde_json::json!({ "team_id": TEAM, "status": "ok", "pulled_at": PULLED_AT });
        if !request.url.query_pairs().any(|(key, _)| key == "since") {
            body["entries"] = serde_json::json!([entry]);
            body["tasks"] = serde_json::json!([lost_task, good_task]);
            body["rules"] = serde_json::json!([rule]);
            body["skills"] = serde_json::json!([skill]);
        }
        ResponseTemplate::new(200).set_body_json(body)
    }).mount(&server).await;

    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    std::fs::write(root.join("config.toml"), format!("[project]\ncanonical_id = \"{PROJECT}\"\n")).unwrap();
    let queue = Arc::new(SyncQueue::open(&root).unwrap());
    queue.init().unwrap();
    let syncer = CloudSyncer::new_for_project(Arc::clone(&queue), CloudConfig {
        endpoint: server.uri(), token: Some("test-token".into()), ..Default::default()
    }, CloudSyncerConfig::default(), PROJECT.into(), &root);
    let (entries, tasks) = (open_store_local(&root).unwrap(), open_task_store_local(&root).unwrap());
    let (rules, skills) = (open_rule_store_local(&root).unwrap(), open_skill_store_local(&root).unwrap());
    let pull = || if team {
        syncer.pull_team(TEAM, PROJECT, &*entries, &*tasks, &*rules, &*skills)
    } else {
        syncer.pull(&*entries, &*tasks, &*rules, &*skills,
            &*open_spec_store(&root).unwrap(), &*open_event_store(&root).unwrap(),
            &*open_prompt_store(&root).unwrap(), &*open_file_change_store(&root).unwrap(),
            &*open_commit_link_store(&root).unwrap())
    }.unwrap();
    let key = if team { format!("last_team_pull_at_{TEAM}_{PROJECT}") } else { "last_pull_at".into() };
    let saved = || [
        entries.get("mem-lost").is_ok(), tasks.get("cas-lost").is_ok(),
        rules.get("rule-901").is_ok(), skills.get("skill-lost").is_ok(),
    ];
    let journaled = || {
        let mut rows: Vec<_> = queue.list_conflicts(50).unwrap().into_iter()
            .filter(|row| row.strategy == "pull_row_not_saved")
            .map(|row| (row.entity_id, serde_json::from_str::<serde_json::Value>(&row.discarded_row_json).unwrap()))
            .collect();
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        rows
    };
    let mut expected = lost.to_vec();
    expected.sort_by(|a, b| a.0.cmp(&b.0));

    let faults = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    for (table, id) in [("entries", "mem-lost"), ("tasks", "cas-lost"), ("rules", "rule-901"), ("skills", "skill-lost")] {
        faults.execute_batch(&format!(
            "CREATE TRIGGER fault_{table} BEFORE INSERT ON {table} WHEN NEW.id = '{id}'
             BEGIN SELECT RAISE(ABORT, 'injected'); END;"
        )).unwrap();
    }

    // The same rows fail twice: the second read stands in for `pull --full`.
    for _ in 0..2 {
        queue.delete_metadata(&key).unwrap();
        let reported = pull().errors;
        for (id, _) in &lost {
            assert_eq!(reported.iter().filter(|line| line.contains(id.as_str())).count(), 1, "{id}: {reported:?}");
        }
        assert!(tasks.get("cas-good").is_ok(), "a failed row must not hold back the others");
        assert_eq!(queue.get_metadata(&key).unwrap().as_deref(), Some(PULLED_AT));
        assert_eq!(journaled(), expected);
    }

    for table in ["entries", "tasks", "rules", "skills"] {
        faults.execute_batch(&format!("DROP TRIGGER fault_{table};")).unwrap();
    }
    assert_eq!(pull().errors, Vec::<String>::new());
    assert_eq!(saved(), [false; 4], "a journaled row must not be applied");

    // What the reported advice does: clear the position and read everything.
    queue.delete_metadata(&key).unwrap();
    assert_eq!(pull().errors, Vec::<String>::new());
    assert_eq!(saved(), [true; 4]);
}

#[tokio::test]
async fn personal_pull_reports_unsaved_rows_cas_4b3a2() {
    unsaved_pulled_rows_are_reported(false).await;
}

#[tokio::test]
async fn team_pull_reports_unsaved_rows_cas_4b3a2() {
    unsaved_pulled_rows_are_reported(true).await;
}

/// The row reached the store and only a later sync step failed, so the error
/// is reported but no conflict record may claim the row was lost.
#[test]
fn committed_row_is_not_recorded_as_unsaved_cas_4b3a2() {
    let temp = tempfile::tempdir().unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    let syncer = CloudSyncer::new(Arc::clone(&queue), crate::CloudConfig::default(), CloudSyncerConfig::default());
    let degraded = crate::error::CasError::StoreErr(cas_store::StoreError::SyncDegradedAfterCommit {
        entity_type: "task".into(), entity_id: "cas-saved".into(), operation: "update".into(), reason: "queue".into(),
    });
    let mut result = SyncResult::default();
    syncer.report_unsaved_row(crate::EntityType::Task, &serde_json::json!({"id": "cas-saved"}), &degraded, &mut result);
    assert_eq!(result.errors.len(), 1);
    assert!(queue.list_conflicts(1).unwrap().is_empty());
}
