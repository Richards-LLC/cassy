use std::sync::Arc;

use super::fixtures::{
    decode_push_body,
    pull_team_fixtures_with_delivery,
};
use super::team_task_fixture;
use crate::{EntityType, SyncQueue};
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
    use crate::{CloudConfig, CloudSyncer, CloudSyncerConfig};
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

const TEAM_NOTE: &str = "a teammate's note";
const CLOSE_NOTE: &str = "closed with proof";

/// A closed team task whose upload Cloud refused: the revision last seen here
/// (4) came from the personal scope, and the team row is at 1. A dependent
/// edge waits for the task. The task was edited again after the refusal.
/// `given_up`: an earlier full pull parked the row and moved the pull position
/// past it, and an operator then retried the queue.
/// `team_only`: false queues every edit for the personal scope too.
async fn refused_team_close(given_up: bool, team_only: bool) -> (
    super::pull_rig::PullRig,
    Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
    serde_json::Value,
) {
    use super::pull_rig::PullRig;
    use crate::types::{Dependency, DependencyType};
    let rig = PullRig::new(true, &()).await;
    let accepted = rig.accept_pushes(Some(1)).await;
    let old = chrono::Utc::now() - chrono::Duration::hours(2);
    let mut task = Task::new("cas-closed".into(), "closed here".into());
    task.origin_project = Some(PullRig::PROJECT.into());
    task.status = TaskStatus::InProgress;
    (task.created_at, task.updated_at) = (old, old);
    let next = Task { id: "cas-next".into(), title: "dependent".into(), ..task.clone() };
    rig.tasks.add(&task).unwrap();
    rig.tasks.add(&next).unwrap();
    rig.queue.record_revision(EntityType::Task, &task.id, 4).unwrap();
    let mut wire = PullRig::owned(&task);
    wire["revision"] = serde_json::json!("1");
    wire["notes"] = serde_json::json!(TEAM_NOTE);
    rig.answer([serde_json::json!({
        "tasks": [wire.clone(), PullRig::owned(&next)], "task_dependencies": [],
        "pulled_at": "2026-12-01T01:00:00Z",
    })]);

    let mut config = rig.cloud_config();
    Arc::make_mut(&mut config).team_only = team_only;
    let writer = crate::store::SyncingTaskStore::new(rig.tasks.clone(), rig.queue.clone())
        .with_cloud_config(config);
    writer.add_dependency(&Dependency::new(next.id, task.id.clone(), DependencyType::Blocks)).unwrap();
    task.status = TaskStatus::Closed;
    task.closed_at = Some(chrono::Utc::now());
    task.notes = CLOSE_NOTE.into();
    writer.update(&task).unwrap();
    let refused = rig.push();
    assert_eq!((refused.pushed_tasks, refused.pushed_task_dependencies), (0, 0));
    let mut task = rig.tasks.get(&task.id).unwrap();
    task.description = "edited after the refusal".into();
    writer.update(&task).unwrap();
    if given_up {
        rig.queue.park_revision_conflicts(EntityType::Task, &task.id, Some(super::pull_rig::PullRig::TEAM), 5, Some("closed")).unwrap();
        rig.queue.set_metadata(&rig.position_key(), "2026-12-01T00:00:00Z").unwrap();
        assert_eq!(rig.queue.retry_failed(5).unwrap(), 2);
    }
    (rig, accepted, wire)
}

