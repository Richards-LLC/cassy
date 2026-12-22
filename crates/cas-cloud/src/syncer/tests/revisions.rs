use std::sync::Arc;

use super::fixtures::decode_push_body;
use crate::SyncQueue;
use crate::syncer::*;
use crate::types::Task;

// ---------------------------------------------------------------------------
// cas-c32f: revision-based conflict resolution.
//
// The cloud owns a monotonic per-row `revision` and increments it on every
// accepted write, so it is the only trustworthy answer to "which side is
// newer". Comparing it BEFORE `updated_at` is what stops a machine with a
// wrong clock from silently winning or losing a conflict. When either side has
// no revision the timestamp path must behave exactly as it always did.
// ---------------------------------------------------------------------------

fn revision_syncer() -> (tempfile::TempDir, CloudSyncer) {
    use crate::{CloudConfig, CloudSyncerConfig};

    let temp = tempfile::TempDir::new().unwrap();
    // Pin the scratch root: the ephemeral-project guard refuses an unpinned
    // root under the temp directory, and a TempDir is exactly that.
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    let syncer = CloudSyncer::new(
        queue,
        CloudConfig {
            endpoint: "https://cloud.invalid".to_string(),
            token: Some("test-token".to_string()),
            ..Default::default()
        },
        CloudSyncerConfig::default(),
    );
    (temp, syncer)
}

#[tokio::test]
async fn a_slow_clock_cannot_lose_a_conflict_it_wins_on_revision() {
    let (_temp, syncer) = revision_syncer();
    let now = chrono::Utc::now();
    // Local machine's clock is an hour behind, but it holds the newer server
    // revision. Under pure timestamp LWW the remote row would win and the
    // local edit would be silently discarded.
    let action = syncer.resolve_conflict_with_revisions(
        "task",
        "cas-c32f-slow-clock",
        now - chrono::Duration::hours(1),
        now,
        Some(9),
        Some(8),
        false,
        false,
        ConflictResolution::KeepRecent,
    );
    assert_eq!(action, ConflictAction::UseLocal);

    let conflicts = syncer.take_conflict_log();
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0].local_revision, Some(9));
    assert_eq!(conflicts[0].remote_revision, Some(8));
    assert!(conflicts[0].decided_by_revision());
    assert_eq!(conflicts[0].strategy_label(), "revision");
}

#[tokio::test]
async fn a_fast_clock_cannot_win_a_conflict_it_loses_on_revision() {
    let (_temp, syncer) = revision_syncer();
    let now = chrono::Utc::now();
    // The mirror image: the local clock runs an hour ahead, but the remote row
    // carries the newer revision and must win anyway.
    let action = syncer.resolve_conflict_with_revisions(
        "task",
        "cas-c32f-fast-clock",
        now + chrono::Duration::hours(1),
        now,
        Some(3),
        Some(4),
        false,
        false,
        ConflictResolution::KeepRecent,
    );
    assert_eq!(action, ConflictAction::UseRemote);
    assert!(syncer.take_conflict_log()[0].decided_by_revision());
}

#[tokio::test]
async fn revision_ten_beats_revision_nine() {
    // Guards the wire format: `revision` arrives as a decimal STRING, so a
    // lexicographic comparison would rank "9" above "10" and invert every
    // conflict from a row's tenth edit onward.
    let (_temp, syncer) = revision_syncer();
    let now = chrono::Utc::now();
    let action = syncer.resolve_conflict_with_revisions(
        "task",
        "cas-c32f-ten",
        now,
        now - chrono::Duration::minutes(1),
        crate::parse_wire_revision(Some(&serde_json::json!("9"))),
        crate::parse_wire_revision(Some(&serde_json::json!("10"))),
        false,
        false,
        ConflictResolution::KeepRecent,
    );
    assert_eq!(action, ConflictAction::UseRemote);
}

