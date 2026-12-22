use std::sync::Arc;

use super::fixtures::{
    decode_push_body,
    pull_team_task_and_dependency_fixtures,
    pull_team_task_and_dependency_fixtures_with_pull_count,
    team_dependency_fixture,
};
use super::team_task_fixture;
use crate::SyncQueue;
use crate::syncer::*;
use crate::store::TaskStore;
use crate::types::{Task, TaskStatus};

#[tokio::test]
async fn team_pull_applies_and_deletes_task_dependencies_without_requeue() {
    use crate::types::{Dependency, DependencyType};

    let project_id = "dependency-project";
    let from = Task::new("cas-616e-from".to_string(), "from".to_string());
    let to = Task::new("cas-616e-to".to_string(), "to".to_string());
    let existing = Dependency::new(from.id.clone(), to.id.clone(), DependencyType::Related);
    let pulled = Dependency::new(to.id.clone(), from.id.clone(), DependencyType::Blocks);
    let delete = team_dependency_fixture(&existing, project_id, Some("delete"));
    let upsert = team_dependency_fixture(&pulled, project_id, None);

    let (_temp, result, task_store, queue) = pull_team_task_and_dependency_fixtures(
        project_id,
        Vec::new(),
        vec![from.clone(), to.clone()],
        vec![existing],
        vec![delete, upsert],
    )
    .await;

    assert!(
        result.errors.is_empty(),
        "unexpected dependency pull errors: {:?}",
        result.errors
    );
    assert_eq!(result.pulled_task_dependencies, 1);
    assert!(task_store.get_dependencies(&from.id).unwrap().is_empty());
    assert_eq!(task_store.get_dependencies(&to.id).unwrap().len(), 1);
    assert_eq!(
        task_store.get_dependencies(&to.id).unwrap()[0].dep_type,
        DependencyType::Blocks
    );
    assert!(queue.pending(10, 5).unwrap().is_empty());
}

#[tokio::test]
async fn team_pull_parks_dangling_task_dependency_without_error() {
    use crate::types::{Dependency, DependencyType};

    let project_id = "dependency-project";
    let from = Task::new("cas-616e-dangling-from".to_string(), "from".to_string());
    let missing = Dependency::new(
        from.id.clone(),
        "cas-616e-missing".to_string(),
        DependencyType::Blocks,
    );
    let dangling = team_dependency_fixture(&missing, project_id, None);

    let (_temp, result, task_store, _queue) = pull_team_task_and_dependency_fixtures(
        project_id,
        Vec::new(),
        vec![from.clone()],
        Vec::new(),
        vec![dangling],
    )
    .await;

    assert!(
        result.errors.is_empty(),
        "dangling dependency should be parked: {:?}",
        result.errors
    );
    assert_eq!(result.pulled_task_dependencies, 0);
    assert!(task_store.get_dependencies(&from.id).unwrap().is_empty());
}

#[tokio::test]
async fn heal_local_task_dependency_enqueues_team_upsert() {
    use crate::types::{Dependency, DependencyType};

    let project_id = "dependency-heal-project";
    let from = Task::new("cas-heal-local-from".to_string(), "from".to_string());
    let to = Task::new("cas-heal-local-to".to_string(), "to".to_string());
    let local = Dependency::new(from.id.clone(), to.id.clone(), DependencyType::Blocks);

    let (_temp, result, _task_store, queue) = pull_team_task_and_dependency_fixtures(
        project_id,
        Vec::new(),
        vec![from, to],
        vec![local],
        Vec::new(),
    )
    .await;

    assert_eq!(result.healed_task_dependencies_to_cloud, 1);
    assert_eq!(result.healed_task_dependencies_from_cloud, 0);
    let all_pending = queue.pending_for_team("team-cas-2125", 10, 5).unwrap();
    assert_eq!(all_pending.iter().filter(|row|row.entity_type==crate::EntityType::Task).count(),2,
        "both remote-missing endpoint tasks precede the edge");
    let pending=all_pending.into_iter().filter(|row|row.entity_type==crate::EntityType::TaskDependency).collect::<Vec<_>>();
    assert_eq!(pending.len(),1,"a local-only edge must be queued for team push");
    assert_eq!(
        pending[0].entity_id,
        "cas-heal-local-from:cas-heal-local-to:blocks"
    );
    assert_eq!(pending[0].operation, crate::SyncOperation::Upsert);
}

#[tokio::test]
async fn dependency_healer_skips_foreign_endpoint() {
    use crate::types::{Dependency, DependencyType};

    let project_id = "dependency-heal-project";
    let mut from = Task::new("cas-heal-owned-from".to_string(), "from".to_string());
    from.origin_project = Some(project_id.to_string());
    let mut to = Task::new("cas-heal-foreign-to".to_string(), "to".to_string());
    to.origin_project = Some("other-project".to_string());
    let edge = Dependency::new(from.id.clone(), to.id.clone(), DependencyType::Blocks);

    let (_temp, result, _task_store, queue) = pull_team_task_and_dependency_fixtures(
        project_id,
        Vec::new(),
        vec![from, to],
        vec![edge],
        Vec::new(),
    )
    .await;

    assert_eq!(result.healed_task_dependencies_to_cloud, 0);
    assert!(
        queue
            .pending_for_team("team-cas-2125", 10, 5)
            .unwrap()
            .is_empty()
    );
    let parks=queue.intentional_park_counts(Some("team-cas-2125"),5).unwrap();
    assert_eq!(parks.get("dependency_endpoint_foreign"),Some(&1));
    assert_eq!(queue.failed_count_for_team("team-cas-2125",5).unwrap(),0);
}

