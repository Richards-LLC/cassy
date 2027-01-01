use std::sync::Arc;

use super::fixtures::{
    pull_team_task_fixtures,
    pull_team_task_and_dependency_fixtures_with_pull_count,
};
use super::team_task_fixture;
use crate::SyncQueue;
use crate::syncer::*;
use crate::store::TaskStore;
use crate::types::{Task, TaskStatus};

// ---------------------------------------------------------------------------
// Cross-project team-task ownership (cas-2125).
// ---------------------------------------------------------------------------

#[tokio::test]
async fn team_pull_duplicate_task_id_prefers_owner_closed_row() {
    let now = chrono::Utc::now();
    let tasks = vec![
        // The owner row is older and keyed by the owner project. The foreign
        // replica row is newer and active; wire order must not decide status.
        team_task_fixture(
            "cas-2125-owner-closed",
            TaskStatus::Closed,
            "owner-project",
            "owner-project",
            now - chrono::Duration::hours(1),
        ),
        team_task_fixture(
            "cas-2125-owner-closed",
            TaskStatus::Open,
            "replica-project",
            "owner-project",
            now,
        ),
    ];
    let (_temp, result, task_store, queue) =
        pull_team_task_fixtures("owner-project", tasks, None).await;

    assert!(
        result.errors.is_empty(),
        "unexpected pull errors: {:?}",
        result.errors
    );
    let task = task_store.get("cas-2125-owner-closed").unwrap();
    assert_eq!(task.status, TaskStatus::Closed);
    assert_eq!(task.origin_project.as_deref(), Some("owner-project"));
    let conflicts = queue.list_conflicts(10).unwrap();
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0].strategy, "owner_wins");
    assert!(conflicts[0].discarded_row_json.contains("replica-project"));
}

#[tokio::test]
async fn team_pull_single_foreign_open_row_is_parked_before_local_insert() {
    let task = team_task_fixture(
        "cas-2125-foreign-absent",
        TaskStatus::Open,
        "foreign-project",
        "foreign-project",
        chrono::Utc::now(),
    );
    let (_temp, result, task_store, _queue) =
        pull_team_task_and_dependency_fixtures_with_pull_count(
            "replica-project",
            vec![task],
            Vec::new(),
            Vec::new(),
            Vec::new(),
            2,
        )
        .await;

    assert!(
        result.errors.is_empty(),
        "unexpected pull errors: {:?}",
        result.errors
    );
    assert!(
        task_store.get("cas-2125-foreign-absent").is_err(),
        "foreign team task must be parked instead of becoming doctor contamination"
    );
}

#[tokio::test]
async fn team_pull_materializes_an_accepted_proposal_from_target_scope() {
    let mut task = team_task_fixture(
        "cas-0123456789abcdef",
        TaskStatus::Open,
        "target-project",
        "origin-project",
        chrono::Utc::now(),
    );
    task["proposal_provenance"] = serde_json::json!({
        "server_attested": {
            "proposal_id": "proposal-1",
            "target_task_id": "cas-0123456789abcdef",
            "creator_user_id": "user-1",
            "team_id": "team-cas-2125",
            "origin_project_canonical_id": "origin-project",
            "target_project_canonical_id": "target-project",
            "received_at": "2026-08-13T12:00:00Z",
            "client_request_id": "request-1"
        },
        "client_asserted": {}
    });

    // 2027-01-01: the proposer's client sent null for a field that is not
    // optional. The row was quarantined and no board or staffing plan saw it.
    task["delivery_mode"] = serde_json::Value::Null;

    let (_temp, result, task_store, queue) =
        pull_team_task_fixtures("target-project", vec![task], None).await;

    assert!(
        result.errors.is_empty(),
        "unexpected pull errors: {:?}",
        result.errors
    );
    assert_eq!(result.pulled_tasks, 1);
    assert_eq!(queue.quarantined_count(crate::QUARANTINE_TASK).unwrap(), 0);
    let task = task_store
        .get("cas-0123456789abcdef")
        .expect("accepted target task must be locally visible after team pull");
    assert_eq!(task.status, TaskStatus::Open);
    assert_eq!(task.origin_project.as_deref(), Some("origin-project"));
    assert!(task.notes.contains("proposal_id: \"proposal-1\""));
}