#[tokio::test]
async fn equal_revisions_fall_through_to_the_timestamp_comparison() {
    // Equal revisions mean both sides descend from the same server state, so
    // an unpushed local edit must still be recognisable by its timestamp.
    let (_temp, syncer) = revision_syncer();
    let now = chrono::Utc::now();
    let action = syncer.resolve_conflict_with_revisions(
        "task",
        "cas-c32f-equal",
        now,
        now - chrono::Duration::minutes(5),
        Some(4),
        Some(4),
        false,
        false,
        ConflictResolution::KeepRecent,
    );
    assert_eq!(action, ConflictAction::UseLocal);
    let conflict = &syncer.take_conflict_log()[0];
    assert!(!conflict.decided_by_revision());
    assert_eq!(conflict.strategy_label(), "timestamp_lww");
}

#[tokio::test]
async fn a_missing_revision_on_either_side_keeps_the_timestamp_path_unchanged() {
    let (_temp, syncer) = revision_syncer();
    let now = chrono::Utc::now();
    let older = now - chrono::Duration::hours(1);

    // Backward compatibility: a row this client has never pulled, or a cloud
    // build that does not send revisions, must resolve exactly as before —
    // including when the side WITHOUT a revision is the one that wins.
    for (local_revision, remote_revision) in [(None, None), (Some(9), None), (None, Some(9))] {
        assert_eq!(
            syncer.resolve_conflict_with_revisions(
                "task",
                "cas-c32f-compat",
                older,
                now,
                local_revision,
                remote_revision,
                false,
                false,
                ConflictResolution::KeepRecent,
            ),
            ConflictAction::UseRemote,
            "newer remote timestamp must win when revisions are incomplete"
        );
        assert_eq!(
            syncer.resolve_conflict_with_revisions(
                "task",
                "cas-c32f-compat",
                now,
                older,
                local_revision,
                remote_revision,
                false,
                false,
                ConflictResolution::KeepRecent,
            ),
            ConflictAction::UseLocal,
            "newer local timestamp must win when revisions are incomplete"
        );
        assert_eq!(
            syncer.resolve_conflict_with_revisions(
                "task",
                "cas-c32f-compat",
                now,
                now,
                local_revision,
                remote_revision,
                false,
                false,
                ConflictResolution::KeepRecent,
            ),
            ConflictAction::Skip,
            "identical timestamps must still skip the write"
        );
    }
}

#[tokio::test]
async fn an_explicit_operator_strategy_outranks_the_revisions() {
    // RemoteWins/LocalWins are deliberate operator choices, not a guess about
    // which row is newer, so neither revisions nor an unsent edit override them.
    let (_temp, syncer) = revision_syncer();
    let now = chrono::Utc::now();
    assert_eq!(
        syncer.resolve_conflict_with_revisions(
            "task",
            "cas-c32f-operator",
            now,
            now,
            Some(99),
            Some(1),
            true,
            false,
            ConflictResolution::RemoteWins,
        ),
        ConflictAction::UseRemote
    );
    assert_eq!(
        syncer.resolve_conflict_with_revisions(
            "task",
            "cas-c32f-operator",
            now,
            now,
            Some(1),
            Some(99),
            true,
            false,
            ConflictResolution::LocalWins,
        ),
        ConflictAction::UseLocal
    );
    for conflict in syncer.take_conflict_log() {
        assert!(!conflict.decided_by_revision());
    }
}

#[tokio::test]
async fn the_revision_ledger_is_monotonic_and_scoped_per_entity_type() {
    use crate::EntityType;

    let (_temp, syncer) = revision_syncer();
    let queue = syncer.queue();
    queue
        .record_revision(EntityType::Task, "cas-c32f-led", 5)
        .unwrap();
    // A replayed older envelope must not roll the ledger backwards: the base
    // revision we send later is what decides whether our push is accepted.
    queue
        .record_revision(EntityType::Task, "cas-c32f-led", 3)
        .unwrap();
    assert_eq!(
        queue.revision(EntityType::Task, "cas-c32f-led").unwrap(),
        Some(5)
    );
    queue
        .record_revision(EntityType::Task, "cas-c32f-led", 6)
        .unwrap();
    assert_eq!(
        queue.revision(EntityType::Task, "cas-c32f-led").unwrap(),
        Some(6)
    );

    // The same id under another entity type is an independent row.
    assert_eq!(
        queue.revision(EntityType::Entry, "cas-c32f-led").unwrap(),
        None
    );
    queue
        .record_revision(EntityType::Entry, "cas-c32f-led", 2)
        .unwrap();
    assert_eq!(
        queue.revision(EntityType::Entry, "cas-c32f-led").unwrap(),
        Some(2)
    );
    assert_eq!(
        queue.revision(EntityType::Task, "cas-c32f-led").unwrap(),
        Some(6)
    );


}

