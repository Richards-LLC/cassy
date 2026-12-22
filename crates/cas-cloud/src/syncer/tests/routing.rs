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

/// Takes a `QA-RECEIPT` note as the production hook does, and fails the first
/// import for each task, after its row was written.
#[derive(Default)]
struct ProofsFailOnce {
    failed: std::sync::Mutex<Vec<String>>,
    restored: std::sync::Mutex<Vec<String>>,
}

impl crate::syncer::pull::PullHooks for ProofsFailOnce {
    fn take_task_proofs(&self, task: &mut crate::types::Task) -> crate::syncer::pull::TaskProofs {
        let taken = task.notes == "QA-RECEIPT";
        if taken {
            task.notes.clear();
        }
        crate::syncer::pull::TaskProofs {
            qa_receipts: taken.then(|| "QA-RECEIPT".to_string()).into_iter().collect(),
            ..Default::default()
        }
    }

    fn restore_task_qa(
        &self,
        _root: Option<&std::path::Path>,
        _store: &dyn crate::store::TaskStore,
        _local: &crate::types::Task,
        remote: &crate::types::Task,
        receipts: &[String],
    ) -> Result<(), crate::error::CasError> {
        if receipts.is_empty() {
            return Ok(());
        }
        let mut failed = self.failed.lock().unwrap();
        if !failed.contains(&remote.id) {
            failed.push(remote.id.clone());
            return Err(crate::error::CasError::Other("QA snapshot import failed".into()));
        }
        self.restored.lock().unwrap().push(remote.id.clone());
        Ok(())
    }
}

