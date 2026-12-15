use std::sync::Arc;

use crate::cloud::SyncQueue;
use crate::cloud::syncer::SyncResult;
use crate::store::TaskStore;
use crate::types::Task;

pub(super) fn team_dependency_fixture(
    dependency: &crate::types::Dependency,
    project_id: &str,
    operation: Option<&str>,
) -> serde_json::Value {
    let mut raw = serde_json::to_value(dependency).unwrap();
    raw["id"] = serde_json::json!(format!(
        "{}:{}:{}",
        dependency.from_id, dependency.to_id, dependency.dep_type
    ));
    raw["project_id"] = serde_json::json!(project_id);
    if let Some(operation) = operation {
        raw["operation"] = serde_json::json!(operation);
    }
    raw
}

pub(super) async fn pull_team_task_fixtures(
    project_id: &str,
    tasks: Vec<serde_json::Value>,
    local_task: Option<Task>,
) -> (
    tempfile::TempDir,
    SyncResult,
    Arc<dyn TaskStore>,
    Arc<SyncQueue>,
) {
    pull_team_task_and_dependency_fixtures(
        project_id,
        tasks,
        local_task.into_iter().collect(),
        Vec::new(),
        Vec::new(),
    )
    .await
}

pub(super) async fn pull_team_task_and_dependency_fixtures(
    project_id: &str,
    tasks: Vec<serde_json::Value>,
    local_tasks: Vec<Task>,
    local_dependencies: Vec<crate::types::Dependency>,
    task_dependencies: Vec<serde_json::Value>,
) -> (
    tempfile::TempDir,
    SyncResult,
    Arc<dyn TaskStore>,
    Arc<SyncQueue>,
) {
    pull_team_task_and_dependency_fixtures_with_pull_count(
        project_id,
        tasks,
        local_tasks,
        local_dependencies,
        task_dependencies,
        1,
    )
    .await
}

pub(super) async fn pull_team_task_and_dependency_fixtures_with_pull_count(
    project_id: &str,
    tasks: Vec<serde_json::Value>,
    local_tasks: Vec<Task>,
    local_dependencies: Vec<crate::types::Dependency>,
    task_dependencies: Vec<serde_json::Value>,
    pull_count: usize,
) -> (
    tempfile::TempDir,
    SyncResult,
    Arc<dyn TaskStore>,
    Arc<SyncQueue>,
) {
    pull_team_fixtures_with_delivery(
        project_id,
        tasks,
        local_tasks,
        local_dependencies,
        task_dependencies,
        pull_count,
        None,
        None,
    )
    .await
}

pub(super) async fn pull_team_fixtures_with_delivery(
    project_id: &str,
    tasks: Vec<serde_json::Value>,
    local_tasks: Vec<Task>,
    local_dependencies: Vec<crate::types::Dependency>,
    task_dependencies: Vec<serde_json::Value>,
    pull_count: usize,
    delivery_state: Option<cas_types::WorkerDeliveryState>,
    live_owner: Option<cas_types::Agent>,
) -> (
    tempfile::TempDir,
    SyncResult,
    Arc<dyn TaskStore>,
    Arc<SyncQueue>,
) {
    use crate::cloud::{CloudConfig, CloudSyncer, CloudSyncerConfig};
    use crate::store::{
        open_rule_store_local, open_skill_store_local, open_store_local, open_task_store_local,
    };
    use tempfile::TempDir;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let team_id = "team-cas-2125";
    Mock::given(method("GET"))
        .and(path(format!("/api/teams/{team_id}/sync/pull")))
        .and(query_param("project_id", project_id))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": [],
            "tasks": tasks,
            "rules": [],
            "skills": [],
            "task_dependencies": task_dependencies,
            "pulled_at": "2026-09-01T12:00:00Z",
            "team_id": team_id,
            "status": "ok",
        })))
        .expect(pull_count as u64)
        .mount(&server)
        .await;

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
    let store = open_store_local(temp.path()).unwrap();
    let task_store = open_task_store_local(temp.path()).unwrap();
    for mut local_task in local_tasks {
        if local_task.origin_project.is_none() {
            local_task.origin_project = Some(project_id.to_string());
        }
        task_store.add(&local_task).unwrap();
    }
    if let Some(owner) = live_owner {
        use cas_store::{AgentStore, SupervisorQueueStore};
        let agents = cas_store::SqliteAgentStore::open(temp.path()).unwrap();
        agents.init().unwrap();
        agents.register(&owner).unwrap();
        let local = task_store.list(None).unwrap().into_iter().next().unwrap();
        assert!(matches!(
            agents.try_claim(&local.id, &owner.id, 600, None).unwrap(),
            cas_types::ClaimResult::Success { .. }
        ));
        let lifecycle = cas_store::SqliteSupervisorQueueStore::open(temp.path()).unwrap();
        lifecycle.init().unwrap();
        lifecycle
            .notify_idempotent(
                "owner-supervisor",
                "task_lifecycle",
                &serde_json::json!({"task_id": local.id, "transition": "task_started",
                "old_status": "open", "new_status": "in_progress", "actor": owner.id})
                .to_string(),
                cas_store::NotificationPriority::Normal,
                "live-owner-started",
            )
            .unwrap();
    }
    if let Some(state) = delivery_state {
        let local = task_store.list(None).unwrap().into_iter().next().unwrap();
        let input = cas_types::WorkerCompletionReceiptInput {
            task_id: local.id,
            worker_agent_id: "worker-replay".into(),
            repo_selector: "remote:github.com/org/replay".into(),
            source_branch: "factory/replay".into(),
            commit_sha: "a".repeat(40),
            merge_base_sha: "b".repeat(40),
            target_branch: "epic/replay".into(),
            target_sha: "c".repeat(40),
            proof_reference: "proof:replay".into(),
            scope_summary: "replay".into(),
            artifact_path: None,
        };
        let receipt =
            cas_store::build_worker_completion_receipt(&input, "replay", chrono::Utc::now());
        cas_store::create_worker_delivery(temp.path(), &receipt, state, "worker-replay").unwrap();
    }
    for dependency in local_dependencies {
        task_store.add_dependency(&dependency).unwrap();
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
    let mut result = SyncResult::default();
    for _ in 0..pull_count {
        result = syncer
            .pull_team(
                team_id,
                project_id,
                store.as_ref(),
                task_store.as_ref(),
                rule_store.as_ref(),
                skill_store.as_ref(),
            )
            .unwrap();
    }
    (temp, result, task_store, queue)
}

pub(super) fn decode_push_body(request: &wiremock::Request) -> serde_json::Value {
    use flate2::read::GzDecoder;
    use std::io::Read;

    let mut decoder = GzDecoder::new(request.body.as_slice());
    let mut decoded = Vec::new();
    if decoder.read_to_end(&mut decoded).is_ok() {
        if let Ok(value) = serde_json::from_slice(&decoded) {
            return value;
        }
    }
    serde_json::from_slice(&request.body).unwrap_or(serde_json::Value::Null)
}