// --- cas-c32f milestone 2: the base revision on the wire, and the receipts ---

#[test]
fn accepted_revisions_are_read_from_either_envelope() {
    let detail = serde_json::json!({"accepted":{"cas-ok":{"revision":"6","canonical_id":"cas-src"}}});
    for body in [serde_json::json!({"tasks":detail}), serde_json::json!({"synced":{"tasks":detail}})] {
        let response: PushResponse = serde_json::from_value(body).unwrap();
        assert_eq!(response.accepted_revisions_for("tasks").get("cas-ok"), Some(&6));
    }
}

#[test]
fn a_stale_base_waits_for_reconciliation_rather_than_retrying() {
    // A stale base requires a real pull and payload reconciliation before retry.
    // The shared queue/advice policy must agree on this prerequisite.
    let conflict = PushRowResult {
        id: "cas-stale".to_string(),
        outcome: PushRowOutcome::Rejected,
        reason: Some("revision_conflict".to_string()),
        existing_canonical_id: None,
    };
    assert!(!conflict.rejection_is_retryable());
    // An unknown reason still parks — losing a diagnostic row is worse.
    let unknown = PushRowResult {
        id: "cas-unknown".to_string(),
        outcome: PushRowOutcome::Rejected,
        reason: Some("something_new".to_string()),
        existing_canonical_id: None,
    };
    assert!(!unknown.rejection_is_retryable());
}

#[tokio::test]
async fn push_declares_the_stored_base_revision_and_omits_it_when_unknown() {
    use crate::{CloudConfig, CloudSyncer, CloudSyncerConfig, EntityType};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/sync/push"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "tasks": {
                "inserted": 0, "updated": 2, "skipped": 0,
                "accepted": {
                    "cas-c32f-known": {"revision": "8", "canonical_id": "p"},
                    "cas-c32f-new": {"revision": "1", "canonical_id": "p"}
                }
            },
            "rows": [
                {"entity_type": "tasks", "id": "cas-c32f-known", "outcome": "updated"},
                {"entity_type": "tasks", "id": "cas-c32f-new", "outcome": "inserted"}
            ]
        })))
        .mount(&server)
        .await;

    let temp = tempfile::TempDir::new().unwrap();
    // Pin the scratch root: the ephemeral-project guard refuses an unpinned
    // root under the temp directory, and a TempDir is exactly that.
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    // One row whose revision we have observed, one we have never pulled.
    queue
        .record_revision(EntityType::Task, "cas-c32f-known", 7)
        .unwrap();
    for id in ["cas-c32f-known", "cas-c32f-new"] {
        queue
            .enqueue(
                EntityType::Task,
                id,
                crate::SyncOperation::Upsert,
                Some(&serde_json::json!({"id": id, "title": "t"}).to_string()),
            )
            .unwrap();
    }

    let _rules = crate::store::open_rule_store_local(temp.path()).unwrap();
    let rule_payload = serde_json::json!({"id":"rule-unguarded","origin_project":"p"});
    queue.record_revision(EntityType::Rule, "rule-unguarded", 7).unwrap();
    queue.enqueue(EntityType::Rule, "rule-unguarded", crate::SyncOperation::Upsert,
        Some(&rule_payload.to_string())).unwrap();
    Mock::given(method("POST")).and(path("/api/sync/push"))
        .and(|request: &wiremock::Request| decode_push_body(request).get("rules").is_some())
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "rules":{"inserted":1,"updated":0,"skipped":0},
            "rows":[{"entity_type":"rules","id":"rule-unguarded","outcome":"inserted"}]
        }))).with_priority(1).mount(&server).await;
    let syncer = CloudSyncer::new_for_project(
        Arc::clone(&queue),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".to_string()),
            ..Default::default()
        },
        CloudSyncerConfig::default(),
        "p".to_string(),
        temp.path(),
    );
    tokio::task::spawn_blocking(move || syncer.push())
        .await
        .unwrap()
        .unwrap();

    let requests = server.received_requests().await.unwrap();
    let body: serde_json::Value = requests
        .iter()
        .find_map(|request| {
            let decoded = decode_push_body(request);
            decoded
                .get("tasks")
                .is_some_and(|tasks| !tasks.as_array().unwrap_or(&vec![]).is_empty())
                .then_some(decoded)
        })
        .expect("a task push must have been sent");
    let tasks = body["tasks"].as_array().unwrap();
    let known = tasks
        .iter()
        .find(|task| task["id"] == "cas-c32f-known")
        .unwrap();
    let fresh = tasks
        .iter()
        .find(|task| task["id"] == "cas-c32f-new")
        .unwrap();
    // Known row declares its base as a decimal STRING; unknown row omits the
    // key entirely, which is what selects the server's timestamp path. A
    // placeholder would be dropped by the server as an unparseable revision.
    assert_eq!(known["revision"], serde_json::json!("7"));
    assert!(
        fresh.get("revision").is_none(),
        "a row with no observed revision must omit the key, not send a placeholder"
    );

    let rule = requests.iter().map(decode_push_body)
        .find_map(|body| body.get("rules").and_then(serde_json::Value::as_array)
            .and_then(|rows| rows.first()).cloned()).expect("rule reached the push endpoint");
    assert_eq!(rule, rule_payload);

    // The echoed revisions are stored, so the next push declares a base the
    // server will accept without a re-pull first.
    assert_eq!(
        queue.revision(EntityType::Task, "cas-c32f-known").unwrap(),
        Some(8)
    );
    assert_eq!(
        queue.revision(EntityType::Task, "cas-c32f-new").unwrap(),
        Some(1)
    );
}

