use std::sync::Arc;

use super::fixtures::{
    decode_push_body,
    pull_team_fixtures_with_delivery,
};
use super::team_task_fixture;
use crate::SyncQueue;
use crate::syncer::*;
use crate::store::TaskStore;
use crate::types::{Task, TaskStatus};

/// GH #2318: start and park a team task through the production writer (each
/// transition queues its upsert), then lose the push to a newer cloud revision.
/// The parked local delivery outranks the cloud's older Open row, so the pull
/// skips applying it; that one pull must still rebase the rejected push on the
/// cloud revision, or the park never reaches the cloud.
#[tokio::test]
async fn one_pull_rebases_a_rejected_park_that_outranks_the_remote_open_row_gh_2318() {
    use crate::{CloudConfig, CloudSyncer, CloudSyncerConfig, EntityType};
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
            let detail = if crate::wire_revision(&task) == Some(state.1) {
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