#[tokio::test]
async fn cas_cb74_repaired_dependency_identity_drains_after_restart() {
    use crate::{CloudConfig, CloudSyncerConfig};
    use crate::store::{open_store_local, open_task_store_local, open_rule_store_local, open_skill_store_local};
    use crate::types::{Dependency, DependencyType};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let project = "dependency-heal-project";
    let team = "team-cas-2125";
    let mut from = Task::new("cb74-owned".into(), "from".into());
    from.origin_project = Some(project.into());
    let mut to = Task::new("cb74-foreign".into(), "to".into());
    to.origin_project = Some("other-project".into());
    let edge = Dependency::new(from.id.clone(), to.id.clone(), DependencyType::Blocks);
    let (temp, _, tasks, queue) = pull_team_task_and_dependency_fixtures(
        project, vec![], vec![from, to.clone()], vec![edge], vec![],
    ).await;
    let original = queue.list_all(10).unwrap().remove(0);
    assert_eq!(original.last_reason.as_deref(), Some("dependency_endpoint_foreign"));
    let server = MockServer::start().await;
    Mock::given(method("GET")).and(path(format!("/api/teams/{team}/sync/pull")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"tasks":[], "task_dependencies":[]})))
        .mount(&server).await;
    Mock::given(method("POST")).and(path(format!("/api/teams/{team}/sync/push")))
        .respond_with(|request: &wiremock::Request| {
            let body = decode_push_body(request);
            let key = if body.get("tasks").is_some() { "tasks" } else { "task_dependencies" };
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"synced":{key:{"inserted":body[key].as_array().unwrap().len(),"updated":0,"skipped":0}}}))
        }).expect(2).mount(&server).await;
    let reopened = Arc::new(SyncQueue::open(temp.path()).unwrap());
    let syncer = CloudSyncer::new_for_project(reopened.clone(), CloudConfig {
        endpoint: server.uri(), token: Some("test-token".into()), ..Default::default()
    }, CloudSyncerConfig::default(), project.into(), temp.path());
    let store = open_store_local(temp.path()).unwrap();
    let rules = open_rule_store_local(temp.path()).unwrap();
    let skills = open_skill_store_local(temp.path()).unwrap();
    // A foreign endpoint must remain local, even across sync and restart.
    syncer.pull_team(team, project, store.as_ref(), tasks.as_ref(), rules.as_ref(), skills.as_ref()).unwrap();
    assert!(reopened.pending_for_team(team, 10, 5).unwrap().is_empty());
    assert_eq!(reopened.list_all(10).unwrap()[0].id, original.id);
    assert_eq!(reopened.list_all(10).unwrap()[0].created_at, original.created_at);
    assert_eq!(reopened.list_all(10).unwrap()[0].payload, original.payload);
    assert_eq!(tasks.get_dependencies("cb74-owned").unwrap().len(), 1);

    // Resetting a retry count cannot authorize a still-foreign endpoint.
    assert_eq!(reopened.retry_failed_for_reason("dependency_endpoint_foreign", 5).unwrap(), 1);
    assert_eq!(syncer.push_team(team).unwrap().pushed_task_dependencies, 0);
    assert_eq!(reopened.list_all(10).unwrap()[0].retry_count, 5);

    // Simulate an explicit, verified ownership repair; sync must revalidate it.
    to.origin_project = Some(project.into());
    tasks.update(&to).unwrap();
    // Request revalidation now rather than wait for the normal inventory
    // interval after the preceding refused attempt.
    assert_eq!(reopened.retry_failed_items(&[original.id], None, 5).unwrap(), 1);
    let tasks = open_task_store_local(temp.path()).unwrap();
    let repaired = syncer.pull_team(team, project, store.as_ref(), tasks.as_ref(), rules.as_ref(), skills.as_ref()).unwrap();
    assert_eq!(repaired.healed_task_dependencies_to_cloud, 1);
    let rows = reopened.pending_for_team(team, 10, 5).unwrap();
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|row| row.retry_count == 0));
    let repeated = syncer.pull_team(team, project, store.as_ref(), tasks.as_ref(), rules.as_ref(), skills.as_ref()).unwrap();
    assert_eq!(repeated.healed_task_dependencies_to_cloud, 0);
    assert_eq!(reopened.list_all(10).unwrap().len(), 3);
    let pushed = syncer.push_team(team).unwrap();
    assert_eq!(pushed.pushed_tasks, 2);
    assert_eq!(pushed.pushed_task_dependencies, 1);
    assert!(pushed.errors.is_empty(), "{:?}", pushed.errors);
    assert!(reopened.list_all(10).unwrap().is_empty());
    assert_eq!(syncer.push_team(team).unwrap().pushed_task_dependencies, 0);
    assert_eq!(tasks.get_dependencies("cb74-owned").unwrap().len(), 1);
}