#[tokio::test]
async fn a_rejected_stale_base_remains_guarded_until_reconciliation() {
    use crate::{CloudConfig, CloudSyncer, CloudSyncerConfig, EntityType};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/sync/push"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "tasks": {
                "inserted": 0, "updated": 0, "skipped": 1,
                "rejected": [{
                    "id": "cas-c32f-lost", "reason": "revision_conflict",
                    "existing_canonical_id": "p", "current_revision": "12"
                }]
            },
            "rows": [{
                "entity_type": "tasks", "id": "cas-c32f-lost",
                "outcome": "rejected", "reason": "revision_conflict"
            }]
        })))
        .mount(&server)
        .await;

    let temp = tempfile::TempDir::new().unwrap();
    // Pin the scratch root: the ephemeral-project guard refuses an unpinned
    // root under the temp directory, and a TempDir is exactly that.
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    queue
        .record_revision(EntityType::Task, "cas-c32f-lost", 4)
        .unwrap();
    queue
        .enqueue(
            EntityType::Task,
            "cas-c32f-lost",
            crate::SyncOperation::Upsert,
            Some(&serde_json::json!({"id": "cas-c32f-lost", "title": "t"}).to_string()),
        )
        .unwrap();

    let syncer = CloudSyncer::new_for_project(
        Arc::clone(&queue),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".to_string()),
            ..Default::default()
        },
        CloudSyncerConfig::default(),
        "p".to_string(),
        temp.path(),
    );
    let _ = tokio::task::spawn_blocking(move || syncer.push())
        .await
        .unwrap();

    // A rejected write cannot authorize timestamp LWW or a fabricated base.
    assert_eq!(queue.revision(EntityType::Task, "cas-c32f-lost").unwrap(), Some(4));
    assert!(queue.pending(10, 5).unwrap().is_empty());
    let parked = queue.pending(10, i32::MAX).unwrap();
    assert_eq!(parked.len(), 1);
    assert_eq!(parked[0].last_reason.as_deref(), Some("revision_conflict"));

}

