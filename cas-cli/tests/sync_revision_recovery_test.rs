//! Revision conflicts must cross an already-consumed pull cursor and finish
//! the park in one sync. The HTTP fake uses Cloud's revision CAS, not LWW.
#[path = "common/mod.rs"]
mod common;

use cas::cloud::{CloudConfig, CloudSyncer, CloudSyncerConfig, EntityType, SyncQueue, TeamProject};
use cas::store::{self, TaskStore};
use cas::types::{Task, TaskStatus};
use common::TEST_TEAM;
use std::sync::{Arc, Mutex};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

const PROJECT: &str = "revision-recovery";
const CURSOR: &str = "2026-11-22T17:00:00Z";

struct Fixture {
    root: tempfile::TempDir,
    queue: Arc<SyncQueue>,
    tasks: Arc<dyn TaskStore>,
    syncer: CloudSyncer,
    remote: Arc<Mutex<(Task, i64)>>,
    server: MockServer,
    team: bool,
}

impl Fixture {
    async fn new(team: bool, row_receipts: bool, remote_status: Option<TaskStatus>) -> Self {
        let server = MockServer::start().await;
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("config.toml"),
            format!("[project]\ncanonical_id = \"{PROJECT}\"\n"),
        )
        .unwrap();
        let queue = Arc::new(SyncQueue::open(root.path()).unwrap());
        queue.init().unwrap();
        let tasks: Arc<dyn TaskStore> =
            Arc::from(store::open_task_store_local(root.path()).unwrap());
        let mut open = Task::new("cas-revision-park".into(), "Park across machines".into());
        open.origin_project = Some(PROJECT.into());
        open.updated_at = "2026-11-22T15:00:00Z".parse().unwrap();
        tasks.add(&open).unwrap();
        queue
            .record_revision(EntityType::Task, &open.id, 4)
            .unwrap();
        let config = if team {
            let mut config = common::make_cloud_config(server.uri());
            config.team_only = true;
            config
        } else {
            CloudConfig {
                endpoint: server.uri(),
                token: Some("test-token".into()),
                ..Default::default()
            }
        };
        config.save_to_cas_dir(root.path()).unwrap();
        let writer = store::SyncingTaskStore::new(Arc::clone(&tasks), Arc::clone(&queue))
            .with_cloud_config(Arc::new(config.clone()));
        for status in [TaskStatus::InProgress, TaskStatus::AwaitingMerge] {
            let current = tasks.get(&open.id).unwrap();
            let mut next = current.clone();
            next.status = status;
            next.branch = Some("factory/parking-worker".into());
            if status == TaskStatus::AwaitingMerge {
                next.deliverables.record_park(
                    Some("factory/parking-worker"),
                    Some(&"a".repeat(40)),
                    Some("parking-worker"),
                );
            }
            writer.update_if_current(&next, &current).unwrap();
        }
        // The merge owner touched only notes after this builder's base. Its
        // row was already consumed by a pull before the builder re-parked.
        let mut cloud = open;
        cloud.status = remote_status.unwrap_or(TaskStatus::Open);
        if cloud.status == TaskStatus::Open {
            cloud.updated_at = chrono::Utc::now() + chrono::Duration::minutes(5);
        }
        cloud.notes = "[2026-11-22 16:00] merge owner's independent note".into();
        if cloud.is_terminal() {
            cloud.closed_at = Some(cloud.updated_at);
        }
        let remote = Arc::new(Mutex::new((cloud, 8)));
        let writing = Arc::clone(&remote);
        Mock::given(method("POST"))
            .and(path(if team { format!("/api/teams/{TEST_TEAM}/sync/push") } else { "/api/sync/push".into() }))
            .respond_with(move |request: &wiremock::Request| {
                let mut bytes = Vec::new();
                use std::io::Read;
                flate2::read::GzDecoder::new(request.body.as_slice()).read_to_end(&mut bytes).unwrap();
                let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                let value = body["tasks"][0].clone();
                let task: Task = serde_json::from_value(value.clone()).unwrap();
                let mut state = writing.lock().unwrap();
                let accepted = cas::cloud::wire_revision(&value) == Some(state.1);
                let detail = if accepted {
                    state.0 = task;
                    state.1 += 1;
                    serde_json::json!({"inserted":0,"updated":1,"skipped":0,
                        "accepted": {state.0.id.clone(): {"revision":state.1.to_string(),"canonical_id":PROJECT}}})
                } else { serde_json::json!({"inserted":0,"updated":0,"skipped":1,
                    "rejected":[{"id":state.0.id,"reason":"revision_conflict","existing_canonical_id":PROJECT,
                        "current_revision":state.1.to_string()}]}) };
                let mut body = if team { serde_json::json!({"synced":{"tasks":detail}}) }
                    else { serde_json::json!({"tasks":detail}) };
                if row_receipts { body["rows"] = serde_json::json!([{"entity_type":"tasks","id":state.0.id,
                    "outcome":if accepted { "updated" } else { "rejected" },
                    "reason":if accepted { serde_json::Value::Null } else { serde_json::json!("revision_conflict") }}]); }
                ResponseTemplate::new(200).set_body_json(body)
            }).mount(&server).await;
        let reading = Arc::clone(&remote);
        Mock::given(method("GET"))
            .and(path(if team {
                format!("/api/teams/{TEST_TEAM}/sync/pull")
            } else {
                "/api/sync/pull".into()
            }))
            .respond_with(move |request: &wiremock::Request| {
                let state = reading.lock().unwrap();
                let mut task = serde_json::to_value(&state.0).unwrap();
                task["revision"] = serde_json::json!(state.1.to_string());
                task["project_id"] = serde_json::json!(PROJECT);
                // Cloud filters by its row modification time, not the body's
                // updated_at. A previously consumed revision is absent.
                let since = request
                    .url
                    .query_pairs()
                    .find(|(key, _)| key == "since")
                    .map(|(_, value)| value.into_owned());
                let visible =
                    remote_status.is_some() && since.as_deref().is_none_or(|at| at < CURSOR);
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "tasks":if visible { vec![task] } else { vec![] }, "task_dependencies":[],
                    "team_id":TEST_TEAM,"pulled_at":CURSOR,"status":"ok"
                }))
            })
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/api/teams/{TEST_TEAM}/projects")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "projects": [TeamProject {
                    id: "project-fixture".into(),
                    canonical_id: PROJECT.into(),
                    name: "fixture".into(),
                    contributor_count: 1,
                    memory_count: 0,
                }],
            })))
            .mount(&server)
            .await;
        let cursor_key = if team {
            format!("last_team_pull_at_{TEST_TEAM}_{PROJECT}")
        } else {
            "last_pull_at".into()
        };
        queue.set_metadata(&cursor_key, CURSOR).unwrap();
        let syncer = CloudSyncer::new_for_project(
            Arc::clone(&queue),
            config,
            CloudSyncerConfig::default(),
            PROJECT.into(),
            root.path(),
        );
        Self {
            root,
            queue,
            tasks,
            syncer,
            remote,
            server,
            team,
        }
    }

    fn sync(&self) -> cas::cloud::SyncResult {
        let root = self.root.path();
        self.syncer
            .sync(
                &*store::open_store_local(root).unwrap(),
                &*self.tasks,
                &*store::open_rule_store_local(root).unwrap(),
                &*store::open_skill_store_local(root).unwrap(),
                &*store::open_spec_store(root).unwrap(),
                &*store::open_event_store(root).unwrap(),
                &*store::open_prompt_store(root).unwrap(),
                &*store::open_file_change_store(root).unwrap(),
                &*store::open_commit_link_store(root).unwrap(),
            )
            .unwrap()
    }
}

