//! Revision conflicts must cross an already-consumed pull cursor and finish
//! the park in one sync. The HTTP fake uses Cloud's revision CAS, not LWW.
#[path = "common/mod.rs"]
mod common;

use cas::cloud::{CloudConfig, CloudSyncer, CloudSyncerConfig, EntityType, SyncQueue, TeamProject};
use cas::store::{self, TaskStore};
use cas::types::{Priority, Task, TaskStatus};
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
            cloud.deliverables.record_park(
                Some("factory/other-worker"),
                Some(&"b".repeat(40)),
                Some("other-worker"),
            );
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

    fn pull(&self) -> cas::cloud::SyncResult {
        let root = self.root.path();
        self.syncer
            .pull(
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

    fn append_local_note(&self, note: &str) {
        let config = CloudConfig::load_from_cas_dir(self.root.path()).unwrap();
        store::SyncingTaskStore::new(Arc::clone(&self.tasks), Arc::clone(&self.queue))
            .with_cloud_config(Arc::new(config))
            .append_note("cas-revision-park", note)
            .unwrap();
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
async fn same_anchor_close_review_or_hold_is_adopted_and_local_note_is_delivered() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for team in [true, false] {
        for status in [
            TaskStatus::Closed,
            TaskStatus::Cancelled,
            TaskStatus::AwaitingMerge,
            TaskStatus::Blocked,
        ] {
            let fixture = Fixture::new(team, true, Some(TaskStatus::Open)).await;
            let mut cloud = fixture.tasks.get("cas-revision-park").unwrap();
            cloud.status = status;
            cloud.updated_at = "2026-11-22T16:00:00Z".parse().unwrap();
            cloud.notes = "[2026-11-22 16:00] lead reviewed this delivery".into();
            cloud.review_dispatch_id = Some("vdispatch-same-anchor".into());
            if cloud.is_terminal() {
                cloud.closed_at = Some(cloud.updated_at);
                cloud.close_reason = Some("Lead completed this exact delivery".into());
            }
            if status == TaskStatus::Closed {
                cloud.deliverables.green_merge_commit = Some("c".repeat(40));
            }
            let expected = cloud.clone();
            fixture.remote.lock().unwrap().0 = cloud;
            let note = "[2026-11-22 16:30] builder's note after the lead decision";
            fixture.append_local_note(note);
            let result = fixture.sync();
            let received = fixture.tasks.get("cas-revision-park").unwrap();
            assert_eq!(received.status, status, "team={team}: {result:?}");
            assert_eq!(result.pulled_tasks, 1, "team={team} {status}: {result:?}");
            assert_eq!(
                result.conflicts_resolved_local, 0,
                "team={team} {status}: {result:?}"
            );
            assert_eq!(
                result.conflicts_resolved_remote, 1,
                "team={team} {status}: {result:?}"
            );
            let transitions: Vec<_> = result
                .task_status_transitions
                .iter()
                .map(|t| (t.task_id.as_str(), t.source.as_str(), t.from, t.to))
                .collect();
            let source = if team { "team_pull" } else { "personal_pull" };
            if status == TaskStatus::AwaitingMerge {
                assert!(transitions.is_empty(), "team={team}: {result:?}");
            } else {
                assert_eq!(
                    transitions,
                    [(
                        "cas-revision-park",
                        source,
                        TaskStatus::AwaitingMerge,
                        status
                    )],
                    "team={team}: {result:?}"
                );
            }
            assert_eq!(received.review_dispatch_id, expected.review_dispatch_id);
            assert_eq!(received.closed_at, expected.closed_at);
            assert_eq!(
                received.deliverables.green_merge_commit,
                expected.deliverables.green_merge_commit
            );
            let remote = fixture.remote.lock().unwrap();
            assert_eq!(remote.0.status, status);
            assert_eq!(remote.0.review_dispatch_id, expected.review_dispatch_id);
            assert_eq!(
                remote.0.deliverables.green_merge_commit,
                expected.deliverables.green_merge_commit
            );
            assert_eq!(
                remote.0.deliverables.factory_branch_anchor,
                expected.deliverables.factory_branch_anchor
            );
            assert!(remote.0.notes.contains(note));
            assert!(remote.0.notes.contains("lead reviewed this delivery"));
            assert_eq!(remote.1, 9);
            assert!(fixture.queue.list_all(100).unwrap().is_empty());
        }
    }
}

#[tokio::test]
async fn replayed_park_preserves_cloud_body_edits_and_existing_execution_state() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for team in [true, false] {
        let fixture = Fixture::new(team, true, Some(TaskStatus::Open)).await;
        let mut cloud = fixture.remote.lock().unwrap().0.clone();
        cloud.title = "Lead edited the title".into();
        cloud.description = "Lead edited the description".into();
        cloud.assignee = Some("lead-assigned-worker".into());
        cloud.priority = Priority::CRITICAL;
        cloud.labels = vec!["lead-label".into()];
        cloud.execution_note = Some("characterization-first".into());
        cloud.review_dispatch_id = Some("vdispatch-lead-edit".into());
        cloud.deliverables.files_changed = vec!["lead-proof.json".into()];
        if !team {
            cloud.updated_at = "2026-11-22T16:00:00Z".parse().unwrap();
        }
        let expected = cloud.clone();
        fixture.remote.lock().unwrap().0 = cloud;
        let state = serde_json::json!({"merge_hold": {
            "owner":"lead", "reason":"External review", "until":"2026-11-22T18:00:00Z",
            "supervisor":"lead", "anchor":"a".repeat(40)
        }});
        fixture
            .tasks
            .patch_execution_state("cas-revision-park", &state)
            .unwrap();
        let note = "[2026-11-22 16:30] builder note to preserve";
        fixture.append_local_note(note);
        fixture.sync();
        assert!(fixture.queue.list_conflicts(20).unwrap().iter().any(|row| {
            row.strategy == "revision_settlement"
                && row.discarded_row_json.contains("Park across machines")
                && row.discarded_row_json.contains(note)
        }));
        let remote = fixture.remote.lock().unwrap();
        let received = fixture.tasks.get("cas-revision-park").unwrap();
        for task in [&received, &remote.0] {
            assert_eq!(task.status, TaskStatus::AwaitingMerge);
            assert_eq!(task.title, expected.title);
            assert_eq!(task.description, expected.description);
            assert_eq!(task.assignee, expected.assignee);
            assert_eq!(task.priority, expected.priority);
            assert_eq!(task.labels, expected.labels);
            assert_eq!(task.execution_note, expected.execution_note);
            assert_eq!(task.review_dispatch_id, expected.review_dispatch_id);
            assert_eq!(
                task.deliverables.files_changed,
                expected.deliverables.files_changed
            );
            assert_eq!(
                task.deliverables.factory_branch_anchor.as_deref(),
                Some("a".repeat(40).as_str())
            );
            assert_eq!(
                task.deliverables.parked_branch.as_deref(),
                Some("factory/parking-worker")
            );
            assert!(task.notes.contains(note));
            assert!(task.notes.contains("merge owner's independent note"));
        }
        assert_eq!(remote.1, 9);
        assert!(fixture.queue.list_all(100).unwrap().is_empty());
        assert_eq!(
            fixture
                .tasks
                .get_execution_state("cas-revision-park")
                .unwrap(),
            Some(state)
        );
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

#[tokio::test]
async fn peer_close_that_declined_the_local_anchor_ends_the_stuck_park_cas_9778() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for team in [true, false] {
        let fixture = Fixture::new(team, true, Some(TaskStatus::Closed)).await;
        {
            let mut remote = fixture.remote.lock().unwrap();
            let closed_at = chrono::Utc::now() + chrono::Duration::minutes(5);
            let cloud = &mut remote.0;
            cloud.updated_at = closed_at;
            cloud.closed_at = Some(closed_at);
            cloud.close_reason = Some("Closed on the landed delivery".into());
            cloud.deliverables.factory_branch_anchor = None;
            cloud.deliverables.declined_factory_branch_anchors = Some(vec!["a".repeat(40)]);
            cloud.deliverables.delivery_cycle += 2;
        }
        let result = fixture.sync();
        assert!(
            !result.errors.iter().any(|error| error.contains("revision_reconciliation_required")),
            "team={team}: {result:?}"
        );
        let received = fixture.tasks.get("cas-revision-park").unwrap();
        assert_eq!(received.status, TaskStatus::Closed, "team={team}: {result:?}");
        assert!(fixture.queue.list_all(100).unwrap().is_empty(), "team={team}");
        assert_eq!(fixture.remote.lock().unwrap().0.status, TaskStatus::Closed);
    }
}

/// cassy#3087: an older build parked the refused upload with its `open` text,
/// and the pull cursor moved past the Cloud row. The task then changed here.
#[tokio::test]
async fn parked_stale_open_payload_reconciles_from_the_local_task_row() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for team in [true, false] {
        for (status, outcome) in [
            (TaskStatus::Closed, Some("reconciled")),
            (TaskStatus::InProgress, None),
        ] {
            let fixture = Fixture::new(team, true, Some(TaskStatus::Open)).await;
            fixture.remote.lock().unwrap().0.updated_at = "2026-11-22T16:00:00Z".parse().unwrap();
            let mut local = fixture.tasks.get("cas-revision-park").unwrap();
            local.status = status;
            local.closed_at = (status == TaskStatus::Closed).then(chrono::Utc::now);
            local.deliverables = Default::default();
            fixture.tasks.update(&local).unwrap();
            rusqlite::Connection::open(fixture.root.path().join("cas.db"))
                .unwrap()
                .execute(
                    "UPDATE sync_queue SET payload=json_set(payload, '$.status', 'open'), retry_count=5,
                         last_reason='revision_conflict', last_outcome='reconciliation_required',
                         last_error='revision_reconciliation_required: inspect'",
                    [],
                )
                .unwrap();

            let pulled = fixture.pull();
            let row = fixture.queue.list_all(10).unwrap().remove(0);
            let text: Task = serde_json::from_str(row.payload.as_deref().unwrap()).unwrap();
            assert_eq!(text.status, status, "team={team}: {pulled:?}");
            assert_eq!(row.last_outcome.as_deref(), outcome, "team={team} {status}");
            assert_eq!(row.last_reason, None, "team={team} {status}");

            fixture.sync();
            assert_eq!(fixture.remote.lock().unwrap().0.status, status, "team={team}");
            assert!(fixture.queue.list_all(10).unwrap().is_empty(), "team={team} {status}");
        }
    }
}

#[test]
fn verbose_queue_sends_a_revision_conflict_to_a_full_pull_before_any_retry() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let root = tempfile::tempdir().unwrap();
    let queue = SyncQueue::open(root.path()).unwrap();
    queue.init().unwrap();
    common::make_cloud_config("http://127.0.0.1:1").save_to_cas_dir(root.path()).unwrap();
    for (id, reason) in [("conflicted", "revision_conflict"), ("limited", "sync_limit_exceeded")] {
        queue
            .enqueue(EntityType::Entry, id, cas::cloud::SyncOperation::Upsert, Some("{}"))
            .unwrap();
        let rows = queue.list_all(10).unwrap();
        let row = rows.iter().find(|row| row.entity_id == id).unwrap();
        queue.park_failed(row.id, "refused", 5).unwrap();
        queue.record_row_outcome(row.id, "rejected", Some(reason)).unwrap();
    }
    let output = assert_cmd::Command::new(cas::test_paths::cas_binary())
        .current_dir(root.path())
        .args(["cloud", "queue", "--verbose"])
        .env("CAS_ROOT", root.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    let (conflicted, limited) = {
        let (a, b) = (text.find("conflicted").expect(&text), text.find("limited").expect(&text));
        if a < b { (&text[a..b], &text[b..]) } else { (&text[a..], &text[b..a]) }
    };
    let steps = ["cas cloud pull --full", "cas cloud conflicts --json", "cas cloud sync"]
        .map(|step| conflicted.find(step).expect(&text));
    assert!(steps.is_sorted(), "{text}");
    assert!(!conflicted.contains("--retry"), "{text}");
    assert!(limited.contains("cas cloud queue --retry --ids"), "{text}");
}