#[tokio::test]
async fn heal_cloud_task_dependency_materializes_local_edge() {
    use crate::types::{Dependency, DependencyType};

    let project_id = "dependency-heal-project";
    let from = Task::new("cas-heal-cloud-from".to_string(), "from".to_string());
    let to = Task::new("cas-heal-cloud-to".to_string(), "to".to_string());
    let remote = Dependency::new(from.id.clone(), to.id.clone(), DependencyType::Related);
    let remote_wire = team_dependency_fixture(&remote, project_id, None);

    let (_temp, result, task_store, queue) = pull_team_task_and_dependency_fixtures(
        project_id,
        Vec::new(),
        vec![from, to],
        Vec::new(),
        vec![remote_wire],
    )
    .await;

    assert_eq!(result.healed_task_dependencies_to_cloud, 0);
    assert_eq!(result.healed_task_dependencies_from_cloud, 1);
    let dependencies = task_store.get_dependencies("cas-heal-cloud-from").unwrap();
    assert_eq!(dependencies.len(), 1);
    assert_eq!(dependencies[0].from_id, remote.from_id);
    assert_eq!(dependencies[0].to_id, remote.to_id);
    assert_eq!(dependencies[0].dep_type, remote.dep_type);
    assert!(
        queue
            .pending_for_team("team-cas-2125", 10, 5)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn heal_task_dependencies_with_matching_sets_is_quiet() {
    use crate::types::{Dependency, DependencyType};

    let project_id = "dependency-heal-project";
    let from = Task::new("cas-heal-match-from".to_string(), "from".to_string());
    let to = Task::new("cas-heal-match-to".to_string(), "to".to_string());
    let matching = Dependency::new(from.id.clone(), to.id.clone(), DependencyType::ParentChild);
    let remote_wire = team_dependency_fixture(&matching, project_id, None);

    let (_temp, result, task_store, queue) = pull_team_task_and_dependency_fixtures(
        project_id,
        Vec::new(),
        vec![from, to],
        vec![matching.clone()],
        vec![remote_wire],
    )
    .await;

    assert_eq!(result.healed_task_dependencies_to_cloud, 0);
    assert_eq!(result.healed_task_dependencies_from_cloud, 0);
    let dependencies = task_store.get_dependencies("cas-heal-match-from").unwrap();
    assert_eq!(dependencies.len(), 1);
    assert_eq!(dependencies[0].from_id, matching.from_id);
    assert_eq!(dependencies[0].to_id, matching.to_id);
    assert_eq!(dependencies[0].dep_type, matching.dep_type);
    assert!(
        queue
            .pending_for_team("team-cas-2125", 10, 5)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn heal_deleted_task_dependency_does_not_requeue_edge() {
    use crate::types::{Dependency, DependencyType};

    let project_id = "dependency-heal-project";
    let from = Task::new("cas-heal-delete-from".to_string(), "from".to_string());
    let to = Task::new("cas-heal-delete-to".to_string(), "to".to_string());
    let local = Dependency::new(from.id.clone(), to.id.clone(), DependencyType::Blocks);
    let mut delete_wire = team_dependency_fixture(&local, project_id, Some("delete"));
    delete_wire
        .as_object_mut()
        .expect("dependency fixture is an object")
        .remove("created_at");
    let stale_upsert = team_dependency_fixture(&local, project_id, None);

    let (_temp, result, task_store, queue) = pull_team_task_and_dependency_fixtures(
        project_id,
        Vec::new(),
        vec![from, to],
        vec![local],
        vec![delete_wire, stale_upsert],
    )
    .await;

    assert_eq!(result.healed_task_dependencies_to_cloud, 0);
    assert_eq!(result.healed_task_dependencies_from_cloud, 0);
    assert!(
        task_store
            .get_dependencies("cas-heal-delete-from")
            .unwrap()
            .is_empty()
    );
    assert!(
        queue
            .pending_for_team("team-cas-2125", 10, 5)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn heal_local_task_dependency_is_idempotent_across_pulls() {
    use crate::types::{Dependency, DependencyType};

    let project_id = "dependency-heal-project";
    let from = Task::new("cas-heal-repeat-from".to_string(), "from".to_string());
    let to = Task::new("cas-heal-repeat-to".to_string(), "to".to_string());
    let local = Dependency::new(from.id.clone(), to.id.clone(), DependencyType::Blocks);

    let (_temp, result, _task_store, queue) =
        pull_team_task_and_dependency_fixtures_with_pull_count(
            project_id,
            Vec::new(),
            vec![from, to],
            vec![local],
            Vec::new(),
            2,
        )
        .await;

    assert_eq!(result.healed_task_dependencies_to_cloud, 0);
    assert_eq!(result.healed_task_dependencies_from_cloud, 0);
    let pending = queue.pending_for_team("team-cas-2125", 10, 5).unwrap();
    assert_eq!(
        pending.len(),
        3,
        "repeated pulls must not duplicate endpoint or dependency rows"
    );
}

// ---------------------------------------------------------------------------
// GH #640 client half (cas-cf1f): deletion tombstones and snapshot-scoped heal.
//
// The cloud's `task_dependencies` collection is filtered by `since` exactly
// like every other entity, so an incremental envelope is NOT a statement about
// which edges the cloud holds. Diffing the full local edge set against it made
// every untouched local edge look cloud-missing and re-queued it on every pull
// (measured on this host: 1,371 rows enqueued by a single pull). Reconciliation
// therefore runs only against a complete snapshot, and received tombstones are
// persisted so a later local push cannot resurrect a deleted edge.
// ---------------------------------------------------------------------------

const TOMBSTONE_TEAM: &str = "team-cas-cf1f";

fn dependency_tombstone_fixture(
    dependency: &crate::types::Dependency,
    project_id: &str,
    deleted_at: chrono::DateTime<chrono::Utc>,
) -> serde_json::Value {
    // Shape pinned by petra-stella-cloud PR #60: the live row is updated in
    // place, so a tombstone keeps from_id/to_id/dep_type/created_at and adds
    // `deleted`/`deleted_at` while `updated_at` becomes the delete time.
    let mut raw = team_dependency_fixture(dependency, project_id, None);
    raw["deleted"] = serde_json::json!(true);
    raw["deleted_at"] = serde_json::json!(deleted_at.to_rfc3339());
    raw["updated_at"] = serde_json::json!(deleted_at.to_rfc3339());
    raw
}

struct DependencyPullFixture {
    _temp: tempfile::TempDir,
    result: SyncResult,
    task_store: Arc<dyn TaskStore>,
    queue: Arc<SyncQueue>,
    _server: wiremock::MockServer,
}

#[allow(clippy::too_many_arguments)]
async fn pull_team_dependency_scenario(
    project_id: &str,
    local_tasks: Vec<Task>,
    local_dependencies: Vec<crate::types::Dependency>,
    envelope_edges: Vec<serde_json::Value>,
    snapshot_edges: Option<Vec<serde_json::Value>>,
    expected_snapshot_calls: u64,
    watermark: Option<&str>,
    reconciled_at: Option<&str>,
    ledger: Vec<(String, chrono::DateTime<chrono::Utc>)>,
) -> DependencyPullFixture {
    use crate::{CloudConfig, CloudSyncer, CloudSyncerConfig};
    use crate::store::{
        open_rule_store_local, open_skill_store_local, open_store_local, open_task_store_local,
    };
    use tempfile::TempDir;
    use wiremock::matchers::{method, path, query_param, query_param_is_missing};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let envelope = ResponseTemplate::new(200).set_body_json(serde_json::json!({
        "entries": [],
        "tasks": [],
        "rules": [],
        "skills": [],
        "task_dependencies": envelope_edges,
        "pulled_at": "2026-09-03T18:00:00Z",
        "team_id": TOMBSTONE_TEAM,
        "status": "ok",
    }));
    // The incremental envelope and the reconciliation snapshot are separate
    // requests with disjoint matchers, so a test can prove which one ran.
    Mock::given(method("GET"))
        .and(path(format!("/api/teams/{TOMBSTONE_TEAM}/sync/pull")))
        .and(query_param("project_id", project_id))
        .and(query_param_is_missing("types"))
        .respond_with(envelope)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/api/teams/{TOMBSTONE_TEAM}/sync/pull")))
        .and(query_param("types", "task_dependencies"))
        .and(query_param_is_missing("since"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "task_dependencies": snapshot_edges.clone().unwrap_or_default(),
            "pulled_at": "2026-09-03T18:00:00Z",
            "team_id": TOMBSTONE_TEAM,
            "status": "ok",
        })))
        .expect(expected_snapshot_calls)
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path(format!("/api/teams/{TOMBSTONE_TEAM}/sync/pull")))
        .and(query_param("types", "tasks"))
        .and(query_param_is_missing("since"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"tasks":[]})))
        .mount(&server).await;

    let temp = TempDir::new().unwrap();
    // Pin the scratch root: the ephemeral-project guard refuses an unpinned
    // root under the temp directory, and a TempDir is exactly that.
    std::fs::write(
        temp.path().join("config.toml"),
        format!("[project]\ncanonical_id = \"{project_id}\"\n"),
    )
    .unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    if let Some(watermark) = watermark {
        queue
            .set_metadata(
                &format!("last_team_pull_at_{TOMBSTONE_TEAM}_{project_id}"),
                watermark,
            )
            .unwrap();
    }
    if let Some(reconciled_at) = reconciled_at {
        queue
            .set_metadata(
                &format!("last_dependency_reconcile_at_{TOMBSTONE_TEAM}_{project_id}"),
                reconciled_at,
            )
            .unwrap();
    }
    let store = open_store_local(temp.path()).unwrap();
    let task_store = open_task_store_local(temp.path()).unwrap();
    for mut task in local_tasks {
        if task.origin_project.is_none() {
            task.origin_project = Some(project_id.to_string());
        }
        task_store.add(&task).unwrap();
    }
    for dependency in &local_dependencies {
        task_store.add_dependency(dependency).unwrap();
    }
    for (entity_id, deleted_at) in ledger {
        let mut parts = entity_id.splitn(3, ':');
        let from_id = parts.next().unwrap_or_default().to_string();
        let to_id = parts.next().unwrap_or_default().to_string();
        let dep_type = parts.next().unwrap_or_default().to_string();
        queue
            .record_dependency_tombstone(&entity_id, &from_id, &to_id, &dep_type, deleted_at)
            .unwrap();
    }
    let rule_store = open_rule_store_local(temp.path()).unwrap();
    let skill_store = open_skill_store_local(temp.path()).unwrap();
    let syncer = CloudSyncer::new(
        Arc::clone(&queue),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".to_string()),
            ..Default::default()
        },
        CloudSyncerConfig::default(),
    );
    let result = syncer
        .pull_team(
            TOMBSTONE_TEAM,
            project_id,
            store.as_ref(),
            task_store.as_ref(),
            rule_store.as_ref(),
            skill_store.as_ref(),
        )
        .unwrap();

    DependencyPullFixture {
        _temp: temp,
        result,
        task_store,
        queue,
        _server: server,
    }
}

