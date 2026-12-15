use std::sync::Arc;

use super::fixtures::{
    decode_push_body,
    pull_team_fixtures_with_delivery,
};
use super::team_task_fixture;
use crate::cloud::SyncQueue;
use crate::cloud::syncer::*;
use crate::store::TaskStore;
use crate::types::{Task, TaskStatus};

#[tokio::test]
async fn concurrent_team_note_push_preserves_new_artifact_through_guarded_pull_cas_d655() {
    use crate::cloud::{EntityType, SyncOperation};
    use std::sync::Mutex;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    for (team_scope, row_receipts) in [(true, true), (false, true), (true, false), (false, false)] {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let project = "artifact-race-project";
        let team = "artifact-race-team";
        let prior_cursor = "2026-11-14T09:20:00Z";
        let mut original = Task::new("cas-artifact-race".into(), "Concurrent notes".into());
        original.origin_project = Some(project.into());
        original.updated_at = prior_cursor.parse().unwrap();
        original.notes = "[2026-11-14 09:16] shared history".into();
        let server = MockServer::start().await;
        let remote = Arc::new(Mutex::new((serde_json::to_value(&original).unwrap(), 7i64)));
        let writing = Arc::clone(&remote);
        Mock::given(method("POST"))
            .and(path(if team_scope { format!("/api/teams/{team}/sync/push") } else { "/api/sync/push".into() }))
            .respond_with(move |request: &wiremock::Request| {
                let mut task = decode_push_body(request)["tasks"][0].clone();
                let mut state = writing.lock().unwrap();
                // The real CAS predicate includes timestamp compatibility when
                // a client omits its observed revision.
                let accepted = task.get("revision").is_none()
                    || crate::cloud::wire_revision(&task) == Some(state.1);
                let id = task["id"].as_str().unwrap().to_string();
                if accepted {
                    state.1 += 1;
                    task.as_object_mut().unwrap().remove("revision");
                    state.0 = task;
                    let detail = serde_json::json!({"inserted":0,"updated":1,"skipped":0,
                        "accepted": {id.clone(): {"revision":state.1.to_string()}}});
                    let rows = serde_json::json!([{"entity_type":"tasks","id":id,"outcome":"updated"}]);
                    let mut body = if team_scope {
                        serde_json::json!({"synced":{"tasks":detail},"rows":rows})
                    } else { serde_json::json!({"tasks":detail,"rows":rows}) };
                    if !row_receipts { body.as_object_mut().unwrap().remove("rows"); }
                    ResponseTemplate::new(200).set_body_json(body)
                } else {
                    let detail = serde_json::json!({"inserted":0,"updated":0,"skipped":1,
                        "rejected":[{"id":id,"reason":"revision_conflict",
                            "current_revision":state.1.to_string()}]});
                    let rows = serde_json::json!([{"entity_type":"tasks","id":id,
                        "outcome":"rejected","reason":"revision_conflict"}]);
                    let mut body = if team_scope {
                        serde_json::json!({"synced":{"tasks":detail},"rows":rows})
                    } else { serde_json::json!({"tasks":detail,"rows":rows}) };
                    if !row_receipts { body.as_object_mut().unwrap().remove("rows"); }
                    ResponseTemplate::new(200).set_body_json(body)
                }
            }).mount(&server).await;
        let reading = Arc::clone(&remote);
        Mock::given(method("GET"))
            .and(path(if team_scope { format!("/api/teams/{team}/sync/pull") } else { "/api/sync/pull".into() }))
            .respond_with(move |_: &wiremock::Request| {
                let state = reading.lock().unwrap();
                let mut task = state.0.clone();
                task["revision"] = serde_json::json!(state.1.to_string());
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "tasks":[task],"task_dependencies":[],"team_id":team,
                    "pulled_at":"2026-11-14T09:40:00Z","status":"ok"
                }))
            }).mount(&server).await;
        let mut machines = Vec::new();
        for _ in 0..2 {
            let temp = tempfile::tempdir().unwrap();
            let root = crate::store::init_cas_dir(temp.path()).unwrap();
            std::fs::write(root.join("config.toml"),
                format!("[project]\ncanonical_id = \"{project}\"\n")).unwrap();
            let tasks = crate::store::open_task_store_local(&root).unwrap();
            tasks.add(&original).unwrap();
            let queue = Arc::new(SyncQueue::open(&root).unwrap());
            queue.init().unwrap();
            queue.record_revision(EntityType::Task, &original.id, 7).unwrap();
            queue.set_metadata(&if team_scope { format!("last_team_pull_at_{team}_{project}") } else { "last_pull_at".into() }, prior_cursor).unwrap();
            let syncer = CloudSyncer::new_for_project(Arc::clone(&queue), CloudConfig {
                endpoint:server.uri(),token:Some("test-token".into()),..Default::default()
            }, CloudSyncerConfig::default(), project.into(), &root);
            machines.push((temp, root, tasks, queue, syncer));
        }
        let (_, publisher_root, publisher, publisher_queue, publisher_sync) = &machines[0];
        publisher.append_note(&original.id, "publisher's shared tail").unwrap();
        let artifacts = cas_store::SqliteArtifactStore::open(publisher_root).unwrap();
        artifacts.record_local(&cas_store::NewArtifact {
            id:"art-concurrent-proof".into(),task_id:original.id.clone(),name:"release-inputs.json".into(),
            mime:"application/json".into(),size_bytes:11,
            sha256:"b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9".into(),
        }).unwrap();
        artifacts.mark_uploaded("art-concurrent-proof", "cloud-concurrent-proof").unwrap();
        artifacts.mark_committed("art-concurrent-proof", None).unwrap();
        let proof = artifacts.get("art-concurrent-proof").unwrap().unwrap();
        crate::artifacts::proof::record_published(publisher_root, &proof).unwrap();
        let mut published = publisher.get(&original.id).unwrap();
        published.status = TaskStatus::Closed;
        published.updated_at = "2026-11-14T09:32:32Z".parse().unwrap();
        publisher.update(&published).unwrap();
        let (_, receiver_root, receiver, receiver_queue, receiver_sync) = &machines[1];
        let mut concurrent = original.clone();
        concurrent.status = TaskStatus::InProgress;
        concurrent.updated_at = "2026-11-14T09:35:00Z".parse().unwrap();
        concurrent.notes.push_str("\n\n[2026-11-14 09:35] receiver's independent append");
        receiver.update(&concurrent).unwrap();
        for (queue, task) in [(publisher_queue, &published), (receiver_queue, &concurrent)] {
            let payload = serde_json::to_string(task).unwrap();
            if team_scope {
                queue.enqueue_for_team(EntityType::Task, &task.id, SyncOperation::Upsert, Some(&payload), team).unwrap();
            } else { queue.enqueue(EntityType::Task, &task.id, SyncOperation::Upsert, Some(&payload)).unwrap(); }
        }
        let push = |syncer: &CloudSyncer| if team_scope { syncer.push_team(team) } else { syncer.push() };
        assert_eq!(push(publisher_sync).unwrap().pushed_tasks, 1);
        let rejected = push(receiver_sync).unwrap();
        // A retry before the pull must not fall back to unguarded timestamp LWW.
        let retried = push(receiver_sync).unwrap();
        assert!(crate::artifacts::lookup_metadata(receiver_root, None, &proof.id)
            .unwrap_err().downcast_ref::<crate::artifacts::MetadataUnavailable>().is_some());
        let entries = crate::store::open_store_local(receiver_root).unwrap();
        let rules = crate::store::open_rule_store_local(receiver_root).unwrap();
        let skills = crate::store::open_skill_store_local(receiver_root).unwrap();
        let result = if team_scope {
            receiver_sync.pull_team(team, project, &*entries, &**receiver, &*rules, &*skills)
        } else {
            receiver_sync.pull(&*entries, &**receiver, &*rules, &*skills,
                &*crate::store::open_spec_store(receiver_root).unwrap(),
                &*crate::store::open_event_store(receiver_root).unwrap(),
                &*crate::store::open_prompt_store(receiver_root).unwrap(),
                &*crate::store::open_file_change_store(receiver_root).unwrap(),
                &*crate::store::open_commit_link_store(receiver_root).unwrap())
        }.unwrap();
        assert!(result.conflicts_resolved > 0);
        let retained = receiver.get(&original.id).unwrap();
        assert_eq!(retained.status, concurrent.status);
        assert!(cas_store::task_note_markers::note_blocks(&concurrent.notes).iter().all(|block| retained.notes.contains(block)));
        let recovered = crate::artifacts::lookup_metadata(receiver_root, None, &proof.id).unwrap();
        assert_eq!(recovered.cloud_artifact_id, proof.cloud_artifact_id);
        assert_eq!(recovered.sha256, proof.sha256);
        assert_eq!(publisher_queue.revision(EntityType::Task, &original.id).unwrap(), Some(8));
        let delivered = push(receiver_sync).unwrap();
        assert_eq!(delivered.pushed_tasks, 1, "{delivered:?}");
        assert!(receiver_queue.pending_for_team(team, 10, 5).unwrap().is_empty());
        assert!(receiver_queue.pending(10, 5).unwrap().is_empty());
        assert_eq!(receiver_queue.revision(EntityType::Task, &original.id).unwrap(), Some(9));
        let state = remote.lock().unwrap();
        let delivered_task: Task = serde_json::from_value(state.0.clone()).unwrap();
        assert_eq!(delivered_task.status, concurrent.status);
        assert!(cas_store::task_note_markers::note_blocks(&concurrent.notes).iter().all(|block| delivered_task.notes.contains(block)));
        for notes in [&published.notes, &concurrent.notes] {
            for block in cas_store::task_note_markers::note_blocks(notes) {
                assert_eq!(delivered_task.notes.matches(block).count(), 1);
            }
        }
        drop(state);
        assert_eq!(rejected.pushed_tasks, 0);
        assert_eq!(retried.pushed_tasks, 0);
        assert!(server.received_requests().await.unwrap().iter().any(|request|
            request.url.query_pairs().any(|(key, value)| key == "since" && value == prior_cursor)));
    }
}