/// The comparison has to fire on a REAL pull, not only through the unit-level
/// API: the revision travels on the raw wire row while the decision is taken
/// deep inside a typed upsert helper. This drives a whole team pull to prove
/// the two ends are actually connected.
#[tokio::test]
async fn a_real_pull_lets_a_higher_local_revision_beat_a_newer_remote_timestamp() {
    use crate::{CloudConfig, CloudSyncer, CloudSyncerConfig, EntityType, SyncOperation};
    use crate::store::{
        open_rule_store_local, open_skill_store_local, open_store_local, open_task_store_local,
    };
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let project_id = "revision-pull-project";
    let team_id = "team-cas-c32f";
    let now = chrono::Utc::now();

    // The cloud row is an hour NEWER by the clock but a revision BEHIND: this
    // is the skewed-clock case, and the local row must survive it.
    let mut remote = Task::new("cas-c32f-pull".to_string(), "remote title".to_string());
    remote.updated_at = now + chrono::Duration::hours(1);
    remote.origin_project = Some(project_id.to_string());
    let mut wire = serde_json::to_value(&remote).unwrap();
    wire["project_id"] = serde_json::json!(project_id);
    wire["revision"] = serde_json::json!("4");

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/api/teams/{team_id}/sync/pull")))
        .and(query_param("project_id", project_id))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": [], "tasks": [wire], "rules": [], "skills": [],
            "task_dependencies": [],
            "pulled_at": "2026-09-03T22:00:00Z",
            "team_id": team_id,
            "status": "ok",
        })))
        .mount(&server)
        .await;

    let temp = tempfile::TempDir::new().unwrap();
    // Pin the scratch root: the ephemeral-project guard refuses an unpinned
    // root under the temp directory, and a TempDir is exactly that.
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    let store = open_store_local(temp.path()).unwrap();
    let task_store = open_task_store_local(temp.path()).unwrap();
    let rule_store = open_rule_store_local(temp.path()).unwrap();
    let skill_store = open_skill_store_local(temp.path()).unwrap();

    let mut local = Task::new("cas-c32f-pull".to_string(), "local title".to_string());
    local.updated_at = now;
    local.origin_project = Some(project_id.to_string());
    task_store.add(&local).unwrap();
    // This machine holds revision 7; the incoming row is revision 4.
    queue
        .record_revision(EntityType::Task, "cas-c32f-pull", 7)
        .unwrap();
    // A pending local change makes the discarded-row journal fire.
    queue
        .enqueue(
            EntityType::Task,
            "cas-c32f-pull",
            SyncOperation::Upsert,
            Some("{}"),
        )
        .unwrap();

    let syncer = CloudSyncer::new(
        Arc::clone(&queue),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".to_string()),
            ..Default::default()
        },
        CloudSyncerConfig {
            team_conflict_resolution: ConflictResolution::KeepRecent,
            ..CloudSyncerConfig::default()
        },
    );
    syncer
        .pull_team(
            team_id,
            project_id,
            store.as_ref(),
            task_store.as_ref(),
            rule_store.as_ref(),
            skill_store.as_ref(),
        )
        .unwrap();

    assert_eq!(
        task_store.get("cas-c32f-pull").unwrap().title,
        "local title",
        "a newer remote TIMESTAMP must not overwrite a higher local REVISION"
    );
}