#[tokio::test]
async fn pulled_tombstone_deletes_the_local_edge_and_pins_it() {
    use crate::types::{Dependency, DependencyType};

    let project_id = "tombstone-project";
    let from = Task::new("cas-cf1f-from".to_string(), "from".to_string());
    let to = Task::new("cas-cf1f-to".to_string(), "to".to_string());
    let mut local = Dependency::new(from.id.clone(), to.id.clone(), DependencyType::ParentChild);
    local.created_at = chrono::Utc::now() - chrono::Duration::hours(4);
    let deleted_at = chrono::Utc::now() - chrono::Duration::hours(1);
    let tombstone = dependency_tombstone_fixture(&local, project_id, deleted_at);

    let fixture = pull_team_dependency_scenario(
        project_id,
        vec![from.clone(), to],
        vec![local.clone()],
        vec![tombstone],
        None,
        0,
        None,
        None,
        Vec::new(),
    )
    .await;

    assert!(
        fixture.result.errors.is_empty(),
        "unexpected errors: {:?}",
        fixture.result.errors
    );
    assert_eq!(fixture.result.deleted_task_dependencies, 1);
    assert!(
        fixture
            .task_store
            .get_dependencies(&from.id)
            .unwrap()
            .is_empty(),
        "the tombstoned edge must be gone locally"
    );
    let recorded = fixture
        .queue
        .dependency_tombstone("cas-cf1f-from:cas-cf1f-to:parent-child")
        .unwrap()
        .expect("the tombstone must be persisted so a later push cannot resurrect the edge");
    assert_eq!(recorded.timestamp(), deleted_at.timestamp());
    assert!(
        fixture
            .queue
            .pending_for_team(TOMBSTONE_TEAM, 10, 5)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn heal_never_repushes_an_edge_a_recorded_tombstone_deleted() {
    use crate::types::{Dependency, DependencyType};

    let project_id = "tombstone-project";
    let from = Task::new("cas-cf1f-stale-from".to_string(), "from".to_string());
    let to = Task::new("cas-cf1f-stale-to".to_string(), "to".to_string());
    let mut local = Dependency::new(from.id.clone(), to.id.clone(), DependencyType::Blocks);
    local.created_at = chrono::Utc::now() - chrono::Duration::days(2);
    let entity_id = "cas-cf1f-stale-from:cas-cf1f-stale-to:blocks".to_string();

    let fixture = pull_team_dependency_scenario(
        project_id,
        vec![from.clone(), to],
        vec![local],
        Vec::new(),
        None,
        0,
        None,
        None,
        vec![(entity_id, chrono::Utc::now() - chrono::Duration::hours(6))],
    )
    .await;

    assert_eq!(fixture.result.healed_task_dependencies_to_cloud, 0);
    assert_eq!(fixture.result.skipped_task_dependencies_by_tombstone, 1);
    assert!(
        fixture
            .queue
            .pending_for_team(TOMBSTONE_TEAM, 10, 5)
            .unwrap()
            .is_empty(),
        "a tombstoned edge must never be queued back to the cloud"
    );
    assert!(
        fixture
            .task_store
            .get_dependencies(&from.id)
            .unwrap()
            .is_empty(),
        "the local edge converges to deleted rather than lingering unsynced"
    );
}

#[tokio::test]
async fn heal_pushes_an_edge_recreated_after_its_tombstone() {
    use crate::types::{Dependency, DependencyType};

    let project_id = "tombstone-project";
    let from = Task::new("cas-cf1f-readd-from".to_string(), "from".to_string());
    let to = Task::new("cas-cf1f-readd-to".to_string(), "to".to_string());
    let mut local = Dependency::new(from.id.clone(), to.id.clone(), DependencyType::Blocks);
    local.created_at = chrono::Utc::now() - chrono::Duration::minutes(5);
    let entity_id = "cas-cf1f-readd-from:cas-cf1f-readd-to:blocks".to_string();

    let fixture = pull_team_dependency_scenario(
        project_id,
        vec![from.clone(), to],
        vec![local],
        Vec::new(),
        None,
        0,
        None,
        None,
        vec![(
            entity_id.clone(),
            chrono::Utc::now() - chrono::Duration::hours(3),
        )],
    )
    .await;

    assert_eq!(fixture.result.healed_task_dependencies_to_cloud, 1);
    assert_eq!(fixture.result.skipped_task_dependencies_by_tombstone, 0);
    let pending = fixture
        .queue
        .pending_for_team(TOMBSTONE_TEAM, 10, 5)
        .unwrap();
    assert_eq!(pending.len(), 3, "missing endpoint tasks accompany the edge");
    let pending=pending.into_iter().filter(|row|row.entity_type==crate::EntityType::TaskDependency).collect::<Vec<_>>();
    assert_eq!(pending.len(),1);
    assert_eq!(pending[0].entity_id, entity_id);
    assert!(
        fixture
            .queue
            .dependency_tombstone(&entity_id)
            .unwrap()
            .is_none(),
        "a newer local edge retires its tombstone"
    );
    assert_eq!(
        fixture.task_store.get_dependencies(&from.id).unwrap().len(),
        1
    );
}

#[tokio::test]
async fn incremental_pull_does_not_reheal_edges_outside_the_since_window() {
    use crate::types::{Dependency, DependencyType};

    let project_id = "tombstone-project";
    let from = Task::new("cas-cf1f-churn-from".to_string(), "from".to_string());
    let to = Task::new("cas-cf1f-churn-to".to_string(), "to".to_string());
    let local = Dependency::new(from.id.clone(), to.id.clone(), DependencyType::ParentChild);

    // Watermarked pull, reconciliation already done minutes ago: the partial
    // envelope must not be mistaken for the cloud's full edge set.
    let fixture = pull_team_dependency_scenario(
        project_id,
        vec![from, to],
        vec![local],
        Vec::new(),
        Some(Vec::new()),
        0,
        Some("2026-09-03T17:48:41.321Z"),
        Some(&(chrono::Utc::now() - chrono::Duration::minutes(10)).to_rfc3339()),
        Vec::new(),
    )
    .await;

    assert_eq!(fixture.result.healed_task_dependencies_to_cloud, 0);
    assert!(
        fixture
            .queue
            .pending_for_team(TOMBSTONE_TEAM, 10, 5)
            .unwrap()
            .is_empty(),
        "an incremental envelope must never re-queue the local edge set"
    );
}

#[tokio::test]
async fn incremental_pull_reconciles_against_the_full_snapshot_when_due() {
    use crate::types::{Dependency, DependencyType};

    let project_id = "tombstone-project";
    let from = Task::new("cas-cf1f-due-from".to_string(), "from".to_string());
    let to = Task::new("cas-cf1f-due-to".to_string(), "to".to_string());
    let local = Dependency::new(from.id.clone(), to.id.clone(), DependencyType::Blocks);

    let fixture = pull_team_dependency_scenario(
        project_id,
        vec![from, to],
        vec![local],
        Vec::new(),
        Some(Vec::new()),
        1,
        Some("2026-09-03T17:48:41.321Z"),
        Some(&(chrono::Utc::now() - chrono::Duration::days(1)).to_rfc3339()),
        Vec::new(),
    )
    .await;

    assert_eq!(fixture.result.healed_task_dependencies_to_cloud, 1);
    let pending = fixture
        .queue
        .pending_for_team(TOMBSTONE_TEAM, 10, 5)
        .unwrap();
    assert_eq!(pending.len(), 3, "missing endpoint tasks accompany the edge");
    let pending=pending.into_iter().filter(|row|row.entity_type==crate::EntityType::TaskDependency).collect::<Vec<_>>();
    assert_eq!(pending.len(),1);
    assert_eq!(
        pending[0].entity_id,
        "cas-cf1f-due-from:cas-cf1f-due-to:blocks"
    );
}

#[tokio::test]
async fn reconciliation_snapshot_tombstone_deletes_the_local_edge() {
    use crate::types::{Dependency, DependencyType};

    let project_id = "tombstone-project";
    let from = Task::new("cas-cf1f-snap-from".to_string(), "from".to_string());
    let to = Task::new("cas-cf1f-snap-to".to_string(), "to".to_string());
    let mut local = Dependency::new(from.id.clone(), to.id.clone(), DependencyType::Blocks);
    local.created_at = chrono::Utc::now() - chrono::Duration::days(1);
    let tombstone = dependency_tombstone_fixture(
        &local,
        project_id,
        chrono::Utc::now() - chrono::Duration::hours(2),
    );

    let fixture = pull_team_dependency_scenario(
        project_id,
        vec![from.clone(), to],
        vec![local],
        Vec::new(),
        Some(vec![tombstone]),
        1,
        Some("2026-09-03T17:48:41.321Z"),
        None,
        Vec::new(),
    )
    .await;

    assert_eq!(fixture.result.deleted_task_dependencies, 1);
    assert_eq!(fixture.result.healed_task_dependencies_to_cloud, 0);
    assert!(
        fixture
            .task_store
            .get_dependencies(&from.id)
            .unwrap()
            .is_empty()
    );
    assert!(
        fixture
            .queue
            .dependency_tombstone("cas-cf1f-snap-from:cas-cf1f-snap-to:blocks")
            .unwrap()
            .is_some()
    );
}

/// The Sep 29 repair queued an old edge whose unchanged endpoints had never
/// reached the team. Sorting the queue cannot publish rows that are absent.
#[tokio::test]
async fn cas_fd42_healing_stages_missing_historical_endpoint_tasks() {
    use crate::types::{Dependency, DependencyType};
    let project = "fd42-project";
    let mut child = Task::new("fd42-child".into(), "old child".into());
    child.status = TaskStatus::Closed;
    let mut parent = Task::new("fd42-parent".into(), "old parent".into());
    parent.status = TaskStatus::Closed;
    let edge = Dependency::new(
        child.id.clone(),
        parent.id.clone(),
        DependencyType::ParentChild,
    );
    let (_temp, result, _tasks, queue) = pull_team_task_and_dependency_fixtures(
        project,
        Vec::new(),
        vec![child, parent],
        vec![edge],
        Vec::new(),
    )
    .await;
    assert_eq!(result.healed_task_dependencies_to_cloud, 1);
    let pending = queue.pending_for_team("team-cas-2125", 10, 5).unwrap();
    let task_ids: std::collections::BTreeSet<_> = pending
        .iter()
        .filter(|row| row.entity_type == crate::EntityType::Task)
        .map(|row| row.entity_id.as_str())
        .collect();
    assert_eq!(
        task_ids,
        std::collections::BTreeSet::from(["fd42-child", "fd42-parent"]),
        "unchanged historical endpoints must be staged ahead of the healed edge"
    );
    assert_eq!(
        pending
            .iter()
            .filter(|row| row.entity_type == crate::EntityType::TaskDependency)
            .count(),
        1
    );
}

#[tokio::test]
async fn cas_fd42_existing_remote_endpoints_are_not_republished() {
    use crate::types::{Dependency, DependencyType};
    let project = "fd42-project";
    let remote = vec![
        team_task_fixture(
            "fd42-child",
            TaskStatus::Closed,
            project,
            project,
            chrono::Utc::now(),
        ),
        team_task_fixture(
            "fd42-parent",
            TaskStatus::Closed,
            project,
            project,
            chrono::Utc::now(),
        ),
    ];
    let locals = vec![
        Task::new("fd42-child".into(), "child".into()),
        Task::new("fd42-parent".into(), "parent".into()),
    ];
    let edge = Dependency::new(
        "fd42-child".into(),
        "fd42-parent".into(),
        DependencyType::ParentChild,
    );
    let (_temp, result, _tasks, queue) =
        pull_team_task_and_dependency_fixtures(project, remote, locals, vec![edge], Vec::new())
            .await;
    assert_eq!(result.healed_task_dependencies_to_cloud, 1);
    let rows = queue.pending_for_team("team-cas-2125", 10, 5).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].entity_type,
        crate::EntityType::TaskDependency
    );
}