/// cas-a8e2: Cloud echoes `received_at` in another format than the accept
/// response did. A local row whose notes already hold the accept-time block,
/// pulled with a remote row whose notes carry two copies, ends with exactly one
/// provenance block, so the row executes in its target (cas-8a252).
#[tokio::test]
async fn team_pull_keeps_one_provenance_block_across_received_at_formats_cas_a8e2() {
    let attested = |received_at: &str| {
        serde_json::json!({
            "server_attested": {
                "proposal_id": "proposal-1",
                "target_task_id": "cas-0123456789abcdef",
                "creator_user_id": "user-1",
                "team_id": "team-cas-2125",
                "origin_project_canonical_id": "origin-project",
                "target_project_canonical_id": "target-project",
                "received_at": received_at,
                "client_request_id": "request-1"
            },
            "client_asserted": {}
        })
    };
    let rendered = |received_at: &str| {
        let mut raw = serde_json::json!({"notes": "", "proposal_provenance": attested(received_at)});
        render_task_proposal_provenance(&mut raw);
        raw["notes"].as_str().unwrap().to_string()
    };
    let earlier = chrono::Utc::now() - chrono::Duration::minutes(5);
    let mut local = Task::new("cas-0123456789abcdef".into(), "task cas-0123456789abcdef".into());
    local.origin_project = Some("origin-project".into());
    local.updated_at = earlier;
    local.notes = format!("[2026-10-17 21:30] accepted\n\n{}", rendered("2026-10-17T21:26:11.708274+00:00"));
    let mut task = team_task_fixture(
        "cas-0123456789abcdef",
        TaskStatus::Open,
        "target-project",
        "origin-project",
        chrono::Utc::now(),
    );
    let space = "2026-10-17 21:26:11.708274+00";
    task["notes"] = serde_json::json!(format!("{}\n\n{}", rendered("2026-10-17T21:26:11.708274+00:00"), rendered(space)));
    task["proposal_provenance"] = attested(space);

    let (_temp, result, task_store, _queue) =
        pull_team_task_fixtures("target-project", vec![task], Some(local)).await;

    assert!(result.errors.is_empty(), "unexpected pull errors: {:?}", result.errors);
    let task = task_store.get("cas-0123456789abcdef").unwrap();
    assert_eq!(task.notes.matches("--- BEGIN SERVER-ATTESTED PROPOSAL PROVENANCE ---").count(), 1, "{}", task.notes);
    assert_eq!(task.notes.matches("--- BEGIN CLIENT-ASSERTED PROPOSAL PROVENANCE ---").count(), 1, "{}", task.notes);
    assert!(task.notes.contains("[2026-10-17 21:30] accepted"), "ordinary notes survive: {}", task.notes);
}


/// cas-7a63: the cloud stamps `project_id` with the requested scope, so a
/// row without its own origin must not inherit the puller's project.
#[tokio::test]
async fn team_pull_null_origin_row_is_parked_not_stamped_with_the_puller_project() {
    let mut task = serde_json::to_value(Task::new(
        "cas-a1cf-null-origin".to_string(),
        "legacy row with only a scope stamp".to_string(),
    ))
    .unwrap();
    task["origin_project"] = serde_json::Value::Null;
    task["project_id"] = serde_json::json!("server-project");

    let (_temp, result, task_store, queue) =
        pull_team_task_fixtures("server-project", vec![task], None).await;

    assert!(
        result.errors.is_empty(),
        "unexpected pull errors: {:?}",
        result.errors
    );
    assert_eq!(result.pulled_tasks, 0);
    assert!(
        task_store.get("cas-a1cf-null-origin").is_err(),
        "an originless row must be parked, never stamped with the requested scope"
    );
    let conflicts = queue.list_conflicts(10).unwrap();
    assert!(conflicts.iter().any(|conflict| {
        conflict.entity_id == "cas-a1cf-null-origin" && conflict.strategy == "pull_missing_origin"
    }));
}