/// cas-4b3a2: a local write that failed during a pull was counted as an error
/// while the saved position moved past its row, so an ordinary incremental
/// pull never saw it again. The mock Cloud honors `since`, and each pull
/// reopens every store the way a restarted process does. One fault clears; the
/// other never does and must neither stall sync nor be retried forever.
async fn retry_after_failed_local_write(team: bool) {
    use crate::store::{
        open_commit_link_store, open_event_store, open_file_change_store, open_prompt_store,
        open_rule_store_local, open_skill_store_local, open_spec_store, open_store_local,
        open_task_store_local,
    };
    use crate::{CloudConfig, CloudSyncer, CloudSyncerConfig};
    use crate::types::{Dependency, DependencyType, Event, EventEntityType, EventType};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const PROJECT: &str = "partial-pull";
    const TEAM: &str = "team-1";
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let at = |minute: u32| format!("2026-12-01T12:{minute:02}:00Z");

    let row = |id: &str, title: &str| {
        let mut row = team_task_fixture(id, TaskStatus::Open, PROJECT, PROJECT, at(5).parse().unwrap());
        row["title"] = serde_json::json!(title);
        row
    };
    let mut event = serde_json::to_value(Event::new(
        EventType::TaskCreated, EventEntityType::Task, "cas-good", "created",
    )).unwrap();
    event["project_id"] = serde_json::json!(PROJECT);
    let with_receipt = |mut row: serde_json::Value| {
        row["notes"] = serde_json::json!("QA-RECEIPT");
        row
    };
    let mut newer = row("cas-newer", "second version");
    newer["updated_at"] = serde_json::json!(at(10));
    let rows = vec![
        with_receipt(row("cas-good", "applies")),
        with_receipt(row("cas-newer", "first version")),
        row("cas-from", "edge source"),
        row("cas-fault", "storage fails once"),
        row("cas-reject", "always refused"),
        row("cas-kept", "stale reopen"),
        row("cas-hidden", "quarantined"),
    ];
    let edge = |to: &str, deleted: bool| serde_json::json!({
        "id": format!("cas-from:{to}:blocks"), "from_id": "cas-from", "to_id": to,
        "dep_type": "blocks", "created_at": at(1), "deleted": deleted,
        "deleted_at": deleted.then(|| at(4)), "origin_project": PROJECT, "project_id": PROJECT,
    });
    let changed_edges = vec![edge("cas-good", true), edge("cas-kept", false), edge("cas-newer", false), edge("cas-fault", false)];
    let mut newer_edge = edge("cas-fault", false);
    newer_edge["id"] = serde_json::json!("cas-from:cas-fault:related");
    newer_edge["dep_type"] = serde_json::json!("related");
    newer_edge["created_at"] = serde_json::json!(at(10));
    let pulls = Arc::new(AtomicUsize::new(0));
    let server = MockServer::start().await;
    let served = Arc::clone(&pulls);
    Mock::given(method("GET")).respond_with(move |request: &wiremock::Request| {
        if !request.url.path().ends_with("/sync/pull") {
            return ResponseTemplate::new(404);
        }
        let query: std::collections::HashMap<_, _> = request.url.query_pairs().into_owned().collect();
        let changed = query.get("since").is_none_or(|since| since.as_str() < "2026-12-01T12:05:00Z");
        let (tasks, events, edges) = if changed {
            (rows.clone(), vec![event.clone()], changed_edges.clone())
        } else if query.get("since").is_some_and(|since| since == "2026-12-01T12:10:00Z") {
            (vec![newer.clone()], vec![], vec![newer_edge.clone()])
        } else {
            (vec![], vec![], vec![])
        };
        // A `types=` read is the dependency snapshot, not a pull.
        let minute = 10 + if query.contains_key("types") { 0 } else { served.fetch_add(1, Ordering::SeqCst) };
        ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "tasks": tasks, "events": events, "task_dependencies": edges,
            "team_id": TEAM, "status": "ok",
            "pulled_at": format!("2026-12-01T12:{minute:02}:00Z"),
        }))
    }).mount(&server).await;

    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    std::fs::write(root.join("config.toml"), format!("[project]\ncanonical_id = \"{PROJECT}\"\n")).unwrap();
    let key = if team { format!("last_team_pull_at_{TEAM}_{PROJECT}") } else { "last_pull_at".into() };
    let hooks: &'static ProofsFailOnce = Box::leak(Box::default());
    let try_pull = || {
        let queue = Arc::new(SyncQueue::open(&root).unwrap());
        queue.init().unwrap();
        let syncer = CloudSyncer::new_with_pull_hooks(Arc::clone(&queue), CloudConfig {
            endpoint: server.uri(), token: Some("test-token".into()), ..Default::default()
        }, CloudSyncerConfig::default(), Some((PROJECT.into(), &root)), hooks);
        let (entries, tasks) = (open_store_local(&root).unwrap(), open_task_store_local(&root).unwrap());
        let (rules, skills) = (open_rule_store_local(&root).unwrap(), open_skill_store_local(&root).unwrap());
        let result = if team {
            syncer.pull_team(TEAM, PROJECT, &*entries, &*tasks, &*rules, &*skills)
        } else {
            syncer.pull(&*entries, &*tasks, &*rules, &*skills,
                &*open_spec_store(&root).unwrap(), &*open_event_store(&root).unwrap(),
                &*open_prompt_store(&root).unwrap(), &*open_file_change_store(&root).unwrap(),
                &*open_commit_link_store(&root).unwrap())
        };
        result.map(|result| (result, queue.get_metadata(&key).unwrap()))
    };
    let pull = || try_pull().unwrap();

    let tasks = open_task_store_local(&root).unwrap();
    open_event_store(&root).unwrap();
    let queue = SyncQueue::open(&root).unwrap();
    queue.init().unwrap();
    queue.set_metadata(&key, &at(0)).unwrap();
    queue.quarantine_row("task", "cas-hidden", "test").unwrap();
    // Already reconsidered, so the team pull is an ordinary incremental one.
    queue.set_metadata(&format!("team_pull_quarantine_reconsidered_v1_{TEAM}_{PROJECT}"), "1").unwrap();
    let reconciled = if team { TEAM } else { "personal" };
    queue.set_metadata(&format!("last_dependency_reconcile_at_{reconciled}_{PROJECT}"), &chrono::Utc::now().to_rfc3339()).unwrap();
    let mut kept = crate::types::Task::new("cas-kept".into(), "closed here".into());
    kept.status = TaskStatus::Closed;
    kept.closed_at = Some(at(1).parse().unwrap());
    kept.updated_at = at(1).parse().unwrap();
    kept.origin_project = Some(PROJECT.into());
    tasks.add(&kept).unwrap();
    let mut source = crate::types::Task::new("cas-from".into(), "edge source".into());
    source.origin_project = Some(PROJECT.into());
    tasks.add(&source).unwrap();
    let mut good = crate::types::Task::new("cas-good".into(), "older".into());
    good.updated_at = at(1).parse().unwrap();
    good.origin_project = Some(PROJECT.into());
    tasks.add(&good).unwrap();
    let mut dependency = Dependency::new("cas-from".into(), "cas-good".into(), DependencyType::Blocks);
    dependency.created_at = at(1).parse().unwrap();
    tasks.add_dependency(&dependency).unwrap();
    let db = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fault BEFORE INSERT ON tasks WHEN NEW.id = 'cas-fault'
           BEGIN SELECT json(NEW.id); END;
         CREATE TRIGGER edge_fault BEFORE DELETE ON dependencies
           BEGIN SELECT json(OLD.from_id); END;
         CREATE TRIGGER new_edge_fault BEFORE INSERT ON dependencies WHEN NEW.to_id != 'cas-good'
           BEGIN SELECT json(NEW.from_id); END;
         CREATE TRIGGER reject BEFORE INSERT ON tasks WHEN NEW.id = 'cas-reject'
           BEGIN SELECT json(NEW.id); END;",
    ).unwrap();

    let (partial, position) = pull();
    assert_eq!(tasks.get("cas-good").unwrap().title, "applies", "team={team}: {partial:?}");
    assert!(tasks.get("cas-fault").is_err());
    assert_eq!(tasks.get_dependencies("cas-from").unwrap().len(), 1, "team={team}: the delete failed");
    assert_eq!(position.as_deref(), Some(at(10).as_str()), "team={team}: failed rows do not hold the position");

    // Before the retry the user recreates the deleted edge, links another pair
    // differently, and a third edge is deleted. Cloud relinks a fourth.
    db.execute_batch("DROP TRIGGER fault; DROP TRIGGER edge_fault; DROP TRIGGER new_edge_fault").unwrap();
    let mut relinked = Dependency::new("cas-from".into(), "cas-kept".into(), DependencyType::Related);
    relinked.created_at = at(6).parse().unwrap();
    tasks.add_dependency(&relinked).unwrap();
    queue.record_dependency_tombstone("cas-from:cas-newer:blocks", "cas-from", "cas-newer", "blocks", at(6).parse().unwrap()).unwrap();
    tasks.remove_dependency("cas-from", "cas-good").unwrap();
    let mut edited = tasks.get("cas-good").unwrap();
    edited.title = "edited here".into();
    tasks.update(&edited).unwrap();
    dependency.created_at = at(6).parse().unwrap();
    tasks.add_dependency(&dependency).unwrap();
    let (retried, _) = pull();
    assert_eq!(tasks.get("cas-fault").map(|task| task.title).ok().as_deref(),
        Some("storage fails once"), "team={team}: the failed row was skipped");
    assert_eq!(retried.pulled_tasks, 2, "team={team}: only the failed and the newer row are written");
    assert_eq!(tasks.get("cas-newer").unwrap().title, "second version", "team={team}");
    let mut restored = hooks.restored.lock().unwrap().clone();
    restored.sort();
    assert_eq!(restored, ["cas-good", "cas-newer"], "team={team}: a newer version does not drop the proofs");
    assert_eq!(tasks.get("cas-good").unwrap().title, "edited here", "team={team}: the retry kept the local edit");
    let mut edges = tasks.get_dependencies("cas-from").unwrap().into_iter()
        .map(|edge| (edge.to_id, edge.dep_type)).collect::<Vec<_>>();
    edges.sort_by(|left, right| left.0.cmp(&right.0));
    assert_eq!(edges, [("cas-fault".into(), DependencyType::Related), ("cas-good".into(), DependencyType::Blocks),
        ("cas-kept".into(), DependencyType::Related)],
        "team={team}: retried edges do not undo newer ones");
    let events: i64 = db.query_row(
        "SELECT COUNT(*) FROM events WHERE entity_id = 'cas-good' AND summary = 'created'", [], |row| row.get(0),
    ).unwrap();
    assert_eq!(events, i64::from(!team), "team={team}: a retry must not duplicate events");

    let parked = || queue.list_conflicts(50).unwrap().iter()
        .filter(|row| row.entity_id == "cas-reject" && row.winner_side == "parked").count();
    for _ in 0..2 {
        assert!(!pull().0.errors.is_empty());
    }
    assert_eq!(parked(), 0, "team={team}: four attempts so far");
    // The fifth attempt parks the row; a parking failure keeps it and moves on.
    db.execute_batch(
        "CREATE TRIGGER park_fault BEFORE INSERT ON sync_conflicts WHEN NEW.entity_id = 'cas-reject'
           BEGIN SELECT RAISE(ABORT, 'journal unavailable'); END;",
    ).unwrap();
    assert_eq!(pull().1.as_deref(), Some(at(14).as_str()), "team={team}");
    assert_eq!(parked(), 0);
    db.execute_batch("DROP TRIGGER park_fault").unwrap();
    pull();
    assert_eq!(parked(), 1, "team={team}");
    {
        let _other = crate::sync_lease::SyncLease::acquire_pull(&root).unwrap();
        let _budget = cas_store::wait_budget::bound_waits_for(Duration::from_millis(200));
        // The request list below shows it asked Cloud for nothing and kept the position.
        assert!(try_pull().is_err(), "team={team}");
    }
    let (quiet, last) = pull();
    assert!(quiet.errors.is_empty(), "team={team}: {:?}", quiet.errors);
    assert_eq!(last.as_deref(), Some(at(16).as_str()), "team={team}");
    assert!(tasks.get("cas-reject").is_err() && tasks.get("cas-hidden").is_err());
    assert_eq!(tasks.get("cas-kept").unwrap().status, TaskStatus::Closed);

    let since = server.received_requests().await.unwrap().iter()
        .filter(|request| request.url.path().ends_with("/sync/pull"))
        .map(|request| request.url.query_pairs().find(|(key, _)| key == "since").map(|(_, at)| at.into_owned()))
        .collect::<Vec<_>>();
    assert_eq!(since, [0, 10, 11, 12, 13, 14, 15].map(|minute| Some(at(minute))), "team={team}");
}

#[tokio::test]
async fn personal_pull_retries_a_failed_local_write_cas_4b3a2() {
    retry_after_failed_local_write(false).await;
}

#[tokio::test]
async fn team_pull_retries_a_failed_local_write_cas_4b3a2() {
    retry_after_failed_local_write(true).await;
}