/// Full and watermarked pulls use separate inventory requests. Seed the exact
/// terminal orphan shape, including a recent reconcile watermark.
pub(super) async fn fd42_repair_fixture(
    incremental: bool,
    inventory: serde_json::Value,
    delete_parent: bool,
) -> (
    tempfile::TempDir,
    Arc<SyncQueue>,
    SyncResult,
    CloudSyncer,
    wiremock::MockServer,
) {
    use crate::{CloudConfig, CloudSyncerConfig, EntityType, SyncOperation};
    use crate::store::{
        open_rule_store_local, open_skill_store_local, open_store_local, open_task_store_local,
    };
    use crate::types::{Dependency, DependencyType};
    use wiremock::matchers::{method, path, query_param, query_param_is_missing};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let server = MockServer::start().await;
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id=\"fd42-project\"\n",
    )
    .unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    let store = open_store_local(temp.path()).unwrap();
    let tasks = open_task_store_local(temp.path()).unwrap();
    for id in ["fd42-child", "fd42-parent"] {
        let mut task = Task::new(id.into(), id.into());
        task.origin_project = Some("fd42-project".into());
        task.status = TaskStatus::Closed;
        tasks.add(&task).unwrap();
    }
    let edge = Dependency::new(
        "fd42-child".into(),
        "fd42-parent".into(),
        DependencyType::ParentChild,
    );
    tasks.add_dependency(&edge).unwrap();
    let payload=serde_json::to_string(&serde_json::json!({"from_id":edge.from_id,"to_id":edge.to_id,"dep_type":"parent-child","created_at":edge.created_at,"origin_project":"fd42-project"})).unwrap();
    queue
        .enqueue_for_team(
            EntityType::TaskDependency,
            "fd42-child:fd42-parent:parent-child",
            SyncOperation::Upsert,
            Some(&payload),
            "fd42-team",
        )
        .unwrap();
    let row = queue.list_all(10).unwrap().pop().unwrap();
    queue
        .record_row_outcome(row.id, "rejected", Some("orphan_dependency"))
        .unwrap();
    queue.park_failed(row.id, "orphan_dependency", 5).unwrap();
    if delete_parent {
        queue
            .enqueue_for_team(
                EntityType::Task,
                "fd42-parent",
                SyncOperation::Delete,
                None,
                "fd42-team",
            )
            .unwrap();
    }
    if incremental {
        queue
            .set_metadata(
                "last_team_pull_at_fd42-team_fd42-project",
                "2026-09-30T00:00:00Z",
            )
            .unwrap();
        queue
            .set_metadata(
                "last_dependency_reconcile_at_fd42-team_fd42-project",
                &chrono::Utc::now().to_rfc3339(),
            )
            .unwrap();
    }
    let envelope = if incremental {
        serde_json::json!({"tasks":[],"task_dependencies":[]})
    } else {
        let mut value = inventory.clone();
        value["task_dependencies"] = serde_json::json!([]);
        value
    };
    Mock::given(method("GET"))
        .and(path("/api/teams/fd42-team/sync/pull"))
        .and(query_param_is_missing("types"))
        .respond_with(ResponseTemplate::new(200).set_body_json(envelope))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/teams/fd42-team/sync/pull"))
        .and(query_param("types", "task_dependencies"))
        .and(query_param_is_missing("since"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"task_dependencies":[]})),
        )
        .expect(if incremental { 1 } else { 0 })
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/teams/fd42-team/sync/pull"))
        .and(query_param("types", "tasks"))
        .and(query_param_is_missing("since"))
        .respond_with(ResponseTemplate::new(200).set_body_json(inventory))
        .expect(if incremental { 1 } else { 0 })
        .mount(&server)
        .await;
    let syncer = CloudSyncer::new_for_project(
        queue.clone(),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".into()),
            ..Default::default()
        },
        CloudSyncerConfig::default(),
        "fd42-project".into(),
        temp.path(),
    );
    let result = syncer
        .pull_team(
            "fd42-team",
            "fd42-project",
            store.as_ref(),
            tasks.as_ref(),
            open_rule_store_local(temp.path()).unwrap().as_ref(),
            open_skill_store_local(temp.path()).unwrap().as_ref(),
        )
        .unwrap();
    (temp, queue, result, syncer, server)
}