/// A foreign project's closed task that shares a short id with a live local
/// task, arriving without `origin_project` and carrying the scope echo
/// `project_id = <puller>`. This is the 2026-09-24 team pull (GH #1000) that
/// replaced cas-f539 and cas-d852.
fn foreign_legacy_row_with_scope_echo(id: &str, scope: &str) -> serde_json::Value {
    let mut foreign = Task::new(
        id.to_string(),
        "E1.8 — Migrate refund readers to read from payments".to_string(),
    );
    foreign.status = TaskStatus::Closed;
    foreign.close_reason = Some("payments refund readers migrated".to_string());
    foreign.closed_at = Some(chrono::Utc::now());
    foreign.updated_at = chrono::Utc::now();
    let mut raw = serde_json::to_value(foreign).unwrap();
    raw["origin_project"] = serde_json::Value::Null;
    raw["project_id"] = serde_json::json!(scope);
    raw
}

fn local_owned_task(id: &str, origin: &str) -> Task {
    let mut local = Task::new(
        id.to_string(),
        "hub-web: reconnecting status stays in the composer".to_string(),
    );
    local.origin_project = Some(origin.to_string());
    local.description = "local work in flight".to_string();
    local.updated_at = chrono::Utc::now() - chrono::Duration::hours(1);
    local
}

fn assert_local_task_untouched(task_store: &Arc<dyn TaskStore>, expected: &Task) {
    let stored = task_store.get(&expected.id).unwrap();
    assert_eq!(stored.title, expected.title);
    assert_eq!(stored.description, expected.description);
    assert_eq!(stored.status, TaskStatus::Open);
    assert_eq!(stored.close_reason, None);
    assert_eq!(stored.origin_project, expected.origin_project);
    assert!(
        !stored.notes.contains("CAS_SYNC_STATUS"),
        "no sync status provenance may be appended to the local task: {}",
        stored.notes
    );
}

#[tokio::test]
async fn team_pull_never_overwrites_a_local_task_with_a_colliding_unattributed_row() {
    let local = local_owned_task("cas-f539", "p");
    let (_temp, result, task_store, queue) = pull_team_task_fixtures(
        "p",
        vec![foreign_legacy_row_with_scope_echo("cas-f539", "p")],
        Some(local.clone()),
    )
    .await;

    assert!(
        result.errors.is_empty(),
        "unexpected pull errors: {:?}",
        result.errors
    );
    assert_eq!(result.pulled_tasks, 0);
    assert!(result.task_status_transitions.is_empty());
    assert_local_task_untouched(&task_store, &local);
    assert!(
        queue.quarantined_ids("task").unwrap().is_empty(),
        "quarantining the bare id would hide the local task from the board"
    );
    assert_eq!(
        queue.pull_id_collisions(None).unwrap().into_iter().map(|(id, _)| id).collect::<Vec<_>>(),
        ["cas-f539"]
    );
    let conflict = queue
        .list_conflicts(10)
        .unwrap()
        .into_iter()
        .find(|conflict| conflict.strategy == crate::PULL_ID_COLLISION)
        .expect("the foreign row is kept in the conflict journal");
    assert_eq!(conflict.winner_side, "local");
    assert!(
        conflict
            .discarded_row_json
            .contains("payments refund readers")
    );
}

#[tokio::test]
async fn team_pull_foreign_origin_collision_keeps_the_local_task_on_the_board() {
    let local = local_owned_task("cas-20a3", "p");
    let foreign = team_task_fixture(
        "cas-20a3",
        TaskStatus::Closed,
        "p",
        "gabber-studio",
        chrono::Utc::now(),
    );
    let (_temp, result, task_store, queue) =
        pull_team_task_fixtures("p", vec![foreign], Some(local.clone())).await;

    assert!(
        result.errors.is_empty(),
        "unexpected pull errors: {:?}",
        result.errors
    );
    assert_local_task_untouched(&task_store, &local);
    assert!(queue.quarantined_ids("task").unwrap().is_empty());
    assert_eq!(
        queue.pull_id_collisions(None).unwrap().into_iter().map(|(id, _)| id).collect::<Vec<_>>(),
        ["cas-20a3"]
    );
}