#[tokio::test]
async fn stale_park_crosses_consumed_cursor_and_delivers_in_one_sync() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    for (team, cli) in [(true, false), (false, false), (true, true)] {
        for row_receipts in [true, false] {
            let fixture = Fixture::new(team, row_receipts, Some(TaskStatus::Open)).await;
            let independent_note = fixture.remote.lock().unwrap().0.notes.clone();
            if cli {
                env.set("CAS_ROOT", fixture.root.path());
                cas::cli::cloud::execute_sync(
                    &cas::cli::cloud::CloudSyncArgs {
                        dry_run: false,
                        rehome: false,
                        full: false,
                        background: false,
                    },
                    &common::make_cli_json(),
                    fixture.root.path(),
                )
                .unwrap();
                env.remove("CAS_ROOT");
            } else {
                fixture.sync();
            }
            let remote = fixture.remote.lock().unwrap();
            assert_eq!(
                remote.0.status,
                TaskStatus::AwaitingMerge,
                "team={team} cli={cli} rows={row_receipts}"
            );
            assert_eq!(
                remote.0.deliverables.parked_branch.as_deref(),
                Some("factory/parking-worker")
            );
            assert!(remote.0.notes.contains(&independent_note));
            assert_eq!(remote.1, 9);
            drop(remote);
            assert!(fixture.queue.list_all(100).unwrap().is_empty());
            // A merge owner's independent store sees the actual parked row.
            let owner = tempfile::tempdir().unwrap();
            std::fs::write(
                owner.path().join("config.toml"),
                format!("[project]\ncanonical_id = \"{PROJECT}\"\n"),
            )
            .unwrap();
            let owner_tasks = store::open_task_store_local(owner.path()).unwrap();
            let owner_queue = Arc::new(SyncQueue::open(owner.path()).unwrap());
            owner_queue.init().unwrap();
            let mut config = common::make_cloud_config(fixture.server.uri());
            config.team_only = true;
            if !fixture.team {
                config = CloudConfig {
                    endpoint: fixture.server.uri(),
                    token: Some("test-token".into()),
                    ..Default::default()
                };
            }
            let syncer = CloudSyncer::new_for_project(
                owner_queue,
                config,
                CloudSyncerConfig::default(),
                PROJECT.into(),
                owner.path(),
            );
            syncer
                .pull(
                    &*store::open_store_local(owner.path()).unwrap(),
                    &*owner_tasks,
                    &*store::open_rule_store_local(owner.path()).unwrap(),
                    &*store::open_skill_store_local(owner.path()).unwrap(),
                    &*store::open_spec_store(owner.path()).unwrap(),
                    &*store::open_event_store(owner.path()).unwrap(),
                    &*store::open_prompt_store(owner.path()).unwrap(),
                    &*store::open_file_change_store(owner.path()).unwrap(),
                    &*store::open_commit_link_store(owner.path()).unwrap(),
                )
                .unwrap();
            let received = owner_tasks.get("cas-revision-park").unwrap();
            assert_eq!(received.status, TaskStatus::AwaitingMerge);
            assert_eq!(
                received.deliverables.parked_branch.as_deref(),
                Some("factory/parking-worker")
            );
        }
    }
}