/// A pull kept the local close but not the team row's lower revision, so every
/// later push of the close was refused and its dependents never left. With a
/// pull position already past the row, no pull asked for it again either.
#[tokio::test]
async fn a_pull_settles_a_refused_close_on_the_lower_team_revision() {
    for given_up in [false, true] {
        let (rig, accepted, _) = refused_team_close(given_up, true).await;

        let pulled = rig.pull();
        assert_eq!(pulled.errors, Vec::<String>::new(), "given_up={given_up}");
        assert!(!rig.pull_queries().await[0].contains("since="), "given_up={given_up}");
        let local = rig.tasks.get("cas-closed").unwrap();
        assert_eq!(local.status, TaskStatus::Closed);
        assert_eq!(rig.queue.revision(EntityType::Task, "cas-closed").unwrap(), Some(1));

        let pushed = rig.push();
        assert_eq!(pushed.errors, Vec::<String>::new(), "given_up={given_up}");
        assert_eq!((pushed.pushed_tasks, pushed.pushed_task_dependencies), (1, 1));
        assert!(rig.queue.list_all(10).unwrap().is_empty());
        let mut sent = accepted.lock().unwrap()[0].clone();
        assert_eq!((&sent["status"], &sent["revision"]), (&"closed".into(), &"1".into()));
        assert_eq!(sent["description"], "edited after the refusal");
        assert_eq!(sent["notes"], serde_json::json!(local.notes));
        let mut notes: Vec<_> = local.notes.split("\n\n").collect();
        notes.sort_unstable();
        assert_eq!(notes, [TEAM_NOTE, CLOSE_NOTE]);

        // Cloud sends the accepted close back: nothing is left to upload.
        sent["revision"] = "2".into();
        sent["project_id"] = super::pull_rig::PullRig::PROJECT.into();
        rig.answer([serde_json::json!({"tasks": [sent], "pulled_at": "2026-12-01T02:00:00Z"})]);
        assert_eq!(rig.pull().errors, Vec::<String>::new());
        rig.push();
        assert_eq!(accepted.lock().unwrap().len(), 1, "the close was uploaded twice");
        assert_eq!(rig.tasks.get("cas-closed").unwrap().status, TaskStatus::Closed);
    }
}

/// Only this scope's own row, with a revision, settles the refused close.
#[tokio::test]
async fn a_refused_close_stays_unresolved_without_authority() {
    for case in ["foreign", "no revision", "other scope"] {
        let (mut rig, _, mut wire) = refused_team_close(false, true).await;
        match case {
            "foreign" => wire["origin_project"] = "elsewhere".into(),
            "no revision" => drop(wire.as_object_mut().unwrap().remove("revision")),
            // The personal scope is at the revision stored here.
            _ => {
                rig.team = false;
                wire["revision"] = "4".into();
            }
        }
        rig.answer([serde_json::json!({"tasks": [wire], "pulled_at": "2026-12-01T01:00:00Z"})]);
        rig.pull();
        assert_eq!(rig.tasks.get("cas-closed").unwrap().status, TaskStatus::Closed, "{case}");
        assert_eq!(rig.queue.revision(EntityType::Task, "cas-closed").unwrap(), Some(4), "{case}");
        let row = rig.queue.list_all(10).unwrap().into_iter().find(|row| row.entity_id == "cas-closed").unwrap();
        let outcome = if rig.team { "reconciliation_required" } else { "rejected" };
        assert_eq!(
            (row.last_reason.as_deref(), row.last_outcome.as_deref()),
            (Some("revision_conflict"), Some(outcome)), "{case}",
        );
    }
}

/// The queued uploads of the closed task: the personal one, then the team's.
fn queued_closes(rig: &super::pull_rig::PullRig) -> [crate::QueuedSync; 2] {
    let mut rows: Vec<_> = rig.queue.list_all(10).unwrap().into_iter()
        .filter(|row| row.entity_id == "cas-closed").collect();
    rows.sort_by_key(|row| row.team_id.clone().unwrap_or_default());
    rows.try_into().unwrap()
}

/// `cas cloud pull --full` reads the personal scope first. Its revision, equal
/// to the stored one or above it, settled the team's refusal: the team pull
/// after it saw none, kept the base, and the close was refused for good.
#[tokio::test]
async fn a_personal_pull_leaves_the_refused_team_close_to_the_team_pull() {
    for personal in ["4", "5"] {
        let (mut rig, accepted, wire) = refused_team_close(false, false).await;
        let mut row = wire.clone();
        row["revision"] = personal.into();
        let team_body = rig.bodies.lock().unwrap()[0].clone();
        rig.answer([serde_json::json!({"tasks": [row], "pulled_at": "2026-12-01T01:00:00Z"})]);
        rig.team = false;
        rig.pull();
        let [_, team] = queued_closes(&rig);
        assert_eq!((team.last_reason.as_deref(), team.last_outcome.as_deref()), (Some("revision_conflict"), Some("rejected")));

        rig.team = true;
        rig.answer([team_body]);
        assert_eq!(rig.pull().errors, Vec::<String>::new(), "personal={personal}");
        let pushed = rig.push();
        assert_eq!((pushed.pushed_tasks, pushed.pushed_task_dependencies), (1, 1), "personal={personal}");
        assert_eq!(accepted.lock().unwrap()[0]["revision"], "1");
    }
}