#[tokio::test]
async fn team_pull_stale_legacy_copy_of_the_same_task_is_not_reported_as_a_collision() {
    let local = local_owned_task("cas-9d1e", "p");
    let mut legacy = serde_json::to_value(local.clone()).unwrap();
    legacy["origin_project"] = serde_json::Value::Null;
    legacy["project_id"] = serde_json::json!("p");
    legacy["status"] = serde_json::json!("closed");
    let (_temp, result, task_store, queue) =
        pull_team_task_fixtures("p", vec![legacy], Some(local.clone())).await;

    assert!(
        result.errors.is_empty(),
        "unexpected pull errors: {:?}",
        result.errors
    );
    assert_local_task_untouched(&task_store, &local);
    assert!(queue.quarantined_ids("task").unwrap().is_empty());
    assert!(queue.pull_id_collisions(None).unwrap().is_empty());
}

#[tokio::test]
async fn team_pull_unattributed_row_without_a_local_task_stays_quarantined() {
    let (_temp, result, task_store, queue) = pull_team_task_fixtures(
        "p",
        vec![foreign_legacy_row_with_scope_echo("cas-9cfa", "p")],
        None,
    )
    .await;

    assert!(
        result.errors.is_empty(),
        "unexpected pull errors: {:?}",
        result.errors
    );
    assert!(
        task_store.get("cas-9cfa").is_err(),
        "a foreign legacy row must not be materialized under the puller's project"
    );
    assert!(queue.quarantined_ids("task").unwrap().contains("cas-9cfa"));
    assert!(queue.pull_id_collisions(None).unwrap().is_empty());
}

#[tokio::test]
async fn team_pull_task_without_any_project_identity_is_parked() {
    let mut task = serde_json::to_value(Task::new(
        "cas-a1cf-no-identity".to_string(),
        "unattributed task".to_string(),
    ))
    .unwrap();
    task["origin_project"] = serde_json::Value::Null;
    task.as_object_mut().unwrap().remove("project_id");
    task.as_object_mut().unwrap().remove("project_canonical_id");

    let (_temp, result, task_store, _queue) =
        pull_team_task_fixtures("requested-project", vec![task], None).await;

    assert!(
        result.errors.is_empty(),
        "unexpected pull errors: {:?}",
        result.errors
    );
    assert!(
        task_store.get("cas-a1cf-no-identity").is_err(),
        "a task without an origin or server project must remain parked"
    );
}

#[tokio::test]
async fn team_pull_foreign_open_row_cannot_reopen_local_owner_close() {
    let now = chrono::Utc::now();
    let tasks = vec![team_task_fixture(
        "cas-2125-local-closed",
        TaskStatus::Open,
        "foreign-project",
        "foreign-project",
        now,
    )];
    let mut local = Task::new(
        "cas-2125-local-closed".to_string(),
        "owner closed task".to_string(),
    );
    local.status = TaskStatus::Closed;
    local.origin_project = Some("owner-project".to_string());
    local.closed_at = Some(now - chrono::Duration::hours(1));
    local.close_reason = Some("owner closed".to_string());
    local.updated_at = now - chrono::Duration::hours(1);
    let (_temp, result, task_store, _queue) =
        pull_team_task_fixtures("replica-project", tasks, Some(local)).await;

    assert!(
        result.errors.is_empty(),
        "unexpected pull errors: {:?}",
        result.errors
    );
    assert_eq!(
        task_store.get("cas-2125-local-closed").unwrap().status,
        TaskStatus::Closed
    );
}