#[tokio::test]
async fn conflicting_terminal_or_missing_cloud_row_stays_visible_without_blind_retries() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for team in [true, false] {
        for status in [Some(TaskStatus::Closed), Some(TaskStatus::Cancelled), None] {
            let fixture = Fixture::new(team, true, status).await;
            for _ in 0..2 {
                let result = fixture.sync();
                assert!(
                    result.errors.iter().any(|error| error
                        .contains("revision_reconciliation_required")
                        && error.contains("cas-revision-park")
                        && error.contains("--json")
                        && error.contains("--verbose")),
                    "{result:?}"
                );
                assert_eq!(
                    fixture.tasks.get("cas-revision-park").unwrap().status,
                    TaskStatus::AwaitingMerge
                );
                assert_eq!(fixture.remote.lock().unwrap().1, 8);
                assert_eq!(
                    fixture
                        .queue
                        .revision(EntityType::Task, "cas-revision-park")
                        .unwrap(),
                    Some(4)
                );
            }
            let requests = fixture.server.received_requests().await.unwrap();
            assert_eq!(
                requests
                    .iter()
                    .filter(|request| request.method.as_str() == "POST")
                    .count(),
                1
            );
            let pulls: Vec<_> = requests
                .iter()
                .filter(|request| {
                    // Dependency reconciliation has its own full collection
                    // reads; only entity envelopes carry this task cursor.
                    request.method.as_str() == "GET"
                        && request.url.path().ends_with("/pull")
                        && !request.url.query_pairs().any(|(key, _)| key == "types")
                })
                .collect();
            assert_eq!(pulls.len(), 2);
            assert!(!pulls[0].url.query_pairs().any(|(key, _)| key == "since"));
            assert!(
                pulls[1]
                    .url
                    .query_pairs()
                    .any(|(key, value)| key == "since" && value == CURSOR)
            );
        }
    }
}