/// GH #2920, replayed: two team entries rejected as `revision_conflict`
/// (Cloud holds revision 1) after the incremental cursor consumed their rows.
/// The shared ledger holds revision 2 from the retired personal scope, so even
/// a full replay used to leave both rows wedged. A scoped entries read settles
/// the row Cloud returns; the row Cloud omits stays parked and reported.
#[tokio::test]
async fn a_team_entry_conflict_behind_the_cursor_reconciles_from_a_scoped_read() {
    use crate::store::{
        SyncingEntryStore, init_cas_dir, open_rule_store_local, open_skill_store_local,
        open_store_local, open_task_store_local,
    };
    use crate::types::Entry;
    use crate::{CloudConfig, CloudSyncer, CloudSyncerConfig, EntityType};
    use cas_store::Store;
    use std::collections::HashMap;
    use std::sync::Mutex;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const TEAM: &str = "2a57bec9-5dfa-4a8f-b711-31f9aeb8d6cb";
    const PROJECT: &str = "cas-src";
    const CURSOR: &str = "2026-12-15T12:51:46.921Z";
    const KEPT: &str = "2026-09-14-1";
    const OMITTED: &str = "2026-08-09-21";
    /// Cloud holds a newer copy, which replaces the local edit. Its time is
    /// later than the edit's: a higher revision alone no longer replaces an
    /// edit that was not sent yet (cas-54da7697).
    const NEWER: &str = "2026-09-14-2";
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let root = init_cas_dir(temp.path()).unwrap();
    crate::set_canonical_id_in_config_toml(&root, PROJECT).unwrap();
    let entries = open_store_local(&root).unwrap();
    let queue = Arc::new(SyncQueue::open(&root).unwrap());
    queue.init().unwrap();
    queue.set_metadata(&format!("last_team_pull_at_{TEAM}_{PROJECT}"), CURSOR).unwrap();

    // Cloud: rows at revision 1, written before the local edits, and a newer one.
    let created: chrono::DateTime<chrono::Utc> = "2026-08-09T10:00:00Z".parse().unwrap();
    let cloud: Arc<Mutex<HashMap<String, (serde_json::Value, i64)>>> = Arc::default();
    let writer = SyncingEntryStore::new(entries.clone(), Arc::clone(&queue)).with_cloud_config(
        Arc::new(CloudConfig { team_id: Some(TEAM.into()), team_only: true, ..Default::default() }),
    );
    for id in [KEPT, OMITTED, NEWER] {
        let mut entry = Entry::new(id.into(), format!("{id} as the team saw it"));
        entry.created = created;
        entry.origin_project = Some(PROJECT.into());
        let mut wire = serde_json::to_value(&entry).unwrap();
        wire["updated_at"] = if id == NEWER {
            serde_json::json!(chrono::Utc::now() + chrono::Duration::hours(1))
        } else {
            serde_json::json!("2026-10-01T00:00:00Z")
        };
        cloud.lock().unwrap().insert(id.into(), (wire, if id == NEWER { 3 } else { 1 }));
        entry.content = format!("{id} with this machine's unsynced edit");
        writer.add(&entry).unwrap();
        queue.record_revision(EntityType::Entry, id, 2).unwrap();
    }

    let server = MockServer::start().await;
    let pushes = Arc::clone(&cloud);
    Mock::given(method("POST"))
        .and(path(format!("/api/teams/{TEAM}/sync/push")))
        .respond_with(move |request: &wiremock::Request| {
            let body = super::fixtures::decode_push_body(request);
            let mut cloud = pushes.lock().unwrap();
            let (mut accepted, mut rejected) = (serde_json::Map::new(), Vec::new());
            for row in body["entries"].as_array().unwrap() {
                let id = row["id"].as_str().unwrap();
                let current = cloud.get_mut(id).unwrap();
                if crate::wire_revision(row) == Some(current.1) {
                    *current = (row.clone(), current.1 + 1);
                    accepted.insert(id.into(), serde_json::json!({"revision": current.1.to_string()}));
                } else {
                    rejected.push(serde_json::json!({"id": id, "reason": "revision_conflict",
                        "existing_canonical_id": PROJECT, "current_revision": current.1.to_string()}));
                }
            }
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"synced": {"entries": {
                "inserted": 0, "updated": accepted.len(), "skipped": rejected.len(),
                "rejected": rejected, "accepted": accepted}}}))
        })
        .mount(&server)
        .await;
    let pulls = Arc::clone(&cloud);
    Mock::given(method("GET"))
        .and(path(format!("/api/teams/{TEAM}/sync/pull")))
        .respond_with(move |request: &wiremock::Request| {
            // Cloud filters by row modification time: the cursor is past them.
            // (No `task_dependencies`: dependency healing would add a read.)
            if request.url.query_pairs().any(|(key, _)| key == "since") {
                return ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "entries": [], "tasks": [], "rules": [], "skills": [],
                    "pulled_at": "2026-12-15T13:00:00Z"}));
            }
            let rows = [NEWER, KEPT].map(|id| {
                let (mut wire, revision) = pulls.lock().unwrap()[id].clone();
                wire["revision"] = serde_json::json!(revision.to_string());
                wire["project_id"] = serde_json::json!(PROJECT);
                wire
            });
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "entries": rows, "omitted_rows": [{"entity_type": "entries", "id": OMITTED}],
                "pulled_at": "2099-01-01T00:00:00Z"}))
        })
        .mount(&server)
        .await;

    let syncer = CloudSyncer::new_for_project(
        Arc::clone(&queue),
        CloudConfig { endpoint: server.uri(), token: Some("test-token".into()), ..Default::default() },
        CloudSyncerConfig::default(),
        PROJECT.into(),
        &root,
    );
    let push = || syncer.push_team(TEAM).unwrap();
    let pull = || {
        syncer.pull_team(TEAM, PROJECT, entries.as_ref(),
            open_task_store_local(&root).unwrap().as_ref(),
            open_rule_store_local(&root).unwrap().as_ref(),
            open_skill_store_local(&root).unwrap().as_ref()).unwrap()
    };
    let row = |id: &str| queue.list_all(10).unwrap().into_iter().find(|row| row.entity_id == id).unwrap();
    // cas-0b93: a pass that met a busy database parked its rows, and the repeat
    // never asked for them.
    queue.with_connection(|conn| super::pull_rig::busy_once(conn,
        "CREATE TEMP TRIGGER busy_save BEFORE INSERT ON sync_conflicts BEGIN SELECT busy_once('save'); END;
         CREATE TEMP TRIGGER busy_settle BEFORE INSERT ON sync_revisions BEGIN SELECT busy_once('settle'); END;"));

    // The reported state: both pushes refused, the pull finds nothing newer.
    assert_eq!(push().pushed_entries, 0);
    assert_eq!(row(KEPT).last_reason.as_deref(), Some("revision_conflict"));
    let pulled = pull();

    // Settled from Cloud's revision with the local body, not the queued bytes.
    let kept = row(KEPT);
    let local = entries.get(KEPT).unwrap();
    assert!(local.content.ends_with("unsynced edit"));
    assert_eq!((kept.retry_count, kept.last_reason), (0, None));
    assert_eq!(kept.payload, Some(serde_json::to_string(&local).unwrap()));
    assert_eq!(queue.revision(EntityType::Entry, KEPT).unwrap(), Some(1));
    // Cloud's newer copy arrived, and nothing is left to send for it.
    assert!(entries.get(NEWER).unwrap().content.ends_with("as the team saw it"));
    assert!(queue.list_all(10).unwrap().iter().all(|row| row.entity_id != NEWER));
    // The omitted row stays explicitly unresolved on its old guarded base.
    let omitted = row(OMITTED);
    assert_eq!(omitted.last_outcome.as_deref(), Some("reconciliation_required"));
    assert_eq!(queue.revision(EntityType::Entry, OMITTED).unwrap(), Some(2));
    assert!(pulled.errors.iter().any(|e| e.contains(&format!("entry {OMITTED};"))), "{:?}", pulled.errors);
    // The entries-only read never moves the team watermark.
    assert_eq!(
        queue.get_metadata(&format!("last_team_pull_at_{TEAM}_{PROJECT}")).unwrap().as_deref(),
        Some("2026-12-15T13:00:00Z")
    );

    // The next push delivers the local edit on Cloud's base; no blind retry.
    assert_eq!(push().pushed_entries, 1);
    let delivered = cloud.lock().unwrap()[KEPT].clone();
    assert_eq!((delivered.0["content"].clone(), delivered.1), (serde_json::json!(local.content), 2));
    assert_eq!(cloud.lock().unwrap()[OMITTED].1, 1);
    pull();
    let scoped: Vec<_> = server.received_requests().await.unwrap().into_iter()
        .filter(|request| request.method.as_str() == "GET"
            && !request.url.query_pairs().any(|(key, _)| key == "since"))
        .map(|request| request.url.query().unwrap_or_default().to_string())
        .collect();
    let read = format!("project_id={PROJECT}&types=entries");
    assert_eq!(scoped, [read.clone(), read], "one scoped read per rejection, and one for the busy repeat");
}