#[tokio::test]
async fn cas_fd42_watermarked_pull_repairs_terminal_orphan_backlog() {
    let (_temp, queue, result, _syncer, _server) =
        fd42_repair_fixture(true, serde_json::json!({"tasks":[]}), false).await;
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(result.healed_task_dependencies_to_cloud, 1);
    let rows = queue.pending_for_team("fd42-team", 10, 5).unwrap();
    assert_eq!(rows.len(), 3);
    let edge = rows
        .iter()
        .find(|row| row.entity_type == crate::EntityType::TaskDependency)
        .unwrap();
    assert_eq!(edge.retry_count, 0);
    assert_eq!(edge.last_reason, None);
}


#[tokio::test]
async fn cas_fd42_pending_endpoint_delete_keeps_edge_intentionally_parked() {
    let (_temp, queue, result, _syncer, _server) =
        fd42_repair_fixture(false, serde_json::json!({"tasks":[]}), true).await;
    assert_eq!(result.healed_task_dependencies_to_cloud, 0);
    let rows = queue.list_all(10).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        queue
            .intentional_park_counts(Some("fd42-team"), 5)
            .unwrap()
            .get("dependency_endpoint_deleted"),
        Some(&1)
    );
    assert_eq!(
        rows.iter()
            .filter(|row| row.entity_type == crate::EntityType::Task)
            .count(),
        1
    );
}