/// A team pull, whether it settles the team's refusal or not, says nothing
/// about the personal upload: its text, retries and refusal stay.
#[tokio::test]
async fn a_team_pull_leaves_the_held_personal_upload_as_it_is() {
    let (rig, accepted, mut wire) = refused_team_close(false, false).await;
    rig.sql("UPDATE sync_queue SET last_reason = 'revision_conflict', last_outcome = 'rejected', retry_count = 2
             WHERE team_id = '' AND entity_type = 'task'");
    let held = |rig| format!("{:?}", queued_closes(rig)[0]);
    let before = held(&rig);
    let team_body = rig.bodies.lock().unwrap()[0].clone();
    wire.as_object_mut().unwrap().remove("revision");
    rig.answer([serde_json::json!({"tasks": [wire], "pulled_at": "2026-12-01T01:00:00Z"})]);
    rig.pull();
    assert_eq!(queued_closes(&rig)[1].last_outcome.as_deref(), Some("reconciliation_required"));
    assert_eq!(held(&rig), before, "unresolved team pull");

    rig.queue.retry_failed(5).unwrap();
    rig.answer([team_body]);
    assert_eq!(rig.pull().errors, Vec::<String>::new());
    assert_eq!(queued_closes(&rig)[1].last_reason, None);
    assert_eq!(held(&rig), before, "settled team pull");
    assert_eq!(rig.push().pushed_tasks, 1);
    assert_eq!(accepted.lock().unwrap()[0]["revision"], "1");
}

/// A park that only the personal scope refused is no refused team park, whose
/// text a team pull replaces with Cloud's.
#[tokio::test]
async fn a_park_refused_in_the_personal_scope_keeps_its_text_in_a_team_pull() {
    let (rig, _, mut wire) = refused_team_close(false, false).await;
    let mut parked = rig.tasks.get("cas-closed").unwrap();
    parked.status = TaskStatus::AwaitingMerge;
    parked.closed_at = None;
    rig.tasks.update(&parked).unwrap();
    rig.sql("UPDATE sync_queue SET last_reason = IIF(team_id = '', 'revision_conflict', NULL)");
    wire["revision"] = "8".into();
    rig.answer([serde_json::json!({"tasks": [wire], "pulled_at": "2026-12-01T01:00:00Z"})]);
    rig.pull();
    let kept = rig.tasks.get("cas-closed").unwrap();
    assert_eq!((kept.status, kept.description), (TaskStatus::AwaitingMerge, parked.description));
}

/// A sync pushes before it pulls. The round whose pull settles the refusal also
/// sends the close and the edge that waited for it.
#[tokio::test]
async fn one_sync_delivers_a_refused_close_and_its_dependent_edge() {
    let (mut rig, accepted, _) = refused_team_close(false, true).await;
    let synced = rig.sync();
    assert_eq!((synced.pushed_tasks, synced.pushed_task_dependencies), (1, 1), "{:?}", synced.errors);
    assert!(rig.queue.list_all(10).unwrap().is_empty());
    let mut sent = accepted.lock().unwrap()[0].clone();
    assert_eq!((&sent["status"], &sent["revision"]), (&"closed".into(), &"1".into()));

    sent["revision"] = "2".into();
    sent["project_id"] = super::pull_rig::PullRig::PROJECT.into();
    rig.answer([serde_json::json!({"tasks": [sent], "pulled_at": "2026-12-01T02:00:00Z"})]);
    assert_eq!(rig.sync().errors, Vec::<String>::new());
    assert_eq!(accepted.lock().unwrap().len(), 1, "the close was uploaded twice");
}