/// cas-3d8b (GH #1000): the quarantine ledger is keyed by bare task id, so an
/// entry older than a local task this project created under the same id hid
/// that task's peer updates from every pull and deleted its queued pushes. A
/// row that already existed when it was quarantined stays quarantined.
///
/// cas-581f: the same entry also hid a peer row this project owns that had no
/// local twin and was created after the entry, so soundwave never received
/// prowl's `cas-d9c2` and `cas-727d`. The wire row's own creation time now
/// decides, and nothing is read from a local task that does not exist.
#[tokio::test]
async fn stale_quarantine_entry_for_a_later_local_task_no_longer_blocks_pull_or_push_cas_3d8b() {
    use crate::{CloudConfig, CloudSyncer, CloudSyncerConfig, EntityType, SyncOperation};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (project, team) = ("stale-quarantine-project", "stale-quarantine-team");
    let (stale, leaked, reissued) =
        ("cas-stale-quarantine", "cas-leaked-quarantine", "cas-reissued-quarantine");
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    std::fs::write(root.join("config.toml"), format!("[project]\ncanonical_id = \"{project}\"\n")).unwrap();
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    let queue = Arc::new(SyncQueue::open(&root).unwrap());
    queue.init().unwrap();

    let old = |id: &str| {
        let mut task = Task::new(id.into(), "local task".into());
        task.origin_project = Some(project.into());
        task.updated_at = chrono::Utc::now() - chrono::Duration::hours(2);
        task
    };
    // The leaked row existed locally when it was quarantined; the other id was
    // quarantined first and a new task took the same bare id afterwards.
    tasks.add(&old(leaked)).unwrap();
    for id in [stale, leaked, reissued] {
        queue.quarantine_row("task", id, "purge-foreign peer-evidence row from verified delete-set").unwrap();
    }
    let mut live = old(stale);
    live.created_at = chrono::Utc::now() + chrono::Duration::seconds(1);
    tasks.add(&live).unwrap();
    queue.enqueue_for_team(EntityType::Task, stale, SyncOperation::Upsert,
        Some(&serde_json::to_string(&live).unwrap()), team).unwrap();

    let parked_at = chrono::Utc::now() - chrono::Duration::hours(1);
    let rows = [stale, leaked, reissued].map(|id| {
        let mut raw = team_task_fixture(id, TaskStatus::AwaitingMerge, project, project, parked_at);
        let created = if id == leaked { chrono::Duration::hours(-3) } else { chrono::Duration::seconds(1) };
        raw["created_at"] = serde_json::json!(chrono::Utc::now() + created);
        raw
    });
    let server = MockServer::start().await;
    Mock::given(method("GET")).and(path(format!("/api/teams/{team}/sync/pull")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "tasks": rows, "task_dependencies": [], "team_id": team,
            "pulled_at": "2026-11-22T23:00:00Z", "status": "ok"
        }))).mount(&server).await;
    let syncer = CloudSyncer::new_for_project(Arc::clone(&queue), CloudConfig {
        endpoint: server.uri(), token: Some("test-token".into()), ..Default::default()
    }, CloudSyncerConfig::default(), project.into(), &root);

    let pulled = syncer.pull_team(team, project,
        &*crate::store::open_store_local(&root).unwrap(), &*tasks,
        &*crate::store::open_rule_store_local(&root).unwrap(),
        &*crate::store::open_skill_store_local(&root).unwrap()).unwrap();
    assert!(pulled.errors.is_empty(), "{:?}", pulled.errors);

    assert_eq!(tasks.get(stale).unwrap().status, TaskStatus::AwaitingMerge, "peer park never applied");
    assert_eq!(queue.pending_for_team(team, 10, 5).unwrap().len(), 1, "queued push was deleted");
    assert_eq!(tasks.get(reissued).unwrap().status, TaskStatus::AwaitingMerge, "reissued owner row never arrived");
    assert_eq!(tasks.get(leaked).unwrap().status, TaskStatus::Open, "a quarantined row must stay out");
    assert_eq!(queue.quarantined_ids("task").unwrap().into_iter().collect::<Vec<_>>(), [leaked.to_string()]);
}