#[tokio::test]
async fn cas_fd42_remote_task_tombstone_keeps_edge_intentionally_parked() {
    let (_temp,queue,result,_syncer,_server)=fd42_repair_fixture(true,serde_json::json!({"tasks":[{"id":"fd42-parent","project_id":"fd42-project","deleted":true}]}),false).await;
    assert_eq!(result.healed_task_dependencies_to_cloud, 0);
    assert!(
        queue
            .pending_for_team("fd42-team", 10, 5)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        queue
            .intentional_park_counts(Some("fd42-team"), 5)
            .unwrap()
            .get("dependency_endpoint_deleted"),
        Some(&1)
    );
}

#[tokio::test]
async fn cas_fd42_failed_task_push_withholds_dependent_edge() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};
    let (_temp, queue, _result, syncer, server) =
        fd42_repair_fixture(false, serde_json::json!({"tasks":[]}), false).await;
    Mock::given(method("POST")).and(path("/api/teams/fd42-team/sync/push"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"synced":{"tasks":{"inserted":1,"updated":0,"skipped":1}},"rows":[
            {"entity_type":"tasks","id":"fd42-child","outcome":"rejected","reason":"scope_mismatch"},
            {"entity_type":"tasks","id":"fd42-parent","outcome":"inserted"}]})))
        .expect(1).mount(&server).await;
    let result = syncer.push_team("fd42-team").unwrap();
    assert_eq!(result.pushed_task_dependencies, 0);
    assert!(
        result
            .errors
            .iter()
            .any(|error| error.contains("scope_mismatch"))
    );
    let edge = queue
        .list_all(10)
        .unwrap()
        .into_iter()
        .find(|row| row.entity_type == crate::EntityType::TaskDependency)
        .unwrap();
    // cas-9b5d: a terminally parked endpoint withholds the edge by parking
    // it with a named reason, not by leaving it pending forever where it
    // could fill a push batch. Retrying scope_mismatch releases both.
    assert_eq!(edge.retry_count, 5);
    assert_eq!(
        edge.last_reason.as_deref(),
        Some("dependency_endpoint_unavailable")
    );
    let error = edge.last_error.unwrap();
    assert!(error.contains("fd42-child"), "{error}");
    assert!(error.contains("scope_mismatch"), "{error}");
}