/// GH #2318: start and park a team task through the production writer (each
/// transition queues its upsert), then lose the push to a newer cloud revision.
/// The parked local delivery outranks the cloud's older Open row, so the pull
/// skips applying it; that one pull must still rebase the rejected push on the
/// cloud revision, or the park never reaches the cloud.
#[tokio::test]
async fn one_pull_rebases_a_rejected_park_that_outranks_the_remote_open_row_gh_2318() {
    use crate::cloud::{CloudConfig, CloudSyncer, CloudSyncerConfig, EntityType};
    use std::sync::Mutex;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (project, team) = ("park-rebase-project", "park-rebase-team");
    let mut open = Task::new("cas-park-rebase".into(), "request_changes left this Open".into());
    open.origin_project = Some(project.into());
    open.updated_at = chrono::Utc::now() - chrono::Duration::hours(2);

    let server = MockServer::start().await;
    let remote = Arc::new(Mutex::new((serde_json::to_value(&open).unwrap(), 8i64)));
    let writing = Arc::clone(&remote);
    Mock::given(method("POST")).and(path(format!("/api/teams/{team}/sync/push")))
        .respond_with(move |request: &wiremock::Request| {
            let mut task = decode_push_body(request)["tasks"][0].clone();
            let mut state = writing.lock().unwrap();
            let id = task["id"].as_str().unwrap().to_string();
            let detail = if crate::cloud::wire_revision(&task) == Some(state.1) {
                state.1 += 1;
                task.as_object_mut().unwrap().remove("revision");
                state.0 = task;
                serde_json::json!({"inserted":0,"updated":1,"skipped":0,
                    "accepted": {id.clone(): {"revision": state.1.to_string(), "canonical_id": project}}})
            } else {
                serde_json::json!({"inserted":0,"updated":0,"skipped":1,
                    "rejected":[{"id":id,"reason":"revision_conflict","existing_canonical_id":project,
                        "current_revision":state.1.to_string()}]})
            };
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"synced":{"tasks":detail}}))
        }).mount(&server).await;
    let reading = Arc::clone(&remote);
    Mock::given(method("GET")).and(path(format!("/api/teams/{team}/sync/pull")))
        .respond_with(move |_: &wiremock::Request| {
            let state = reading.lock().unwrap();
            let mut task = state.0.clone();
            // The team-pull producer overlays revision, project and team on the stored body.
            task["revision"] = serde_json::json!(state.1.to_string());
            task["project_id"] = serde_json::json!(project);
            task["team_id"] = serde_json::json!(team);
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "tasks":[task],"task_dependencies":[],"team_id":team,
                "pulled_at":"2026-11-22T23:00:00Z","status":"ok"
            }))
        }).mount(&server).await;

    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    std::fs::write(root.join("config.toml"), format!("[project]\ncanonical_id = \"{project}\"\n")).unwrap();
    let local: Arc<dyn TaskStore> = Arc::from(crate::store::open_task_store_local(&root).unwrap());
    local.add(&open).unwrap();
    let queue = Arc::new(SyncQueue::open(&root).unwrap());
    queue.init().unwrap();
    // The builder last saw revision 4; the owner's request_changes made it 8.
    queue.record_revision(EntityType::Task, &open.id, 4).unwrap();
    let config = CloudConfig {
        endpoint: server.uri(), token: Some("test-token".into()),
        team_id: Some(team.into()), team_only: true, ..Default::default()
    };
    let writer = crate::store::SyncingTaskStore::new(Arc::clone(&local), Arc::clone(&queue))
        .with_cloud_config(Arc::new(config.clone()));
    // Start, then park, through the production writer: each local status
    // transition must queue its own team upsert.
    for status in [TaskStatus::InProgress, TaskStatus::AwaitingMerge] {
        let current = local.get(&open.id).unwrap();
        let mut next = current.clone();
        next.status = status;
        writer.update_if_current(&next, &current).unwrap();
        let queued = queue.pending_for_team(team, 10, 5).unwrap();
        assert_eq!(queued.len(), 1, "{status:?} was not queued");
        let payload: serde_json::Value = serde_json::from_str(queued[0].payload.as_deref().unwrap()).unwrap();
        assert_eq!(payload["status"], serde_json::to_value(status).unwrap());
    }
    let syncer = CloudSyncer::new_for_project(Arc::clone(&queue), config,
        CloudSyncerConfig::default(), project.into(), &root);

    assert_eq!(syncer.push_team(team).unwrap().pushed_tasks, 0);
    let pulled = syncer.pull_team(team, project,
        &*crate::store::open_store_local(&root).unwrap(), &*local,
        &*crate::store::open_rule_store_local(&root).unwrap(),
        &*crate::store::open_skill_store_local(&root).unwrap()).unwrap();
    assert!(pulled.errors.is_empty(), "{:?}", pulled.errors);
    assert_eq!(local.get(&open.id).unwrap().status, TaskStatus::AwaitingMerge);
    assert_eq!(queue.revision(EntityType::Task, &open.id).unwrap(), Some(8));

    assert_eq!(syncer.push_team(team).unwrap().pushed_tasks, 1);
    assert!(queue.pending_for_team(team, 10, 5).unwrap().is_empty());
    let state = remote.lock().unwrap();
    assert_eq!(state.0["status"], "awaiting_merge");
    assert_eq!(state.1, 9);
}