/// cas-b885: two machines of one project each gave `cas-83ff` to a new task.
/// Measured on 8,638 tasks shared with Cloud: 8,629 had the same `created_at`
/// and 9 did not; 3 of the 9 were clashes and 6 were one task. So neither
/// field decides alone: checking only `created_at` would freeze those 6.
#[tokio::test]
async fn pull_parks_only_a_task_created_apart_and_titled_differently() {
    use super::pull_rig::PullRig;
    let created = chrono::Utc::now() - chrono::Duration::days(99);
    // (created days later, title) of the pulled row, and whether it is another task.
    for (days, title, clash) in [
        (0, "Local task", false),
        (0, "Local task, retitled", false),
        (99, "Local task", false),
        (99, "Another machine's task", true),
    ] {
        for (team, status) in [(true, TaskStatus::Open), (true, TaskStatus::Closed), (false, TaskStatus::Open)] {
            let rig = PullRig::new(team, &()).await;
            let mut local = Task::new("cas-83ff".into(), "Local task".into());
            local.origin_project = Some(PullRig::PROJECT.into());
            local.status = status;
            local.created_at = created;
            local.updated_at = created;
            local.notes = "[2026-09-08 13:59] local note".into();
            rig.tasks.add(&local).unwrap();
            let local = rig.tasks.get(&local.id).unwrap();

            let mut peer = local.clone();
            peer.title = title.into();
            peer.description = "peer edit".into();
            peer.created_at = created + chrono::Duration::days(days);
            peer.updated_at = chrono::Utc::now();
            peer.notes = "[2026-12-16 19:51] peer note".into();
            let mut row = PullRig::owned(&peer);
            row["revision"] = serde_json::json!("7");
            let first = serde_json::json!({"tasks": [row], "pulled_at": "2026-12-16T19:56:55Z"});
            rig.answer([first.clone()]);
            rig.pull();

            let case = format!("days={days} title={title:?} team={team} local={status:?}");
            let after = rig.tasks.get(&local.id).unwrap();
            let revision = rig.queue.revision(crate::EntityType::Task, &local.id).unwrap();
            let reported = rig.queue.pull_id_collisions(None).unwrap();
            if clash {
                assert_eq!(
                    serde_json::to_value(&after).unwrap(), serde_json::to_value(&local).unwrap(), "{case}",
                );
                assert_eq!(revision, None, "{case}: the other task's revision must not be adopted");
                assert_eq!(reported, [("cas-83ff".to_string(), title.to_string())], "{case}");

                peer.title = local.title.clone();
                let row = PullRig::owned(&peer);
                rig.answer([serde_json::json!({"tasks": [row], "pulled_at": "2026-12-16T20:00:00Z"})]);
                rig.pull();
                assert!(rig.queue.pull_id_collisions(None).unwrap().is_empty(), "{case}: titles match now");

                rig.answer([first]);
                rig.pull();
                assert_eq!(rig.queue.pull_id_collisions(None).unwrap(), reported, "{case}: the clash is back");
            } else {
                assert_eq!((after.title.as_str(), after.description.as_str()), (title, "peer edit"), "{case}");
                assert_eq!(revision, Some(7), "{case}");
                assert!(reported.is_empty(), "{case}");
            }
        }
    }
}

/// cas-b885: a row this version cannot read is parked by the same rule, so a
/// retitle written by a newer Cassy is not reported as another task.
#[tokio::test]
async fn an_unreadable_row_of_this_project_is_a_clash_only_when_created_apart() {
    let local = local_owned_task("cas-83ff", "p");
    for (created_at, clash) in [
        (serde_json::json!(local.created_at), false),
        (serde_json::json!("unreadable"), false),
        (serde_json::json!(local.created_at + chrono::Duration::days(99)), true),
    ] {
        let mut row = serde_json::to_value(&local).unwrap();
        row["project_id"] = serde_json::json!("p");
        row["title"] = serde_json::json!("Another title");
        row["status"] = serde_json::json!(42);
        row["created_at"] = created_at.clone();
        let (_temp, _result, tasks, queue) =
            pull_team_task_fixtures("p", vec![row], Some(local.clone())).await;
        assert_local_task_untouched(&tasks, &local);
        assert_eq!(!queue.pull_id_collisions(None).unwrap().is_empty(), clash, "{created_at}");
    }
}