#[tokio::test]
async fn cas_fd42_repaired_backlog_pushes_tasks_before_dependency() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};
    let (_temp, queue, _result, syncer, server) =
        fd42_repair_fixture(false, serde_json::json!({"tasks":[]}), false).await;
    Mock::given(method("POST")).and(path("/api/teams/fd42-team/sync/push"))
        .respond_with(|request:&wiremock::Request| {
            let body=decode_push_body(request);
            if body.get("tasks").is_some() {
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"synced":{"tasks":{"inserted":2,"updated":0,"skipped":0}}}))
            } else {
                assert!(body.get("task_dependencies").is_some(),"{body}");
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"synced":{"task_dependencies":{"inserted":1,"updated":0,"skipped":0}}}))
            }
        }).expect(2).mount(&server).await;
    let result = syncer.push_team("fd42-team").unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(result.pushed_tasks, 2);
    assert_eq!(result.pushed_task_dependencies, 1);
    assert!(queue.list_all(10).unwrap().is_empty());
    let requests = server.received_requests().await.unwrap();
    let writes = requests
        .iter()
        .filter(|request| request.method.as_str() == "POST")
        .collect::<Vec<_>>();
    assert!(decode_push_body(writes[0]).get("tasks").is_some());
    assert!(
        decode_push_body(writes[1])
            .get("task_dependencies")
            .is_some()
    );
}

/// cas-625f: a peer deleted an edge, then this machine recreated it. The late
/// tombstone removed the new edge and its queued push. Equal times still delete.
/// The response also carries a stale copy of the edge, and both rows may spell
/// the project differently.
#[tokio::test]
async fn an_older_delete_keeps_a_newer_local_edge_and_its_push() {
    use super::pull_rig::PullRig;
    use crate::types::{Dependency, DependencyType};

    let deleted_at = "2026-12-01T02:00:00Z";
    for team in [false, true] {
        for (created_at, origin, survives) in [
            ("2026-12-01T02:00:00.001Z", PullRig::PROJECT.to_string(), true),
            ("2026-12-01T02:00:00.001Z", format!("github.com/org/{}", PullRig::PROJECT), true),
            (deleted_at, PullRig::PROJECT.to_string(), false),
        ] {
            let rig = PullRig::new(team, &()).await;
            for id in ["cas-a", "cas-b"] {
                let mut task = Task::new(id.into(), id.into());
                task.origin_project = Some(PullRig::PROJECT.into());
                rig.tasks.add(&task).unwrap();
            }
            rig.queue.set_metadata(&rig.position_key(), "2026-12-01T01:00:00Z").unwrap();
            let scope = if team { format!("{}_", PullRig::TEAM) } else { "personal_".into() };
            rig.queue.set_metadata(
                &format!("last_dependency_reconcile_at_{scope}{}", PullRig::PROJECT),
                &chrono::Utc::now().to_rfc3339(),
            ).unwrap();
            let writer = crate::store::SyncingTaskStore::new(rig.tasks.clone(), rig.queue.clone())
                .with_cloud_config(Arc::new(crate::CloudConfig {
                    team_id: team.then(|| PullRig::TEAM.into()), team_only: team, ..Default::default()
                }));
            let mut edge = Dependency::new("cas-a".into(), "cas-b".into(), DependencyType::Blocks);
            edge.created_at = created_at.parse().unwrap();
            writer.add_dependency(&edge).unwrap();
            let queued = || rig.queue.list_all(10).unwrap().into_iter()
                .filter(|row| row.entity_type == crate::EntityType::TaskDependency).count();
            assert_eq!(queued(), 1);

            edge.created_at = "2026-12-01T01:00:00Z".parse().unwrap();
            let mut stale = team_dependency_fixture(&edge, PullRig::PROJECT, None);
            let mut delete = team_dependency_fixture(&edge, PullRig::PROJECT, Some("delete"));
            stale["origin_project"] = serde_json::json!(origin);
            delete["origin_project"] = serde_json::json!(origin);
            delete["deleted_at"] = serde_json::json!(deleted_at);
            rig.answer([serde_json::json!({
                "task_dependencies": [stale, delete], "pulled_at": "2026-12-01T03:00:00Z",
            })]);
            let result = rig.pull();

            assert!(result.errors.is_empty(), "{:?}", result.errors);
            let edges = rig.tasks.get_dependencies("cas-a").unwrap().len();
            assert_eq!((edges, queued()), (survives as usize, survives as usize), "team={team} {created_at} {origin}");
            assert_eq!(result.deleted_task_dependencies, !survives as usize);
            let tombstone = rig.queue.dependency_tombstone("cas-a:cas-b:blocks").unwrap();
            assert_eq!(tombstone.is_some(), !survives);
        }
    }
}