#[tokio::test]
async fn team_pull_delivery_transaction_rejects_even_newer_lifecycle_row() {
    let project = "delivery-owner";
    let mut local = Task::new("cas-86eb-delivery".into(), "parked delivery".into());
    local.status = TaskStatus::AwaitingMerge;
    local.updated_at = chrono::Utc::now() - chrono::Duration::minutes(2);
    local.pending_worktree_merge = true;
    local.deliverables.parked_branch = Some("factory/replay".into());
    let mut raw = team_task_fixture(
        &local.id,
        TaskStatus::InProgress,
        project,
        project,
        local.updated_at + chrono::Duration::minutes(1),
    );
    // A valid remote action reaches the independent live-delivery veto.
    raw["notes"] = serde_json::json!(format!(
        "[{}] Decision: changes requested by supervisor. Correct delivery",
        (local.updated_at + chrono::Duration::minutes(1)).format("%Y-%m-%d %H:%M"),
    ));
    let (_temp, result, store, queue) = pull_team_fixtures_with_delivery(
        project,
        vec![raw],
        vec![local.clone()],
        Vec::new(),
        Vec::new(),
        1,
        Some(cas_types::WorkerDeliveryState::AwaitingMerge),
        None,
    )
    .await;
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let retained = store.get(&local.id).unwrap();
    assert!(retained.lifecycle_matches(&local));
    assert_eq!(retained.updated_at, local.updated_at);
    assert_eq!(result.pulled_tasks, 0);
    assert!(result.task_status_transitions.is_empty());
    let conflicts = queue.list_conflicts(10).unwrap();
    assert!(conflicts.iter().any(|conflict| {
        conflict.strategy == "task_lifecycle_guard"
            && conflict.winner_side == "local"
            && conflict
                .discarded_row_json
                .contains("local_mutation_or_delivery")
    }));
}

#[tokio::test]
async fn team_pull_authorized_reopen_requires_fresh_row_even_with_reopen_note() {
    for fresh in [false, true] {
        let project = "reopen-owner";
        let mut local = Task::new("cas-86eb-reopen".into(), "delivered".into());
        local.status = TaskStatus::Closed;
        local.closed_at = Some(chrono::Utc::now() - chrono::Duration::hours(1));
        local.updated_at = chrono::Utc::now() - chrono::Duration::minutes(2);
        local.close_reason = Some("delivered cycle".into());
        let mut remote = local.clone();
        remote.status = TaskStatus::Open;
        remote.closed_at = None;
        remote.close_reason = None;
        remote.updated_at += chrono::Duration::seconds(if fresh { 1 } else { -1 });
        remote.notes = format!(
            "[{}] Reopened: actor=supervisor reason=regression",
            chrono::Utc::now().format("%Y-%m-%d %H:%M")
        );
        let mut raw = serde_json::to_value(remote).unwrap();
        raw["project_id"] = serde_json::json!(project);
        raw["origin_project"] = serde_json::json!(project);
        let (_temp, result, store, _queue) = pull_team_fixtures_with_delivery(
            project,
            vec![raw],
            vec![local.clone()],
            Vec::new(),
            Vec::new(),
            1,
            Some(cas_types::WorkerDeliveryState::Delivered),
            None,
        )
        .await;
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert_eq!(
            store.get(&local.id).unwrap().status,
            if fresh {
                TaskStatus::Open
            } else {
                TaskStatus::Closed
            }
        );
        assert_eq!(result.pulled_tasks, usize::from(fresh));
    }
}
