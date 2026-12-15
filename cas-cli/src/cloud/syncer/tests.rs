//! Sync configuration, request handling, and diagnostic regressions.

mod dependencies;
mod fixtures;
mod project_scope;
mod push;
mod revisions;
mod routing;
mod task_lifecycle;

use std::sync::Arc;
use std::time::Duration;

use self::dependencies::fd42_repair_fixture;
use self::fixtures::{
    decode_push_body, pull_team_fixtures_with_delivery, pull_team_task_fixtures,
};
use crate::cloud::SyncQueue;
use crate::cloud::syncer::*;
use crate::types::{Task, TaskStatus};

#[tokio::test]
async fn legacy_queued_entry_recovers_stored_origin_and_unknown_row_is_skipped() {
    use crate::cloud::{CloudConfig, EntityType, SyncOperation};
    use cas_store::{RuleStore, SqliteRuleStore, SqliteStore, Store};
    use tempfile::tempdir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/sync/push"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": {"inserted": 1, "updated": 0, "skipped": 0}
        })))
        .mount(&server)
        .await;

    let temp = tempdir().unwrap();
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    let entries = SqliteStore::open_with_origin_project(temp.path(), Some("p")).unwrap();
    entries.init().unwrap();
    entries
        .add(&crate::types::Entry::new(
            "legacy-local".into(),
            "local".into(),
        ))
        .unwrap();
    let mut unknown = crate::types::Entry::new("legacy-unknown".into(), "unknown".into());
    unknown.origin_project = Some("unknown".into());
    entries.add(&unknown).unwrap();
    let rules = SqliteRuleStore::open_with_origin_project(temp.path(), Some("p")).unwrap();
    rules.init().unwrap();
    rules
        .add(&crate::types::Rule::new(
            "legacy-rule".into(),
            "rule".into(),
        ))
        .unwrap();

    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    for id in ["legacy-local", "legacy-unknown", "legacy-missing"] {
        queue
            .enqueue(
                EntityType::Entry,
                id,
                SyncOperation::Upsert,
                Some(&format!(r#"{{"id":"{id}","scope":"project"}}"#)),
            )
            .unwrap();
    }
    let config = CloudSyncerConfig::default();
    let max_retries = config.max_retries;
    let syncer = CloudSyncer::new_for_project(
        queue.clone(),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".into()),
            ..Default::default()
        },
        config,
        "p".into(),
        temp.path(),
    );
    let mut old_rule_payload = serde_json::json!({"id": "legacy-rule", "scope": "project"});
    assert!(
        syncer
            .restore_queued_origin(&mut old_rule_payload, EntityType::Rule, "legacy-rule", "p")
            .unwrap()
    );
    assert_eq!(old_rule_payload["origin_project"], "p");
    let result = syncer.push_scoped(PushScope::EntriesOnly).unwrap();
    assert_eq!(result.pushed_entries, 1);
    let remaining = queue.list_all(10).unwrap();
    assert_eq!(remaining.len(), 1);
    for row in &remaining {
        assert_eq!(row.entity_id, "legacy-missing");
        assert_eq!(row.retry_count, max_retries);
        assert!(
            row.last_error
                .as_deref()
                .unwrap()
                .contains("no attributable origin_project")
        );
    }
    assert_eq!(queue.unauthored_skipped_count().unwrap(), 1);

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    let payload = decode_push_body(&requests[0]);
    assert_eq!(payload["entries"][0]["origin_project"], "p");
}

#[test]
fn test_sync_result_totals() {
    let result = SyncResult {
        pushed_entries: 5,
        pushed_tasks: 3,
        pushed_rules: 2,
        pushed_skills: 1,
        pushed_sessions: 4,
        pulled_entries: 10,
        pulled_tasks: 5,
        pulled_rules: 0,
        pulled_skills: 2,
        ..Default::default()
    };

    assert_eq!(result.total_pushed(), 15); // 5+3+2+1+4
    assert_eq!(result.total_pulled(), 17);
    assert!(!result.has_errors());
}

#[test]
fn test_sync_result_with_sessions() {
    let result = SyncResult {
        pushed_sessions: 10,
        ..Default::default()
    };

    assert_eq!(result.total_pushed(), 10);
    assert_eq!(result.pushed_sessions, 10);
}

#[test]
fn test_sync_result_has_errors() {
    let mut result = SyncResult::default();
    assert!(!result.has_errors());

    result.errors.push("Test error".to_string());
    assert!(result.has_errors());
}

#[test]
fn heal_summary_is_quiet_for_noop_and_exact_when_edges_change() {
    assert_eq!(SyncResult::default().dependency_heal_summary(), None);

    let result = SyncResult {
        healed_task_dependencies_to_cloud: 2,
        healed_task_dependencies_from_cloud: 3,
        ..Default::default()
    };
    assert_eq!(
        result.dependency_heal_summary().as_deref(),
        Some("healed 2 edge(s) to cloud, 3 from cloud")
    );
}

#[test]
fn conflict_recording_tracks_directional_counts_and_details() {
    use chrono::Utc;

    let now = Utc::now();
    let mut result = SyncResult::default();
    result.record_conflict(SyncConflict {
        entity_type: "entry".to_string(),
        entity_id: "local-wins".to_string(),
        local_updated: now,
        remote_updated: now,
        local_revision: None,
        remote_revision: None,
        resolution: ConflictResolution::KeepRecent,
        action: ConflictAction::UseLocal,
    });
    result.record_conflict(SyncConflict {
        entity_type: "task".to_string(),
        entity_id: "remote-wins".to_string(),
        local_updated: now,
        remote_updated: now,
        local_revision: None,
        remote_revision: None,
        resolution: ConflictResolution::RemoteWins,
        action: ConflictAction::UseRemote,
    });

    assert_eq!(result.conflicts_resolved, 2);
    assert_eq!(result.conflicts_resolved_local, 1);
    assert_eq!(result.conflicts_resolved_remote, 1);
    assert_eq!(result.conflicts.len(), 2);

    let json = serde_json::to_value(&result).unwrap();
    assert_eq!(json["conflicts_resolved_local"], 1);
    assert_eq!(json["conflicts_resolved_remote"], 1);
}

#[test]
fn concise_errors_groups_parked_rejections_without_server_json() {
    let result = SyncResult {
        errors: vec![
            "permanent cloud rejection: reason=project_mismatch; entity=tasks; id=cas-1; existing_project=other".to_string(),
            "permanent cloud rejection: reason=project_mismatch; entity=tasks; id=cas-2; existing_project=other".to_string(),
            "cloud skipped 1 row; server response: {\"tasks\":{\"skipped\":1}}".to_string(),
        ],
        ..Default::default()
    };

    let summary = result.concise_errors().join("\n");
    assert!(summary.contains("project_mismatch: 2 item(s) parked"));
    assert!(summary.contains("cas-1, cas-2"));
    assert!(summary.contains("cas cloud queue --verbose"));
    assert!(!summary.contains("{\"tasks\""));
}

#[test]
fn test_config_defaults() {
    let config = CloudSyncerConfig::default();
    assert_eq!(config.timeout, Duration::from_secs(30));
    assert_eq!(config.max_retries, 5);
    assert_eq!(config.batch_size, 50);
}

#[test]
fn test_config_backoff_duration() {
    let config = CloudSyncerConfig::default();

    // First attempt: ~1000ms (plus jitter)
    let d0 = config.backoff_duration(0);
    assert!(d0.as_millis() >= 1000);
    assert!(d0.as_millis() < 1200); // Allow for jitter

    // Second attempt: ~2000ms
    let d1 = config.backoff_duration(1);
    assert!(d1.as_millis() >= 2000);

    // Third attempt: ~4000ms
    let d2 = config.backoff_duration(2);
    assert!(d2.as_millis() >= 4000);
}

#[test]
fn test_config_backoff_caps_at_max() {
    let config = CloudSyncerConfig::default();

    // Very high attempt should be capped at 2^6 = 64x
    let d_high = config.backoff_duration(100);
    // 1000 * 64 = 64000ms max (plus jitter)
    assert!(d_high.as_millis() < 70000);
}

#[test]
fn test_conflict_resolution_default() {
    let strategy = ConflictResolution::default();
    assert_eq!(strategy, ConflictResolution::RemoteWins);
}

#[test]
fn test_config_default_team_conflict_resolution() {
    let config = CloudSyncerConfig::default();
    assert_eq!(
        config.team_conflict_resolution,
        ConflictResolution::RemoteWins
    );
}

#[test]
fn new_binds_project_identity_to_queue_root() {
    let temp = tempfile::tempdir().unwrap();
    crate::cloud::set_canonical_id_in_config_toml(temp.path(), "root-project").unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());

    let syncer = CloudSyncer::new(
        queue,
        crate::cloud::CloudConfig::default(),
        CloudSyncerConfig::default(),
    );

    assert_eq!(
        syncer.personal_push_project_id().unwrap(),
        "root-project",
        "a syncer must resolve identity from its queue root, not process cwd"
    );
}

#[test]
fn new_keeps_two_queue_root_identities_separate() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    crate::cloud::set_canonical_id_in_config_toml(first.path(), "project-one").unwrap();
    crate::cloud::set_canonical_id_in_config_toml(second.path(), "project-two").unwrap();

    let first_syncer = CloudSyncer::new(
        Arc::new(SyncQueue::open(first.path()).unwrap()),
        crate::cloud::CloudConfig::default(),
        CloudSyncerConfig::default(),
    );
    let second_syncer = CloudSyncer::new(
        Arc::new(SyncQueue::open(second.path()).unwrap()),
        crate::cloud::CloudConfig::default(),
        CloudSyncerConfig::default(),
    );

    assert_eq!(
        first_syncer.personal_push_project_id().unwrap(),
        "project-one"
    );
    assert_eq!(
        second_syncer.personal_push_project_id().unwrap(),
        "project-two"
    );
}

#[test]
fn test_conflict_action_variants() {
    // Test all ConflictAction variants exist
    let _use_remote = ConflictAction::UseRemote;
    let _use_local = ConflictAction::UseLocal;
    let _skip = ConflictAction::Skip;
}

#[test]
fn test_sync_conflict_creation() {
    use chrono::Utc;
    let conflict = SyncConflict {
        entity_type: "entry".to_string(),
        entity_id: "test-123".to_string(),
        local_updated: Utc::now(),
        remote_updated: Utc::now(),
        local_revision: None,
        remote_revision: None,
        resolution: ConflictResolution::RemoteWins,
        action: ConflictAction::UseRemote,
    };

    assert_eq!(conflict.entity_type, "entry");
    assert_eq!(conflict.entity_id, "test-123");
    assert_eq!(conflict.resolution, ConflictResolution::RemoteWins);
    assert_eq!(conflict.action, ConflictAction::UseRemote);

    // Should not panic
    conflict.log();
}

// ---------------------------------------------------------------------------
// PushResponse: defensive client read of server-side cross-project skips.
// cas-f645 — paired with cas-d656 / cas-0bdc on the server.
// ---------------------------------------------------------------------------

#[test]
fn push_response_default_has_no_skipped_field() {
    // Sanity: the legacy "trust the 200" path relies on the default having
    // `skipped == None` so skipped_count_for(_) returns 0.
    let resp = PushResponse::default();
    assert!(resp.skipped.is_none());
    assert_eq!(resp.skipped_count_for("entries"), Ok(0));
    assert_eq!(resp.skipped_count_for("tasks"), Ok(0));
}

#[test]
fn push_response_parses_skipped_field() {
    // The forward-looking wire shape: server returns a per-entity-type map.
    let body = r#"{"skipped":{"entries":3,"tasks":0}}"#;
    let resp: PushResponse = serde_json::from_str(body).expect("must parse");
    assert_eq!(resp.skipped_count_for("entries"), Ok(3));
    // Explicit 0 in the map is still reported as 0.
    assert_eq!(resp.skipped_count_for("tasks"), Ok(0));
    // Entity types not in the map are also 0 — distinguishes "no skip" from
    // "we never sent any of these" downstream.
    assert_eq!(resp.skipped_count_for("rules"), Ok(0));
}

#[test]
fn push_response_parses_live_nested_skipped_field() {
    let body = r#"{"tasks":{"inserted":0,"updated":0,"skipped":1}}"#;
    let resp: PushResponse = serde_json::from_str(body).expect("must parse live response");
    assert_eq!(resp.skipped_count_for("tasks"), Ok(1));
    assert_eq!(resp.skipped_count_for("entries"), Ok(0));
}

#[test]
fn push_response_rejects_unrecognized_or_conflicting_skip_signals() {
    let malformed: PushResponse = serde_json::from_str(r#"{"tasks":{"skipped":"one"}}"#).unwrap();
    assert!(malformed.skipped_count_for("tasks").is_err());

    let conflicting: PushResponse = serde_json::from_str(
        r#"{"skipped":{"tasks":1},"tasks":{"inserted":0,"updated":0,"skipped":2}}"#,
    )
    .unwrap();
    assert!(conflicting.skipped_count_for("tasks").is_err());
}

#[test]
fn itemized_rejections_allow_a_subset_of_skipped_rows() {
    let entity = serde_json::json!({
        "inserted": 0,
        "updated": 0,
        "skipped": 20,
        "rejected": (0..6)
            .map(|index| serde_json::json!({
                "id": format!("cas-rejected-{index}"),
                "reason": "scope_mismatch",
                "existing_canonical_id": "cas-src",
            }))
            .collect::<Vec<_>>()
    });
    let queued_ids = (0..20).map(|index| format!("cas-rejected-{index}"));

    let itemized = itemized_rejections_for(&entity, "tasks", 20, queued_ids)
        .expect("a well-formed rejection subset must be accepted")
        .expect("the rejection list is present");

    assert_eq!(itemized.len(), 6);
}

#[test]
fn itemized_rejections_fail_closed_when_malformed() {
    let rejection = |id: &str| {
        serde_json::json!({
            "id": id,
            "reason": "scope_mismatch",
            "existing_canonical_id": "cas-src",
        })
    };

    let over_count = serde_json::json!({
        "rejected": [rejection("cas-a"), rejection("cas-b")]
    });
    assert!(
        itemized_rejections_for(
            &over_count,
            "tasks",
            1,
            ["cas-a".to_string(), "cas-b".to_string()].into_iter(),
        )
        .unwrap_err()
        .contains("exceeds skipped count")
    );

    let unknown = serde_json::json!({"rejected": [rejection("cas-unknown")]});
    assert!(
        itemized_rejections_for(&unknown, "tasks", 1, ["cas-known".to_string()].into_iter())
            .unwrap_err()
            .contains("was not in this sub-batch")
    );

    let duplicate = serde_json::json!({
        "rejected": [rejection("cas-a"), rejection("cas-a")]
    });
    assert!(
        itemized_rejections_for(&duplicate, "tasks", 2, ["cas-a".to_string()].into_iter())
            .unwrap_err()
            .contains("duplicate id")
    );
}

#[test]
fn push_response_round_trips_optional_invalid_sibling() {
    let with_invalid = r#"{
        "tasks": {
            "inserted": 1,
            "updated": 0,
            "skipped": 1,
            "invalid": [{
                "id": "cas-malformed-revision",
                "reason": "invalid_revision",
                "detail": "updated_at must be an RFC3339 timestamp"
            }]
        }
    }"#;
    let parsed: PushResponse = serde_json::from_str(with_invalid).expect("must parse invalid[]");
    let failures = parsed
        .itemized_failures_for(
            "tasks",
            parsed.skipped_count_for("tasks").unwrap(),
            [
                "cas-valid".to_string(),
                "cas-malformed-revision".to_string(),
            ]
            .into_iter(),
        )
        .expect("invalid[] must be a valid itemized failure")
        .expect("invalid[] is present");

    assert_eq!(failures.len(), 1);
    let failure = failures
        .get("cas-malformed-revision")
        .expect("invalid row is mapped to its local queue id");
    match failure {
        PushItemizedFailure::Invalid(invalid) => {
            assert_eq!(invalid.reason.as_str(), "invalid_revision");
            assert_eq!(
                invalid.detail,
                serde_json::json!("updated_at must be an RFC3339 timestamp")
            );
        }
        PushItemizedFailure::Rejection(_) => panic!("invalid[] must not become rejected[]"),
    }

    // Omitting the new sibling is byte-for-byte the existing behavior: the
    // parsed response has no itemized failures and callers retain their
    // legacy aggregate/2xx handling.
    let without_invalid = r#"{"tasks":{"inserted":2,"updated":0,"skipped":0}}"#;
    let parsed: PushResponse =
        serde_json::from_str(without_invalid).expect("response without invalid[] must still parse");
    assert_eq!(parsed.skipped_count_for("tasks"), Ok(0));
    assert!(
        parsed
            .itemized_failures_for("tasks", 0, ["cas-valid".to_string()].into_iter())
            .unwrap()
            .is_none()
    );
}

#[test]
fn itemized_invalids_fail_closed_for_unknown_or_duplicate_rows() {
    let invalid = |id: &str| {
        serde_json::json!({
            "id": id,
            "reason": "invalid_revision",
            "detail": "malformed revision"
        })
    };

    let unknown = serde_json::json!({"invalid": [invalid("cas-unknown")]});
    assert!(
        itemized_invalids_for(&unknown, "tasks", 1, ["cas-known".to_string()].into_iter())
            .unwrap_err()
            .contains("was not in this sub-batch")
    );

    let duplicate = serde_json::json!({
        "invalid": [invalid("cas-a"), invalid("cas-a")]
    });
    assert!(
        itemized_invalids_for(&duplicate, "tasks", 2, ["cas-a".to_string()].into_iter())
            .unwrap_err()
            .contains("duplicate id")
    );
}

#[test]
fn team_response_parses_optional_invalid_sibling() {
    let body = r#"{
        "synced": {
            "entries": {
                "inserted": 0,
                "updated": 0,
                "skipped": 1,
                "invalid": [{
                    "id": "cas-invalid-entry",
                    "reason": "invalid_revision",
                    "detail": "revision is not monotonic"
                }]
            }
        }
    }"#;
    let response: TeamPushResponse = serde_json::from_str(body).expect("must parse team invalid[]");
    let entity = response
        .synced
        .as_object()
        .and_then(|synced| synced.get("entries"))
        .expect("team response keeps the entries result object");
    let failures = itemized_failures_for(
        entity,
        "synced.entries",
        1,
        ["cas-invalid-entry".to_string()].into_iter(),
    )
    .expect("team invalid[] must be a valid itemized failure")
    .expect("team invalid[] is present");
    assert!(matches!(
        failures.get("cas-invalid-entry"),
        Some(PushItemizedFailure::Invalid(invalid))
            if invalid.reason.as_str() == "invalid_revision"
                && invalid.detail == serde_json::json!("revision is not monotonic")
    ));
}

#[tokio::test]
async fn personal_push_keeps_itemized_invalid_revision_visible_in_queue_health() {
    use std::sync::Arc;

    use crate::cloud::{CloudConfig, EntityType, SyncOperation, SyncQueue};
    use tempfile::tempdir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/sync/push"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": {
                "inserted": 1,
                "updated": 0,
                "skipped": 1,
                "invalid": [{
                    "id": "cas-invalid-entry",
                    "reason": "invalid_revision",
                    "detail": "updated_at must be an RFC3339 timestamp"
                }]
            }
        })))
        .mount(&server)
        .await;

    let temp = tempdir().unwrap();
    // Pin the scratch root: the ephemeral-project guard refuses an unpinned
    // root under the temp directory, and a TempDir is exactly that.
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    crate::store::open_store_local(temp.path()).unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    queue
        .enqueue(
            EntityType::Entry,
            "cas-valid-entry",
            SyncOperation::Upsert,
            Some(r#"{"id":"cas-valid-entry","origin_project":"p"}"#),
        )
        .unwrap();
    queue
        .enqueue(
            EntityType::Entry,
            "cas-invalid-entry",
            SyncOperation::Upsert,
            Some(r#"{"id":"cas-invalid-entry","origin_project":"p"}"#),
        )
        .unwrap();

    let syncer = CloudSyncer::new_for_project(
        queue.clone(),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".to_string()),
            ..Default::default()
        },
        CloudSyncerConfig::default(),
        "p".to_string(),
        temp.path(),
    );
    let result = syncer.push_scoped(PushScope::EntriesOnly).unwrap();

    assert_eq!(
        result.pushed_entries, 1,
        "the valid neighbour is still reported as pushed"
    );
    assert_eq!(result.errors.len(), 1);
    assert!(result.errors[0].contains("cas-invalid-entry"));
    assert!(result.errors[0].contains("invalid_revision"));
    assert!(result.errors[0].contains("updated_at must be an RFC3339 timestamp"));

    let health = queue.health(5, chrono::Utc::now()).unwrap();
    assert!(health.last_error.unwrap().contains("cas-invalid-entry"));
    let remaining = queue.list_all(10).unwrap();
    assert_eq!(remaining.len(), 1, "the accepted neighbor is settled");
    assert_eq!(remaining[0].entity_id, "cas-invalid-entry");
    assert_eq!(remaining[0].retry_count, 1);
}

#[tokio::test]
async fn nul_rejection_preserves_task_payload_and_explains_cloud_blocker() {
    use crate::cloud::{CloudConfig, EntityType, SyncOperation};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/sync/push"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "tasks": {"inserted": 0, "updated": 0, "skipped": 1},
            "rows": [{"entity_type": "tasks", "id": "cas-nul",
                "outcome": "rejected", "reason": "invalid_json_nul"}]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    crate::store::open_store_local(temp.path()).unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    // Actual incident: valid JSON whose decoded task notes contain U+0000.
    let payload = r#"{"id":"cas-nul","origin_project":"p","notes":"original\u0000text"}"#;
    queue
        .enqueue(
            EntityType::Task,
            "cas-nul",
            SyncOperation::Upsert,
            Some(payload),
        )
        .unwrap();
    let syncer = CloudSyncer::new_for_project(
        queue.clone(),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".into()),
            ..Default::default()
        },
        CloudSyncerConfig::default(),
        "p".into(),
        temp.path(),
    );
    let result = syncer.push_scoped(PushScope::TasksOnly).unwrap();
    assert_eq!(result.pushed_tasks, 0);
    assert_eq!(result.remaining_backlog.failed, 1);
    assert_eq!(
        result
            .remaining_backlog
            .rejected_by_reason
            .get("invalid_json_nul"),
        Some(&1)
    );
    let row = queue.list_all(10).unwrap().pop().unwrap();
    assert_eq!(
        row.payload.as_deref(),
        Some(payload),
        "original text must survive rejection"
    );
    let diagnostic = row.last_error.as_deref().unwrap();
    assert!(
        diagnostic.contains("U+0000 in task notes now round-trips losslessly"),
        "{diagnostic}"
    );
    assert!(
        diagnostic.contains("cas cloud queue --retry --retry-reason invalid_json_nul"),
        "{diagnostic}"
    );
    assert!(!diagnostic.contains("repair-task-note-nuls"), "{diagnostic}");
    let requests = server.received_requests().await.unwrap();
    assert_eq!(
        decode_push_body(&requests[0])["tasks"][0]["notes"],
        "original\0text"
    );
    assert!(
        queue.intentional_park_counts(None, 5).unwrap().is_empty(),
        "the remote rejection remains a retryable failure until the targeted retry"
    );
}

#[tokio::test]
async fn team_push_serializes_task_dependency_collection() {
    use crate::cloud::{CloudConfig, CloudSyncer, CloudSyncerConfig, EntityType, SyncOperation};
    use flate2::read::GzDecoder;
    use std::io::Read;
    use tempfile::tempdir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let team_id = "team-cas-616e";
    Mock::given(method("POST"))
        .and(path(format!("/api/teams/{team_id}/sync/push")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "synced": {
                "task_dependencies": {
                    "inserted": 1,
                    "updated": 0,
                    "skipped": 0
                }
            }
        })))
        .expect(1)
        .mount(&server)
        .await;

    let temp = tempdir().unwrap();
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
        .enqueue_for_team(
            EntityType::TaskDependency,
            "cas-616e-from:cas-616e-to:blocks",
            SyncOperation::Upsert,
            Some(
                r#"{"from_id":"cas-616e-from","to_id":"cas-616e-to","dep_type":"blocks","created_at":"2026-09-01T12:00:00Z","origin_project":"p"}"#,
            ),
            team_id,
        )
        .unwrap();

    let syncer = CloudSyncer::new(
        queue.clone(),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".to_string()),
            ..Default::default()
        },
        CloudSyncerConfig::default(),
    );
    let result = tokio::task::spawn_blocking(move || syncer.push_team(team_id))
        .await
        .unwrap()
        .unwrap();

    assert_eq!(result.pushed_task_dependencies, 1);
    assert!(queue.pending_for_team(team_id, 10, 5).unwrap().is_empty());

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    let mut decoder = GzDecoder::new(requests[0].body.as_slice());
    let mut decoded = Vec::new();
    decoder.read_to_end(&mut decoded).unwrap();
    let payload: serde_json::Value = serde_json::from_slice(&decoded).unwrap();
    assert_eq!(payload["task_dependencies"][0]["from_id"], "cas-616e-from");
    assert_eq!(payload["task_dependencies"][0]["dep_type"], "blocks");
}

#[tokio::test]
async fn cas_596d_successful_team_push_rearms_only_transient_exhausted_rows_once() {
    use crate::cloud::{CloudConfig, CloudSyncer, CloudSyncerConfig, EntityType, SyncOperation};
    use tempfile::tempdir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let team_id = "team-401-403-auth-cas-596d";
    Mock::given(method("POST"))
        .and(path(format!("/api/teams/{team_id}/sync/push")))
        .respond_with(ResponseTemplate::new(200))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/sync/push"))
        .respond_with(ResponseTemplate::new(200))
        .expect(2)
        .mount(&server)
        .await;

    let temp = tempdir().unwrap();
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    let config = CloudSyncerConfig::default();
    let max_retries = config.max_retries;
    let dns_host = "cloud-auth-401-403.example.invalid";
    let dns_error = format!(
        "Network error: https://{dns_host}/api/teams/{team_id}/sync/push: resolve dns name '{dns_host}:443': No ip address for {dns_host}"
    );

    for (id, error, outcome) in [
        ("entry-dns-exhausted", dns_error.as_str(), None),
        (
            "entry-auth-exhausted",
            "Team push failed with status 401: unauthorized",
            None,
        ),
        (
            "entry-rejected-exhausted",
            "permanent cloud rejection: reason=project_mismatch",
            Some("rejected"),
        ),
        (
            "entry-stale-rejection-dns",
            dns_error.as_str(),
            Some("rejected"),
        ),
    ] {
        queue
            .enqueue_for_team(
                EntityType::Skill,
                id,
                SyncOperation::Upsert,
                Some(&format!(r#"{{"id":"{id}","origin_project":"p"}}"#)),
                team_id,
            )
            .unwrap();
        let row_id = queue
            .list_all(20)
            .unwrap()
            .into_iter()
            .find(|row| row.entity_id == id)
            .unwrap()
            .id;
        for _ in 0..max_retries {
            queue.mark_failed(row_id, error).unwrap();
        }
        if let Some(outcome) = outcome {
            queue
                .record_row_outcome(row_id, outcome, Some("test"))
                .unwrap();
        }
    }

    queue
        .enqueue(
            EntityType::Skill,
            "entry-personal-dns-exhausted",
            SyncOperation::Upsert,
            Some(r#"{"id":"entry-personal-dns-exhausted","origin_project":"p"}"#),
        )
        .unwrap();
    let personal_row = queue
        .list_all(20)
        .unwrap()
        .into_iter()
        .find(|row| row.entity_id == "entry-personal-dns-exhausted")
        .unwrap();
    for _ in 0..max_retries {
        queue.mark_failed(personal_row.id, &dns_error).unwrap();
    }

    queue
        .enqueue(
            EntityType::Skill,
            "entry-personal-null-team-dns-exhausted",
            SyncOperation::Upsert,
            Some(r#"{"id":"entry-personal-null-team-dns-exhausted","origin_project":"p"}"#),
        )
        .unwrap();
    let legacy_personal_row = queue
        .list_all(20)
        .unwrap()
        .into_iter()
        .find(|row| row.entity_id == "entry-personal-null-team-dns-exhausted")
        .unwrap();
    let db = rusqlite::Connection::open(temp.path().join("cas.db")).unwrap();
    db.execute(
        "UPDATE sync_queue SET team_id = NULL WHERE id = ?1",
        [legacy_personal_row.id],
    )
    .unwrap();
    drop(db);
    for _ in 0..max_retries {
        queue
            .mark_failed(legacy_personal_row.id, &dns_error)
            .unwrap();
    }

    let enqueue_successful_push = |id: &str| {
        queue
            .enqueue_for_team(
                EntityType::Skill,
                id,
                SyncOperation::Upsert,
                Some(&format!(r#"{{"id":"{id}","origin_project":"p"}}"#)),
                team_id,
            )
            .unwrap();
    };
    enqueue_successful_push("entry-cloud-contact-one");

    let syncer = Arc::new(CloudSyncer::new(
        queue.clone(),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".to_string()),
            ..Default::default()
        },
        config,
    ));
    let syncer_for_push = syncer.clone();
    let first = tokio::task::spawn_blocking(move || syncer_for_push.push_team(team_id))
        .await
        .unwrap()
        .unwrap();

    assert!(first.errors.is_empty(), "{:?}", first.errors);
    assert_eq!(first.pushed_skills, 1);
    let row = |id: &str| {
        queue
            .list_all(20)
            .unwrap()
            .into_iter()
            .find(|row| row.entity_id == id)
            .unwrap()
    };
    let dns = row("entry-dns-exhausted");
    assert_eq!(
        dns.retry_count, 0,
        "a successful Cloud push re-arms DNS failures"
    );
    assert!(dns.last_error.is_none());
    for id in [
        "entry-auth-exhausted",
        "entry-rejected-exhausted",
        "entry-stale-rejection-dns",
    ] {
        assert_eq!(row(id).retry_count, max_retries, "{id} stays parked");
    }

    for _ in 0..max_retries {
        queue
            .mark_failed(dns.id, &dns_error)
            .unwrap();
    }
    enqueue_successful_push("entry-cloud-contact-two");
    let syncer_for_push = syncer.clone();
    let second = tokio::task::spawn_blocking(move || syncer_for_push.push_team(team_id))
        .await
        .unwrap()
        .unwrap();

    assert!(second.errors.is_empty(), "{:?}", second.errors);
    assert_eq!(second.pushed_skills, 1);
    assert_eq!(row("entry-dns-exhausted").retry_count, max_retries);

    let syncer_for_personal_push = syncer.clone();
    tokio::task::spawn_blocking(move || {
        syncer_for_personal_push.push_personal_payload(serde_json::Map::new(), "test-token")
    })
    .await
    .unwrap()
    .unwrap();
    let personal_dns = row("entry-personal-dns-exhausted");
    assert_eq!(
        personal_dns.retry_count, 0,
        "a successful personal push re-arms DNS failures"
    );
    assert!(personal_dns.last_error.is_none());
    assert_eq!(
        row("entry-personal-null-team-dns-exhausted").retry_count,
        0,
        "a successful personal push re-arms legacy NULL team rows"
    );

    for _ in 0..max_retries {
        queue.mark_failed(personal_dns.id, &dns_error).unwrap();
    }
    let syncer_for_personal_push = syncer.clone();
    tokio::task::spawn_blocking(move || {
        syncer_for_personal_push.push_personal_payload(serde_json::Map::new(), "test-token")
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(row("entry-personal-dns-exhausted").retry_count, max_retries);
}

#[tokio::test]
async fn team_push_failure_includes_body_and_trace_headers() {
    use crate::cloud::{CloudConfig, CloudSyncer, CloudSyncerConfig, EntityType, SyncOperation};
    use tempfile::tempdir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let team_id = "team-c4c4-failure";
    Mock::given(method("POST"))
        .and(path(format!("/api/teams/{team_id}/sync/push")))
        .respond_with(
            ResponseTemplate::new(500)
                .insert_header("x-request-id", "request-c4c4")
                .insert_header("x-vercel-id", "iad1::request-c4c4")
                .set_body_string("team dependency batch failed"),
        )
        .mount(&server)
        .await;

    let temp = tempdir().unwrap();
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    queue
        .enqueue_for_team(
            EntityType::TaskDependency,
            "cas-c4c4-from:cas-c4c4-to:blocks",
            SyncOperation::Upsert,
            Some(
                r#"{"from_id":"cas-c4c4-from","to_id":"cas-c4c4-to","dep_type":"blocks","created_at":"2026-09-01T12:00:00Z","origin_project":"p"}"#,
            ),
            team_id,
        )
        .unwrap();

    let syncer = CloudSyncer::new(
        queue,
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".to_string()),
            ..Default::default()
        },
        // Keep all three real attempts without the 2 s + 4 s production backoff.
        CloudSyncerConfig {
            backoff_base_ms: 1,
            ..Default::default()
        },
    );
    let result = tokio::task::spawn_blocking(move || syncer.push_team(team_id))
        .await
        .unwrap()
        .unwrap();
    assert!(
        result.errors.iter().any(|error| {
            error.contains("status 500")
                && error.contains("team dependency batch failed")
                && error.contains("x-request-id=request-c4c4")
                && error.contains("x-vercel-id=iad1::request-c4c4")
        }),
        "team push error lost response diagnostics: {:?}",
        result.errors
    );
}

#[test]
fn push_response_is_backward_compatible_with_legacy_payload() {
    // Older cloud builds may return shapes like {"synced": {...}} or just
    // an empty body. Either must deserialize into a PushResponse whose
    // skipped field is None, so the client falls back to legacy
    // mark-synced behavior rather than treating the absence as "all
    // skipped".
    let legacy_synced_shape = r#"{"synced":{"entries":5,"tasks":0,"rules":0,"skills":0,"sessions":0,
                     "verifications":0,"events":0,"prompts":0,"file_changes":0,
                     "commit_links":0,"agents":0,"worktrees":0}}"#;
    let resp: PushResponse = serde_json::from_str(legacy_synced_shape)
        .expect("legacy {synced:...} body must still deserialize");
    assert!(resp.skipped.is_none());
    assert_eq!(resp.skipped_count_for("entries"), Ok(0));

    // Truly empty object — same expectation.
    let resp: PushResponse =
        serde_json::from_str("{}").expect("empty JSON object must deserialize");
    assert!(resp.skipped.is_none());
    assert_eq!(resp.skipped_count_for("entries"), Ok(0));
}

#[test]
fn push_response_skipped_count_threshold_drives_warn_path() {
    // This is the contract `push_batch` reads to decide whether to call
    // `mark_synced`: any non-zero count for the targeted entity type
    // triggers the warn-and-skip path; zero (or absent) triggers the
    // legacy mark-synced path. The test locks in the threshold so future
    // refactors of `skipped_count_for` can't silently change the gate.
    let body = r#"{"skipped":{"entries":1}}"#;
    let resp: PushResponse = serde_json::from_str(body).unwrap();
    assert!(
        resp.skipped_count_for("entries").unwrap() > 0,
        "warn-path must fire"
    );
    assert_eq!(
        resp.skipped_count_for("tasks"),
        Ok(0),
        "non-targeted entity types must not fire the warn-path"
    );
}

#[test]
fn push_response_parses_complete_per_row_outcomes() {
    let body = r#"{
        "tasks": {
            "inserted": 1,
            "updated": 1,
            "skipped": 1,
            "rows": [
                {"id": "task-inserted", "outcome": "inserted"},
                {"id": "task-updated", "outcome": "updated"},
                {"id": "task-skipped", "outcome": "skipped_lww"},
                {"id": "task-rejected", "outcome": "rejected", "reason": "project_mismatch"}
            ]
        }
    }"#;
    let response: PushResponse = serde_json::from_str(body).expect("per-row response parses");
    let rows = response
        .row_results_for(
            "tasks",
            [
                "task-inserted".to_string(),
                "task-updated".to_string(),
                "task-skipped".to_string(),
                "task-rejected".to_string(),
            ]
            .into_iter(),
        )
        .expect("row response validates")
        .expect("rows are present");

    assert!(matches!(
        rows["task-inserted"].outcome,
        PushRowOutcome::Inserted
    ));
    assert!(matches!(
        rows["task-updated"].outcome,
        PushRowOutcome::Updated
    ));
    assert!(matches!(
        rows["task-skipped"].outcome,
        PushRowOutcome::SkippedLww
    ));
    assert_eq!(
        rows["task-rejected"].reason.as_deref(),
        Some("project_mismatch")
    );
}

#[test]
fn push_response_rejects_incomplete_or_duplicate_per_row_outcomes() {
    let incomplete: PushResponse =
        serde_json::from_str(r#"{"entries":{"rows":[{"id":"entry-one","outcome":"inserted"}]}}"#)
            .unwrap();
    let error = incomplete
        .row_results_for(
            "entries",
            ["entry-one".to_string(), "entry-two".to_string()].into_iter(),
        )
        .unwrap_err();

    let duplicate: PushResponse = serde_json::from_str(
        r#"{"entries":{"rows":[
            {"id":"entry-one","outcome":"inserted"},
            {"id":"entry-one","outcome":"updated"}
        ]}}"#,
    )
    .unwrap();
    assert!(
        duplicate
            .row_results_for("entries", ["entry-one".to_string()].into_iter())
            .unwrap_err()
            .contains("duplicate id")
    );
}

#[tokio::test]
async fn push_response_aggregate_skip_acknowledges_the_whole_personal_batch() {
    use crate::cloud::{CloudConfig, EntityType, SyncOperation, SyncQueue};
    use tempfile::tempdir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/sync/push"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": {"inserted": 1, "updated": 0, "skipped": 1}
        })))
        .mount(&server)
        .await;

    let temp = tempdir().unwrap();
    // Pin the scratch root: the ephemeral-project guard refuses an unpinned
    // root under the temp directory, and a TempDir is exactly that.
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    crate::store::open_store_local(temp.path()).unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    queue
        .enqueue(
            EntityType::Entry,
            "entry-accepted",
            SyncOperation::Upsert,
            Some(r#"{"id":"entry-accepted","origin_project":"p"}"#),
        )
        .unwrap();
    queue
        .enqueue(
            EntityType::Entry,
            "entry-lww-skipped",
            SyncOperation::Upsert,
            Some(r#"{"id":"entry-lww-skipped","origin_project":"p"}"#),
        )
        .unwrap();

    let syncer = CloudSyncer::new_for_project(
        queue.clone(),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".to_string()),
            ..Default::default()
        },
        CloudSyncerConfig::default(),
        "p".to_string(),
        temp.path(),
    );
    let result = syncer.push_scoped(PushScope::EntriesOnly).unwrap();

    assert!(result.errors.is_empty(), "LWW skips are acknowledgements");
    assert_eq!(result.pushed_entries, 2);
    assert!(queue.list_all(10).unwrap().is_empty());
}

#[tokio::test]
async fn push_response_per_row_rejection_is_parked_without_poisoning_neighbors() {
    use crate::cloud::{CloudConfig, EntityType, SyncOperation, SyncQueue};
    use tempfile::tempdir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/sync/push"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": {
                "inserted": 1,
                "updated": 0,
                "skipped": 1,
                "rows": [
                    {"id": "entry-good", "outcome": "updated"},
                    {"id": "entry-rejected", "outcome": "rejected", "reason": "project_mismatch"}
                ]
            }
        })))
        .mount(&server)
        .await;

    let temp = tempdir().unwrap();
    // Pin the scratch root: the ephemeral-project guard refuses an unpinned
    // root under the temp directory, and a TempDir is exactly that.
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    crate::store::open_store_local(temp.path()).unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    for id in ["entry-good", "entry-rejected"] {
        queue
            .enqueue(
                EntityType::Entry,
                id,
                SyncOperation::Upsert,
                Some(&format!(r#"{{"id":"{id}","origin_project":"p"}}"#)),
            )
            .unwrap();
    }

    let syncer = CloudSyncer::new_for_project(
        queue.clone(),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".to_string()),
            ..Default::default()
        },
        CloudSyncerConfig::default(),
        "p".to_string(),
        temp.path(),
    );
    let result = syncer.push_scoped(PushScope::EntriesOnly).unwrap();

    // GH #668: a partially rejected batch reports both halves. The accepted
    // neighbour is counted as pushed and the refusal is still an error, so a
    // per-row rejection no longer erases the rows the cloud did write.
    assert_eq!(
        result.pushed_entries, 1,
        "the accepted neighbour is reported"
    );
    assert_eq!(result.errors.len(), 1);
    let remaining = queue.list_all(10).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].entity_id, "entry-rejected");
    assert_eq!(remaining[0].retry_count, 5);
    assert!(
        remaining[0]
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("project_mismatch"))
    );
}

#[test]
fn version_gate_requeues_only_after_minimum_and_is_idempotent() {
    let (_temp, queue) = {
        let temp = tempfile::tempdir().unwrap();
        // Pin the scratch root: the ephemeral-project guard refuses an unpinned
        // root under the temp directory, and a TempDir is exactly that.
        std::fs::write(
            temp.path().join("config.toml"),
            "[project]\ncanonical_id = \"p\"\n",
        )
        .unwrap();
        let queue = SyncQueue::open(temp.path()).unwrap();
        queue.init().unwrap();
        queue
            .enqueue(
                crate::cloud::EntityType::Task,
                "task-old-client",
                crate::cloud::SyncOperation::Upsert,
                Some(r#"{"id":"task-old-client","origin_project":"p"}"#),
            )
            .unwrap();
        queue
            .enqueue(
                crate::cloud::EntityType::Task,
                "task-new-enough",
                crate::cloud::SyncOperation::Upsert,
                Some(r#"{"id":"task-new-enough","origin_project":"p"}"#),
            )
            .unwrap();
        let ids = queue
            .pending(10, 5)
            .unwrap()
            .into_iter()
            .map(|item| item.id)
            .collect::<Vec<_>>();
        for _ in 0..5 {
            queue
                .mark_failed(
                    ids[0],
                    "Team push failed with status 400: Client version 3.4.2 is below minimum 3.5.0",
                )
                .unwrap();
            queue
                .mark_failed(
                    ids[1],
                    "Team push failed with status 400: Client version 3.4.2 is below minimum 3.4.9",
                )
                .unwrap();
        }
        (temp, queue)
    };

    assert_eq!(queue.requeue_version_gated_failures("3.4.8", 5).unwrap(), 0);
    assert!(
        queue
            .list_all(10)
            .unwrap()
            .iter()
            .all(|item| item.retry_count == 5 && item.last_error.is_some())
    );

    assert_eq!(queue.requeue_version_gated_failures("3.5.0", 5).unwrap(), 2);
    let requeued = queue.list_all(10).unwrap();
    assert!(
        requeued
            .iter()
            .all(|item| { item.retry_count == 0 && item.last_error.is_none() })
    );
    assert_eq!(queue.requeue_version_gated_failures("3.5.0", 5).unwrap(), 0);
}

#[tokio::test]
async fn version_gate_push_requeues_terminal_items_before_reading_pending_queue() {
    use crate::cloud::{CloudConfig, EntityType, SyncOperation, SyncQueue};
    use tempfile::tempdir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/sync/push"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": {"inserted": 1, "updated": 0, "skipped": 0}
        })))
        .mount(&server)
        .await;

    let temp = tempdir().unwrap();
    // Pin the scratch root: the ephemeral-project guard refuses an unpinned
    // root under the temp directory, and a TempDir is exactly that.
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    crate::store::open_store_local(temp.path()).unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    queue
        .enqueue(
            EntityType::Entry,
            "entry-version-gated",
            SyncOperation::Upsert,
            Some(r#"{"id":"entry-version-gated","origin_project":"p"}"#),
        )
        .unwrap();
    let id = queue.pending(10, 5).unwrap()[0].id;
    for _ in 0..5 {
        queue
            .mark_failed(
                id,
                "Push failed with status 400: Client version 3.4.2 is below minimum 3.5.0",
            )
            .unwrap();
    }

    let syncer = CloudSyncer::new_for_project(
        queue.clone(),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".to_string()),
            ..Default::default()
        },
        CloudSyncerConfig::default(),
        "p".to_string(),
        temp.path(),
    );
    let result = syncer.push_scoped(PushScope::EntriesOnly).unwrap();

    assert!(result.errors.is_empty());
    assert_eq!(result.pushed_entries, 1);
    assert!(queue.list_all(10).unwrap().is_empty());
}

// ---------------------------------------------------------------------------
// Cross-project team-task ownership (cas-2125).
// ---------------------------------------------------------------------------

fn team_task_fixture(
    id: &str,
    status: TaskStatus,
    project_id: &str,
    origin_project: &str,
    updated_at: chrono::DateTime<chrono::Utc>,
) -> serde_json::Value {
    let mut task = Task::new(id.to_string(), format!("task {id}"));
    task.status = status;
    task.updated_at = updated_at;
    if task.is_terminal() {
        task.closed_at = Some(updated_at);
        task.close_reason = Some("owner closed".to_string());
    }
    let mut raw = serde_json::to_value(task).unwrap();
    raw["project_id"] = serde_json::json!(project_id);
    raw["origin_project"] = serde_json::json!(origin_project);
    raw
}

/// cas-86eb: real team-pull/SQLite replay of the cas-2c41 park followed
/// by a stale owner row. Default RemoteWins must not hide a merge request.
#[tokio::test]
async fn team_pull_stale_active_row_preserves_local_park_cas_86eb() {
    let project = "park-owner";
    let parked_at = chrono::DateTime::parse_from_rfc3339("2026-09-30T01:04:30Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let mut local = Task::new("cas-2c41-replay".into(), "parked delivery".into());
    local.status = TaskStatus::AwaitingMerge;
    local.updated_at = parked_at;
    local.deliverables.parked_branch = Some("factory/replay".into());
    local.notes = "[2026-09-30 01:04] Close rejected: MERGE REQUIRED".into();
    let mut remote = team_task_fixture(
        &local.id,
        TaskStatus::InProgress,
        project,
        project,
        parked_at - chrono::Duration::seconds(30),
    );
    // The server's whole-row revision is not a lifecycle generation.
    remote["revision"] = serde_json::json!(9999);

    let (_temp, result, store, queue) =
        pull_team_task_fixtures(project, vec![remote], Some(local)).await;

    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let retained = store.get("cas-2c41-replay").unwrap();
    assert_eq!(retained.status, TaskStatus::AwaitingMerge);
    assert_eq!(
        retained.deliverables.parked_branch.as_deref(),
        Some("factory/replay")
    );
    assert_eq!(
        retained.updated_at, parked_at,
        "rejection must not advance local clock"
    );
    assert!(result.task_status_transitions.is_empty());
    assert_eq!(result.pulled_tasks, 0);
    assert_eq!(queue.list_conflicts(10).unwrap().len(), 1);
}

/// cas-b3f4: the lead corrects a task's proof scope (target) in the same
/// minute a peer parks it. The park wins the lifecycle on both machines and
/// the lead's target edit survives, whichever clock is newer; before the fix
/// the lead skipped the park as a lifecycle-timestamp loss (lead newer) or
/// took the peer's row wholesale and lost the target (peer newer).
#[tokio::test]
async fn team_pull_peer_park_beats_concurrent_scope_fix_and_keeps_target_cas_b3f4() {
    use crate::mcp::tools::core::task::audit::{parked_note, proof_scope_fix_note};
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let project = "cas-b3f4-project";
    let at = |value: &str| {
        chrono::DateTime::parse_from_rfc3339(value)
            .unwrap()
            .with_timezone(&chrono::Utc)
    };
    let wire = |task: &Task| {
        let mut raw = serde_json::to_value(task).unwrap();
        raw["project_id"] = serde_json::json!(project);
        raw["origin_project"] = serde_json::json!(project);
        raw
    };
    let target = cas_types::WorkTarget {
        repo_selector: format!("project:{project}"),
        target_branch: "main".into(),
    };
    let tip = "a".repeat(40);

    // The last case replays cas-7702: both rows record the start on the old
    // target, and the lead's later write lands 52 s after the park.
    for (peer_clock, lead_clock, started_elsewhere) in [
        ("2026-12-07T10:33:20Z", "2026-12-07T10:33:52Z", false),
        ("2026-12-07T10:33:52Z", "2026-12-07T10:33:20Z", false),
        ("2026-12-07T10:33:20Z", "2026-12-07T10:34:12Z", true),
    ] {
        let mut peer = Task::new("cas-b3f4-delivery".into(), "parked on the peer".into());
        peer.origin_project = Some(project.into());
        peer.assignee = Some("quiet-finch".into());
        peer.status = TaskStatus::AwaitingMerge;
        peer.updated_at = at(peer_clock);
        peer.deliverables
            .record_park(Some("factory/quiet-finch"), Some(tip.as_str()), None);
        peer.notes = parked_note(peer.updated_at, "MERGE REQUIRED");

        let mut lead = Task::new(peer.id.clone(), peer.title.clone());
        lead.origin_project = Some(project.into());
        lead.assignee = peer.assignee.clone();
        lead.updated_at = at(lead_clock);
        lead.deliverables.work_target = Some(target.clone());
        lead.deliverables.work_target_pinned = true;
        if started_elsewhere {
            let start = cas_types::FactoryBranchStart {
                work_target: cas_types::WorkTarget {
                    repo_selector: target.repo_selector.clone(),
                    target_branch: "epic/retired".into(),
                },
                assignee: "quiet-finch".into(),
                branch: "factory/quiet-finch".into(),
                base_sha: "b".repeat(40),
            };
            peer.deliverables.factory_branch_start = Some(start.clone());
            peer.deliverables.work_target = Some(target.clone());
            peer.deliverables.work_target_pinned = true;
            lead.deliverables.factory_branch_start = Some(start);
        }
        // The cas-7702 lead corrected the target hours before the park and
        // wrote no note afterwards.
        lead.notes = proof_scope_fix_note(
            if started_elsewhere { at("2026-12-07T06:00:00Z") } else { lead.updated_at },
            &cas_types::Agent::new("lead-id".into(), "lead".into()),
            "Setting target to main before it parks.",
            "Target is main.",
        );

        // The peer already holds its park and refuses the lead's Open row.
        let (_peer_temp, result, peer_store, _queue) =
            pull_team_task_fixtures(project, vec![wire(&lead)], Some(peer.clone())).await;
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert_eq!(peer_store.get(&peer.id).unwrap().status, TaskStatus::AwaitingMerge);

        // The lead pulls the park: it lands, and the target edit is kept.
        let (_lead_temp, result, lead_store, _queue) =
            pull_team_task_fixtures(project, vec![wire(&peer)], Some(lead.clone())).await;
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert_eq!(result.pulled_tasks, 1);
        let merged = lead_store.get(&lead.id).unwrap();
        assert_eq!(merged.status, TaskStatus::AwaitingMerge);
        assert_eq!(merged.deliverables.parked_branch.as_deref(), Some("factory/quiet-finch"));
        assert_eq!(merged.deliverables.factory_branch_anchor.as_deref(), Some(tip.as_str()));
        assert_eq!(merged.deliverables.work_target.as_ref(), Some(&target));
        assert!(merged.deliverables.work_target_pinned);
        assert!(merged.notes.contains(crate::mcp::tools::core::task::audit::PARKED_STATE));
        assert!(merged.notes.contains(crate::mcp::tools::core::task::audit::PROOF_SCOPE_FIX));

        // The peer takes the lead's merged row back and converges on it when
        // the lead's clock is the newer one; with the peer's clock ahead the
        // merged row ties the peer's own and the peer keeps its row.
        if lead.updated_at > peer.updated_at {
            let (_peer_temp, result, peer_store, _queue) =
                pull_team_task_fixtures(project, vec![wire(&merged)], Some(peer.clone())).await;
            assert!(result.errors.is_empty(), "{:?}", result.errors);
            let converged = peer_store.get(&peer.id).unwrap();
            assert_eq!(converged.status, TaskStatus::AwaitingMerge);
            assert_eq!(converged.deliverables.work_target.as_ref(), Some(&target));
            assert_eq!(converged.deliverables.parked_branch.as_deref(), Some("factory/quiet-finch"));
        }

        if started_elsewhere {
            // `cas cloud conflicts --accept-peer` restores the park from the
            // lead's Open row through this projection.
            let restored = crate::cloud::syncer::pull::peer_park_projection(&lead, &peer).unwrap();
            assert_eq!(restored.status, TaskStatus::AwaitingMerge);
            assert_eq!(restored.deliverables.work_target.as_ref(), Some(&target));
            assert_eq!(restored.deliverables.factory_branch_anchor.as_deref(), Some(tip.as_str()));

            // A park on a target that is neither the recorded start's nor the
            // lead's own stays refused.
            let mut stray = peer.clone();
            stray.deliverables.work_target = Some(cas_types::WorkTarget {
                repo_selector: target.repo_selector.clone(),
                target_branch: "epic/stray".into(),
            });
            let (_lead_temp, result, lead_store, _queue) =
                pull_team_task_fixtures(project, vec![wire(&stray)], Some(lead.clone())).await;
            assert!(result.errors.is_empty(), "{:?}", result.errors);
            assert_eq!(lead_store.get(&lead.id).unwrap().status, TaskStatus::Open);
        }
    }
}

/// cas-095a: two stores hold the same parked source and both saw retarget B.
/// One retargets to C in the same minute while the other appends an unrelated
/// note afterward. The later row clock must not pick B over C on either store.
#[test]
fn parked_retarget_in_one_minute_survives_a_later_unrelated_note_cas_095a() {
    use crate::mcp::tools::core::task::audit::{parked_note, proof_scope_fix_note};
    use cas_types::{Agent, WorkTarget};
    let at = |value: &str| {
        chrono::DateTime::parse_from_rfc3339(value).unwrap().with_timezone(&chrono::Utc)
    };
    let target = |branch: &str| WorkTarget {
        repo_selector: "project:replay".into(),
        target_branch: branch.into(),
    };
    let lead = Agent::new("lead-id".into(), "lead".into());
    let correction = |stamp: &str, branch: &str| {
        proof_scope_fix_note(
            at(stamp),
            &lead,
            "Retarget.",
            &format!("Work target is now project:replay @ {branch}."),
        )
    };
    let mut base = Task::new("cas-095a-replay".into(), "parked".into());
    base.assignee = Some("worker".into());
    base.status = TaskStatus::AwaitingMerge;
    base.deliverables.record_park(Some("factory/worker"), Some("a".repeat(40).as_str()), None);
    base.updated_at = at("2026-12-09T10:00:00Z");
    base.notes = parked_note(base.updated_at, "MERGE REQUIRED");
    base.notes.push_str(&format!("\n\n{}", correction("2026-12-09T10:05:10Z", "epic/b")));
    base.deliverables.work_target = Some(target("epic/b"));

    let mut retargeted = base.clone();
    retargeted.updated_at = at("2026-12-09T10:05:20Z");
    retargeted.deliverables.work_target = Some(target("epic/c"));
    retargeted.notes.push_str(&format!("\n\n{}", correction("2026-12-09T10:05:20Z", "epic/c")));
    let mut noted = base.clone();
    noted.updated_at = at("2026-12-09T10:05:50Z");
    noted.notes.push_str("\n\n[2026-12-09 10:05] 📝 PROGRESS unrelated bookkeeping");

    for (local, peer) in [(&noted, &retargeted), (&retargeted, &noted)] {
        let projected = crate::cloud::syncer::pull::parked_retarget_projection(local, peer).unwrap();
        assert_eq!(projected.deliverables.work_target, Some(target("epic/c")));
    }
}

#[tokio::test]
async fn parked_retarget_converges_and_resolves_a_retained_legacy_reopen() {
    use crate::mcp::tools::core::task::audit::{parked_note, proof_scope_fix_note, reopen_note};
    use crate::store::{open_rule_store_local, open_skill_store_local, open_store_local, open_task_store_local};
    use cas_store::AgentStore;
    use cas_types::{Agent, AgentRole, FactoryBranchStart, PortablePremergeApproval, WorkTarget, WorkerCompletionReceiptInput, WorkerDeliveryState};
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::{method, path}};

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("checkout");
    std::fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git")
            .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid"])
            .args(args).current_dir(&repo).output().unwrap();
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-q", "--bare", "../origin.git"]);
    git(&["init", "-q", "-b", "main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    git(&["branch", "epic/train"]);
    git(&["remote", "add", "origin", "../origin.git"]);
    let branch = "factory/worker";
    git(&["checkout", "-qb", branch]);
    git(&["commit", "-q", "--allow-empty", "-m", "delivery"]);
    let tip = git(&["rev-parse", "HEAD"]);
    git(&["push", "-q", "origin", branch, "main"]);

    let root = crate::store::init_cas_dir(&repo).unwrap();
    let project = "park-retarget-fixture";
    std::fs::write(root.join("config.toml"), format!("[project]\ncanonical_id='{project}'\n")).unwrap();
    env.set("CAS_ROOT", &root);
    env.set("CAS_CLONE_PATH", &repo);
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_SESSION_ID", "retarget-supervisor");
    let core = crate::mcp::CasCore::with_daemon(root.clone(), None, None);
    let supervisor = Agent::new_with_role("retarget-supervisor".into(), "supervisor".into(), AgentRole::Supervisor);
    core.open_agent_store().unwrap().register(&supervisor).unwrap();
    core.set_agent_id_for_testing(supervisor.id.clone());
    let service = crate::mcp::CasService::new(core, None);
    let store = open_task_store_local(&root).unwrap();

    let mut peer = Task::new("cas-retarget-replay".into(), "Retarget a parked delivery".into());
    peer.origin_project = Some(project.into());
    peer.assignee = Some("worker".into());
    peer.status = TaskStatus::AwaitingMerge;
    peer.pending_worktree_merge = true;
    peer.updated_at -= chrono::Duration::minutes(5);
    let target = WorkTarget { repo_selector: format!("project:{project}"), target_branch: "epic/train".into() };
    peer.deliverables.work_target = Some(target.clone());
    peer.deliverables.factory_branch_start = Some(FactoryBranchStart {
        work_target: target.clone(), assignee: "worker".into(), branch: branch.into(), base_sha: base.clone(),
    });
    peer.deliverables.record_park(Some(branch), Some(&tip), None);
    peer.deliverables.parked_close_reason = Some("Complete at the recorded source".into());
    peer.deliverables.premerge_approval = Some(PortablePremergeApproval {
        verdict_id: "ver-old-target".into(), dispatch_id: "dispatch-old-target".into(),
        approved_anchor: tip.clone(), delivery_cycle: 0,
    });
    peer.notes = parked_note(peer.updated_at, "MERGE REQUIRED");
    store.add(&peer).unwrap();
    let peer = store.get(&peer.id).unwrap();
    let receipt = cas_store::build_worker_completion_receipt(&WorkerCompletionReceiptInput {
        task_id: peer.id.clone(), worker_agent_id: "worker".into(), repo_selector: target.repo_selector,
        source_branch: branch.into(), commit_sha: tip, merge_base_sha: base.clone(),
        target_branch: target.target_branch, target_sha: base, proof_reference: "proof:worker".into(),
        scope_summary: "parked delivery".into(), artifact_path: None,
    }, "worker", peer.updated_at);
    cas_store::create_worker_delivery(&root, &receipt, WorkerDeliveryState::AwaitingMerge, "worker").unwrap();
    let request = serde_json::from_value(serde_json::json!({
        "action": "update", "id": peer.id, "proof_scope_fix": true,
        "target_branch": "main", "reason": "The train retired.",
    })).unwrap();
    let response = service.task(rmcp::handler::server::wrapper::Parameters(request)).await.unwrap();
    assert_ne!(response.is_error, Some(true), "{response:?}");
    let corrected = store.get(&peer.id).unwrap();
    assert_eq!(corrected.status, TaskStatus::AwaitingMerge);
    assert!(corrected.pending_worktree_merge && corrected.same_parked_source(&peer));
    assert!(corrected.deliverables.premerge_approval.is_none());
    assert_eq!(corrected.deliverables.parked_close_reason, peer.deliverables.parked_close_reason);

    let wire = |task: &Task| {
        let mut raw = serde_json::to_value(task).unwrap();
        raw["project_id"] = serde_json::json!(project);
        raw
    };
    let (peer_dir, result, peer_store, _) = pull_team_fixtures_with_delivery(
        project, vec![wire(&corrected)], vec![peer.clone()], Vec::new(), Vec::new(),
        1, Some(WorkerDeliveryState::AwaitingMerge), None,
    ).await;
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(peer_store.get(&peer.id).unwrap().lifecycle_matches(&corrected));
    assert_eq!(cas_store::get_latest_worker_delivery(peer_dir.path(), &peer.id).unwrap().unwrap().1.state,
        WorkerDeliveryState::Stale);

    let mut legacy = corrected.clone();
    legacy.status = TaskStatus::Open;
    legacy.pending_worktree_merge = false;
    store.update_if_current(&legacy, &corrected).unwrap();
    let server = MockServer::start().await;
    Mock::given(method("GET")).and(path("/api/teams/retarget-team/sync/pull"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "tasks": [wire(&peer)], "team_id": "retarget-team", "status": "ok",
            "pulled_at": chrono::Utc::now().to_rfc3339(),
        }))).mount(&server).await;
    let queue = Arc::new(SyncQueue::open(&root).unwrap());
    queue.init().unwrap();
    let pull = |strategy| {
        let syncer = CloudSyncer::new_for_project(queue.clone(), CloudConfig {
            endpoint: server.uri(), token: Some("test-token".into()), ..Default::default()
        }, CloudSyncerConfig { team_conflict_resolution: strategy, ..Default::default() },
            project.into(), &root);
        let result = syncer.pull_team("retarget-team", project, &*open_store_local(&root).unwrap(),
            &*store, &*open_rule_store_local(&root).unwrap(), &*open_skill_store_local(&root).unwrap()).unwrap();
        assert!(result.errors.is_empty(), "{:?}", result.errors);
    };
    pull(ConflictResolution::LocalWins);
    assert_eq!(store.get(&peer.id).unwrap().status, TaskStatus::Open);
    let conflict = queue.list_conflicts(10).unwrap().into_iter()
        .find(|row| row.strategy == "task_lifecycle_guard").unwrap();
    crate::cli::cloud::resolve_parked_retarget_conflict(&root, &queue, conflict.id, true).unwrap();
    let restored = store.get(&peer.id).unwrap();
    assert!(restored.lifecycle_matches(&corrected));

    let mut reopened = restored.clone();
    reopened.status = TaskStatus::Open;
    reopened.pending_worktree_merge = false;
    reopened.notes.push_str(&format!("\n\n{}", reopen_note(
        chrono::Utc::now(), TaskStatus::AwaitingMerge, false, &supervisor, "New work is required.",
    )));
    store.update_if_current(&reopened, &restored).unwrap();
    pull(ConflictResolution::KeepRecent);
    assert_eq!(store.get(&peer.id).unwrap().status, TaskStatus::Open);
    assert!(queue.list_conflicts(10).unwrap().iter().any(|row|
        row.strategy == "task_lifecycle_guard" && row.discarded_row_json.contains("lifecycle_timestamp")));

    // cas-7702: the scope fix retargeted a started task, and a later no-op write
    // kept the receiver's row newer than the park. The refused park is restored.
    let replay_target = |branch: &str| WorkTarget {
        repo_selector: format!("project:{project}"), target_branch: branch.into(),
    };
    let replay_start = FactoryBranchStart {
        work_target: replay_target("epic/train"), assignee: "worker".into(), branch: branch.into(),
        base_sha: peer.deliverables.factory_branch_start.clone().unwrap().base_sha,
    };
    let replay_tip = peer.deliverables.factory_branch_anchor.clone().unwrap();
    let parked_at = chrono::Utc::now() - chrono::Duration::minutes(30);
    let scope_fix = proof_scope_fix_note(
        parked_at - chrono::Duration::hours(1), &supervisor, "The train retired.", "Work target is now main.",
    );
    let mut replay_peer = Task::new("cas-7702-replay".into(), "Park refused as a lifecycle loss".into());
    replay_peer.origin_project = Some(project.into());
    replay_peer.assignee = Some("worker".into());
    replay_peer.status = TaskStatus::AwaitingMerge;
    replay_peer.pending_worktree_merge = true;
    replay_peer.updated_at = parked_at;
    replay_peer.deliverables.work_target = Some(replay_target("main"));
    replay_peer.deliverables.work_target_pinned = true;
    replay_peer.deliverables.factory_branch_start = Some(replay_start.clone());
    replay_peer.deliverables.record_park(Some(branch), Some(&replay_tip), None);
    replay_peer.notes = format!("{scope_fix}\n\n{}", parked_note(parked_at, "MERGE REQUIRED"));
    let mut replay_local = Task::new(replay_peer.id.clone(), replay_peer.title.clone());
    replay_local.origin_project = Some(project.into());
    replay_local.assignee = Some("worker".into());
    replay_local.updated_at = parked_at + chrono::Duration::seconds(52);
    replay_local.deliverables.work_target = Some(replay_target("main"));
    replay_local.deliverables.work_target_pinned = true;
    replay_local.deliverables.factory_branch_start = Some(replay_start);
    replay_local.notes = scope_fix;
    store.add(&replay_local).unwrap();
    let replay_local = store.get(&replay_peer.id).unwrap();
    queue.record_conflict(
        "task", &replay_peer.id,
        &serde_json::json!({"local": replay_local, "rejected_remote": replay_peer, "reason": "lifecycle_timestamp"}).to_string(),
        "local", "task_lifecycle_guard", None, None,
    ).unwrap();
    let conflict = queue.list_conflicts(20).unwrap().into_iter()
        .find(|row| row.entity_id == replay_peer.id).unwrap();
    crate::cli::cloud::resolve_parked_retarget_conflict(&root, &queue, conflict.id, true).unwrap();
    let restored = store.get(&replay_peer.id).unwrap();
    assert_eq!(restored.status, TaskStatus::AwaitingMerge);
    assert_eq!(restored.deliverables.factory_branch_anchor.as_deref(), Some(replay_tip.as_str()));
    assert_eq!(restored.deliverables.work_target, Some(replay_target("main")));
}

#[tokio::test]
async fn team_pull_tied_or_stale_lifecycle_fields_keep_local_evidence() {
    for offset in [0, -1] {
        let project = "park-evidence";
        let mut local = Task::new("cas-86eb-evidence".into(), "parked".into());
        local.status = TaskStatus::AwaitingMerge;
        local.updated_at = chrono::Utc::now() - chrono::Duration::minutes(2);
        local.pending_worktree_merge = true;
        local.deliverables.factory_branch_anchor = Some("a".repeat(40));
        local.deliverables.parked_branch = Some("factory/replay".into());
        let mut remote = local.clone();
        remote.updated_at += chrono::Duration::seconds(offset);
        remote.pending_worktree_merge = false;
        remote.deliverables = Default::default();
        let mut raw = serde_json::to_value(remote).unwrap();
        raw["project_id"] = serde_json::json!(project);
        raw["origin_project"] = serde_json::json!(project);
        let (_temp, result, store, queue) =
            pull_team_task_fixtures(project, vec![raw], Some(local.clone())).await;
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        let retained = store.get(&local.id).unwrap();
        assert!(retained.lifecycle_matches(&local));
        assert_eq!(retained.updated_at, local.updated_at);
        assert_eq!(result.pulled_tasks, 0);
        assert_eq!(
            queue.list_conflicts(10).unwrap()[0].strategy,
            "task_lifecycle_guard"
        );
    }
}

#[tokio::test]
async fn team_pull_preserves_live_started_owner_cas_c4a52() {
    use cas_store::SupervisorQueueStore;
    // A foreign machine can upload an old Open copy with a newer whole-row
    // clock. Neither clock order authorizes undoing a live worker's start.
    for offset in [-1, 60] {
        let project = "live-owner";
        let owner = cas_types::Agent::new("live-worker-id".into(), "live-worker".into());
        let mut local = Task::new("cas-c4a52-live".into(), "started work".into());
        local.status = TaskStatus::InProgress;
        local.assignee = Some(owner.name.clone());
        local.updated_at = chrono::Utc::now() - chrono::Duration::minutes(2);
        let mut raw = team_task_fixture(
            &local.id,
            TaskStatus::Open,
            project,
            project,
            local.updated_at + chrono::Duration::seconds(offset),
        );
        raw["assignee"] = serde_json::json!("dead-foreign-worker");
        raw["revision"] = serde_json::json!(9999);
        let (temp, result, store, queue) = pull_team_fixtures_with_delivery(
            project,
            vec![raw],
            vec![local.clone()],
            Vec::new(),
            Vec::new(),
            1,
            None,
            Some(owner),
        )
        .await;
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        let retained = store.get(&local.id).unwrap();
        assert_eq!(
            retained.status,
            TaskStatus::InProgress,
            "clock offset {offset}"
        );
        assert_eq!(retained.assignee, local.assignee);
        assert_eq!(retained.updated_at, local.updated_at);
        assert!(result.task_status_transitions.is_empty());
        assert_eq!(result.pulled_tasks, 0);
        assert_eq!(
            queue.list_conflicts(10).unwrap()[0].strategy,
            "task_lifecycle_guard"
        );
        let lifecycle = cas_store::SqliteSupervisorQueueStore::open(temp.path()).unwrap();
        let started = lifecycle
            .get_by_transition_key("live-owner-started")
            .unwrap()
            .unwrap();
        assert_eq!(started.event_type, "task_lifecycle");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&started.payload).unwrap()["transition"],
            "task_started"
        );
    }
}

#[tokio::test]
async fn team_pull_status_only_resume_preserves_assigned_execution_cas_45e7() {
    use cas_store::AgentStore;
    use crate::store::{open_rule_store_local, open_skill_store_local, open_store_local, open_task_store_local};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let project = "resume-without-lease";
    let team = "team-cas-45e7";
    let server = MockServer::start().await;
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::write(temp.path().join("config.toml"), format!("[project]\ncanonical_id = \"{project}\"\n")).unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    let tasks = open_task_store_local(temp.path()).unwrap();
    let entries = open_store_local(temp.path()).unwrap();
    let rules = open_rule_store_local(temp.path()).unwrap();
    let skills = open_skill_store_local(temp.path()).unwrap();
    let agents = cas_store::SqliteAgentStore::open(temp.path()).unwrap();
    agents.init().unwrap();
    let owner = cas_types::Agent::new_with_role("worker-45e7-id".into(), "worker-45e7".into(), cas_types::AgentRole::Worker);
    agents.register(&owner).unwrap();
    let mut local = Task::new("cas-45e7-live".into(), "resume work".into());
    local.origin_project = Some(project.into());
    local.assignee = Some(owner.name.clone());
    local.status = TaskStatus::InProgress;
    tasks.add(&local).unwrap();
    assert!(matches!(agents.try_claim(&local.id, &owner.id, 600, None).unwrap(), cas_types::ClaimResult::Success { .. }));
    local.status = TaskStatus::Blocked;
    tasks.update(&local).unwrap();
    agents.release_lease(&local.id, &owner.id).unwrap();
    // The supervisor's status-only update writes the task without claiming it.
    local.status = TaskStatus::InProgress;
    local.updated_at = tasks.update(&local).unwrap();
    assert!(agents.get_lease(&local.id).unwrap().is_none());
    let syncer = CloudSyncer::new(queue, CloudConfig {
        endpoint: server.uri(), token: Some("test-token".into()), ..Default::default()
    }, CloudSyncerConfig::default());

    for (offset, remote_status, applies, reassign) in [
        (-60, TaskStatus::Open, false, false),
        (60, TaskStatus::Open, false, false),
        (120, TaskStatus::Blocked, true, false),
        (180, TaskStatus::InProgress, true, true),
    ] {
        if reassign {
            // Restore assigned intent without a lease, then lose its owner.
            local.status = TaskStatus::InProgress;
            local.updated_at = tasks.update(&local).unwrap();
            let mut departed = owner.clone();
            departed.status = cas_types::AgentStatus::Shutdown;
            agents.update(&departed).unwrap();
        }
        let before = tasks.get(&local.id).unwrap();
        let mut remote = local.clone();
        remote.status = remote_status;
        if reassign {
            remote.assignee = Some("peer-worker".into());
        }
        remote.updated_at += chrono::Duration::seconds(offset);
        let mut raw = serde_json::to_value(&remote).unwrap();
        raw["project_id"] = serde_json::json!(project);
        server.reset().await;
        Mock::given(method("GET"))
            .and(path(format!("/api/teams/{team}/sync/pull")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "entries": [], "tasks": [raw], "rules": [], "skills": [],
                "pulled_at": remote.updated_at, "team_id": team, "status": "ok",
            })))
            .mount(&server).await;
        let result = syncer.pull_team(team, project, entries.as_ref(), tasks.as_ref(), rules.as_ref(), skills.as_ref()).unwrap();
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        let stored = tasks.get(&local.id).unwrap();
        assert_eq!(stored.status, if applies { remote_status } else { before.status }, "offset={offset}");
        assert_eq!(stored.assignee, if applies { remote.assignee.clone() } else { before.assignee.clone() });
        if !applies {
            assert_eq!(stored.updated_at, before.updated_at);
            assert_eq!(result.pulled_tasks, 0);
            assert!(result.task_status_transitions.is_empty());
        } else {
            assert_eq!(stored.updated_at, remote.updated_at);
            assert_eq!(result.pulled_tasks, 1);
            assert_eq!(result.task_status_transitions.len(), usize::from(before.status != remote_status));
        }
    }
}


#[tokio::test]
async fn team_pull_newer_remote_lifecycle_updates_still_apply() {
    for (before, after) in [
        (TaskStatus::Open, TaskStatus::InProgress),
        (TaskStatus::InProgress, TaskStatus::Closed),
        (TaskStatus::InProgress, TaskStatus::Cancelled),
        (TaskStatus::Blocked, TaskStatus::InProgress),
        (TaskStatus::AwaitingMerge, TaskStatus::InProgress),
        (TaskStatus::AwaitingMerge, TaskStatus::Closed),
    ] {
        let project = "fresh-owner";
        let mut local = Task::new("cas-86eb-fresh".into(), "fresh lifecycle".into());
        local.status = before;
        let owner = cas_types::Agent::new("live-worker-id".into(), "live-worker".into());
        local.assignee = Some(owner.name.clone());
        local.updated_at = chrono::Utc::now() - chrono::Duration::minutes(2);
        let mut raw = team_task_fixture(
            &local.id,
            after,
            project,
            project,
            local.updated_at + chrono::Duration::minutes(1),
        );
        if before == TaskStatus::AwaitingMerge {
            raw["notes"] = serde_json::json!(format!(
                "[{}] Decision: changes requested by supervisor. Correct delivery",
                (local.updated_at + chrono::Duration::minutes(1)).format("%Y-%m-%d %H:%M"),
            ));
        }
        if !matches!(after, TaskStatus::Closed | TaskStatus::Cancelled) {
            raw["assignee"] = serde_json::json!(local.assignee);
        }
        let (_temp, result, store, _queue) = pull_team_fixtures_with_delivery(
            project,
            vec![raw],
            vec![local.clone()],
            Vec::new(),
            Vec::new(),
            1,
            None,
            Some(owner),
        )
        .await;
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert_eq!(result.pulled_tasks, 1);
        assert_eq!(store.get(&local.id).unwrap().status, after);
        assert_eq!(result.task_status_transitions.len(), 1);
    }
}

#[tokio::test]
async fn team_pull_reports_peer_close_blocked_by_local_lifecycle_cas_33bc() {
    for (offset, reason) in [
        (-1, "lifecycle_timestamp"),
        (60, "local_mutation_or_delivery_or_live_execution"),
    ] {
        let project = "peer-close-owner";
        let mut local = Task::new("cas-peer-closed".into(), "peer delivery".into());
        local.status = TaskStatus::AwaitingMerge;
        local.updated_at = chrono::Utc::now() - chrono::Duration::minutes(2);
        local.deliverables.parked_branch = Some("factory/replay".into());
        let remote = team_task_fixture(
            &local.id,
            TaskStatus::Closed,
            project,
            project,
            local.updated_at + chrono::Duration::seconds(offset),
        );
        let (temp, result, store, queue) = pull_team_fixtures_with_delivery(
            project,
            vec![remote],
            vec![local.clone()],
            Vec::new(),
            Vec::new(),
            1,
            Some(cas_types::WorkerDeliveryState::AwaitingMerge),
            None,
        )
        .await;

        assert_eq!(store.get(&local.id).unwrap().status, TaskStatus::AwaitingMerge);
        assert_eq!(result.pulled_tasks, 0);
        assert!(result.task_status_transitions.is_empty());
        assert!(result.errors.iter().any(|error| {
            error.contains(&local.id)
                && error.contains("awaiting_merge")
                && error.contains(reason)
                && error.contains("cas cloud conflicts --json")
        }), "peer close must name the skipped row and guard: {:?}", result.errors);

        // cas-45f4: after the cursor advances, both pull paths must still
        // surface the journaled guard even when Cloud sends no task rows.
        use crate::store::{
            open_commit_link_store, open_event_store, open_file_change_store,
            open_prompt_store, open_rule_store_local, open_skill_store_local,
            open_spec_store, open_store_local,
        };
        use wiremock::matchers::{method, path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let team_id = "team-cas-2125";
        let watermark = "2026-09-01T12:00:00Z";
        assert_eq!(
            queue.get_metadata(&format!("last_team_pull_at_{team_id}_{project}")).unwrap().as_deref(),
            Some(watermark),
        );
        // Give the personal scope an established cursor too.
        queue.set_metadata("last_pull_at", watermark).unwrap();
        for endpoint in [super::pull::PULL_PATH.to_string(), format!("/api/teams/{team_id}/sync/pull")] {
            Mock::given(method("GET"))
                .and(path(endpoint))
                .and(query_param("since", watermark))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "entries": [], "tasks": [], "rules": [], "skills": [],
                    "pulled_at": watermark, "team_id": team_id, "status": "ok",
                })))
                .expect(2)
                .mount(&server)
                .await;
        }
        let pull = |team: bool| {
            // A new syncer proves that the warning survives process-local state.
            let syncer = CloudSyncer::new_for_project(
                queue.clone(),
                crate::cloud::CloudConfig {
                    endpoint: server.uri(), token: Some("test-token".into()),
                    ..Default::default()
                },
                CloudSyncerConfig::default(), project.into(), temp.path(),
            );
            let entries = open_store_local(temp.path()).unwrap();
            let rules = open_rule_store_local(temp.path()).unwrap();
            let skills = open_skill_store_local(temp.path()).unwrap();
            if team {
                syncer.pull_team(team_id, project, entries.as_ref(), store.as_ref(), rules.as_ref(), skills.as_ref())
            } else {
                syncer.pull(
                    entries.as_ref(), store.as_ref(), rules.as_ref(), skills.as_ref(),
                    open_spec_store(temp.path()).unwrap().as_ref(),
                    open_event_store(temp.path()).unwrap().as_ref(),
                    open_prompt_store(temp.path()).unwrap().as_ref(),
                    open_file_change_store(temp.path()).unwrap().as_ref(),
                    open_commit_link_store(temp.path()).unwrap().as_ref(),
                )
            }.unwrap()
        };
        let journal_count = queue.list_conflicts(100).unwrap().len();
        for team in [false, true] {
            let second = pull(team);
            assert_eq!(second.pulled_tasks, 0);
            assert_eq!(second.errors, result.errors, "guard must persist on empty pull (team={team})");
            assert_eq!(queue.list_conflicts(100).unwrap().len(), journal_count, "reporting must not journal the conflict again");
        }
        let mut resolved = store.get(&local.id).unwrap();
        resolved.status = TaskStatus::Closed;
        store.update(&resolved).unwrap();
        for team in [false, true] {
            assert!(pull(team).errors.is_empty(), "resolved guard must stop surfacing (team={team})");
        }
    }
}

#[tokio::test]
async fn successful_pull_keeps_applied_data_when_guard_report_read_fails_cas_963f() {
    use crate::store::{
        open_commit_link_store, open_event_store, open_file_change_store,
        open_prompt_store, open_rule_store_local, open_skill_store_local,
        open_spec_store, open_store_local, open_task_store_local,
    };
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    for team in [false, true] {
        let project = "guard-read-project";
        let team_id = "guard-read-team";
        let watermark = "2026-10-23T01:00:00Z";
        let server = MockServer::start().await;
        let endpoint = if team {
            format!("/api/teams/{team_id}/sync/pull")
        } else {
            super::pull::PULL_PATH.to_string()
        };
        Mock::given(method("GET"))
            .and(path(endpoint))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "entries": [], "rules": [], "skills": [], "team_id": team_id,
                "tasks": [team_task_fixture("cas-963f-applied", TaskStatus::Open,
                    project, project, chrono::Utc::now())],
                "pulled_at": watermark, "status": "ok",
            })))
            .expect(1)
            .mount(&server)
            .await;
        let temp = tempfile::TempDir::new().unwrap();
        std::fs::write(temp.path().join("config.toml"),
            format!("[project]\ncanonical_id = \"{project}\"\n")).unwrap();
        let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
        queue.init().unwrap();
        let entries = open_store_local(temp.path()).unwrap();
        let tasks = open_task_store_local(temp.path()).unwrap();
        let rules = open_rule_store_local(temp.path()).unwrap();
        let skills = open_skill_store_local(temp.path()).unwrap();
        let specs = open_spec_store(temp.path()).unwrap();
        let events = open_event_store(temp.path()).unwrap();
        let prompts = open_prompt_store(temp.path()).unwrap();
        let changes = open_file_change_store(temp.path()).unwrap();
        let commits = open_commit_link_store(temp.path()).unwrap();
        // Break only the advisory journal read in this disposable database.
        // Normal row application and pull cursor writes remain available.
        rusqlite::Connection::open(temp.path().join("cas.db")).unwrap()
            .execute_batch("DROP TABLE sync_conflicts").unwrap();
        let syncer = CloudSyncer::new_for_project(
            queue.clone(),
            crate::cloud::CloudConfig {
                endpoint: server.uri(), token: Some("test-token".into()),
                ..Default::default()
            },
            CloudSyncerConfig::default(), project.into(), temp.path(),
        );
        let pulled = if team {
            syncer.pull_team(team_id, project, entries.as_ref(), tasks.as_ref(), rules.as_ref(), skills.as_ref())
        } else {
            syncer.pull(entries.as_ref(), tasks.as_ref(), rules.as_ref(), skills.as_ref(),
                specs.as_ref(), events.as_ref(), prompts.as_ref(), changes.as_ref(), commits.as_ref())
        };
        assert_eq!(tasks.get("cas-963f-applied").unwrap().status, TaskStatus::Open);
        let cursor = if team { format!("last_team_pull_at_{team_id}_{project}") } else { "last_pull_at".into() };
        assert_eq!(queue.get_metadata(&cursor).unwrap().as_deref(), Some(watermark));
        let result = pulled.expect("advisory guard read must not fail an already applied pull");
        assert_eq!(result.pulled_tasks, 1);
        assert!(result.errors.iter().any(|error| error.contains("guarded peer closes")
            && error.contains("sync_conflicts")), "team={team}: {:?}", result.errors);
    }
}

#[tokio::test]
async fn team_pull_parks_malformed_task_and_continues_to_valid_neighbor() {
    let valid = team_task_fixture(
        "cas-c4c4-valid-neighbor",
        TaskStatus::Open,
        "owner-project",
        "owner-project",
        chrono::Utc::now(),
    );
    let mut malformed = team_task_fixture(
        "cas-36fd",
        TaskStatus::Open,
        "owner-project",
        "owner-project",
        chrono::Utc::now(),
    );
    malformed["status"] = serde_json::json!(42);

    let (_temp, result, task_store, queue) =
        pull_team_task_fixtures("owner-project", vec![malformed, valid], None).await;

    assert!(
        result.errors.iter().any(|error| {
            error.contains("task deserialize error") && error.contains("id=cas-36fd")
        }),
        "malformed row must retain its id and reason: {:?}",
        result.errors
    );
    assert!(task_store.get("cas-c4c4-valid-neighbor").is_ok());
    assert!(task_store.get("cas-36fd").is_err());
    let conflicts = queue.list_conflicts(10).unwrap();
    assert!(conflicts.iter().any(|conflict| {
        conflict.entity_id == "cas-36fd"
            && conflict.strategy == "pull_deserialize"
            && conflict.discarded_row_json.contains("cas-36fd")
    }));
}

// Replay the deployed Cloud envelope: two old project identities own the
// duplicates, while an unrelated accepted row must still leave the queue.
async fn duplicate_project_rejection_scenario(team: bool) {
    use crate::cloud::{CloudConfig, EntityType, SyncOperation};
    use tempfile::tempdir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let counts = serde_json::json!({"tasks": {"inserted": 1, "updated": 0, "skipped": 2}});
    let mut response = if team {
        serde_json::json!({"synced": counts})
    } else {
        counts
    };
    response["rows"] = serde_json::json!([
        {"entity_type": "tasks", "id": "cas-new", "outcome": "inserted"},
        {"entity_type": "tasks", "id": "cas-old-a", "outcome": "rejected",
         "reason": "duplicate_of_other_project", "existing_canonical_id": "accounting"},
        {"entity_type": "tasks", "id": "cas-old-b", "outcome": "rejected",
         "reason": "duplicate_of_other_project", "existing_canonical_id": "petra-stella-accounting"}
    ]);
    Mock::given(method("POST"))
        .and(path(if team {
            "/api/teams/accounting-team/sync/push"
        } else {
            "/api/sync/push"
        }))
        .respond_with(ResponseTemplate::new(200).set_body_json(response))
        .expect(1)
        .mount(&server)
        .await;

    let temp = tempdir().unwrap();
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"richards-llc-accounting\"\n",
    )
    .unwrap();
    crate::store::open_store_local(temp.path()).unwrap();
    let tasks = crate::store::open_task_store_local(temp.path()).unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    for id in ["cas-new", "cas-old-a", "cas-old-b"] {
        let mut task = Task::new(id.into(), "Accounting work".into());
        task.origin_project = Some("richards-llc-accounting".into());
        tasks.add(&task).unwrap();
        let payload = serde_json::to_string(&task).unwrap();
        if team {
            queue
                .enqueue_for_team(
                    EntityType::Task,
                    id,
                    SyncOperation::Upsert,
                    Some(&payload),
                    "accounting-team",
                )
                .unwrap();
        } else {
            queue
                .enqueue(EntityType::Task, id, SyncOperation::Upsert, Some(&payload))
                .unwrap();
        }
    }
    let config = CloudSyncerConfig::default();
    let max_retries = config.max_retries;
    let syncer = CloudSyncer::new_for_project(
        queue.clone(),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".into()),
            ..Default::default()
        },
        config,
        "richards-llc-accounting".into(),
        temp.path(),
    );
    let result = if team {
        syncer.push_team("accounting-team").unwrap()
    } else {
        syncer.push_scoped(PushScope::TasksOnly).unwrap()
    };
    assert_eq!(result.pushed_tasks, 1, "{:?}", result.errors);
    let remaining = queue.list_all(10).unwrap();
    assert_eq!(remaining.len(), 2, "only the duplicates stay parked");
    for (id, owner) in [
        ("cas-old-a", "accounting"),
        ("cas-old-b", "petra-stella-accounting"),
    ] {
        assert!(result.concise_errors().iter().any(|error| {
            error.contains(id) && error.contains(&format!("existing_project={owner}"))
        }));
        let row = remaining.iter().find(|row| row.entity_id == id).unwrap();
        assert_eq!(row.retry_count, max_retries);
        assert_eq!(
            row.last_reason.as_deref(),
            Some("duplicate_of_other_project")
        );
        let visible = row
            .last_error
            .as_deref()
            .unwrap()
            .split("; server response:")
            .next()
            .unwrap();
        assert!(
            visible.contains(&format!("existing_project={owner}")),
            "{visible}"
        );
        assert!(
            visible.contains("cas cloud project --adopt-aliases"),
            "{visible}"
        );
        assert!(visible.contains("retire the local duplicate"), "{visible}");
        assert!(!visible.contains("unrecognized"), "{visible}");
    }
}

#[tokio::test]
async fn duplicate_project_rejection_names_owner_and_remedy_personal() {
    duplicate_project_rejection_scenario(false).await;
}

#[tokio::test]
async fn duplicate_project_rejection_names_owner_and_remedy_team() {
    duplicate_project_rejection_scenario(true).await;
}

#[test]
fn duplicate_project_rejection_without_owner_keeps_legacy_response_compatible() {
    let row: PushRowResult = serde_json::from_value(serde_json::json!({
        "id": "cas-old", "outcome": "rejected", "reason": "duplicate_of_other_project"
    }))
    .unwrap();
    assert_eq!(row.rejection_context(), "duplicate_of_other_project");
    assert!(!row.rejection_is_retryable());
}

/// Every reason the deployed cloud can return maps to a distinct, actionable
/// remediation; an unknown reason says so instead of inventing a fix.
#[test]
fn every_push_reason_has_its_own_remediation() {
    for reason in [
        "project_mismatch",
        "project_identity_conflict",
        "duplicate_of_other_project",
        "scope_mismatch",
        "revision_conflict",
        "invalid_json_nul",
        "version_gate",
        "sync_limit_exceeded",
    ] {
        let hint = push_reason_hint(reason);
        assert!(
            !hint.starts_with("unrecognized"),
            "{reason} must name its own repair"
        );
    }
    assert!(push_reason_hint("brand_new_server_reason").starts_with("unrecognized"));
}

#[test]
fn batch_identity_error_recovers_its_structured_reason() {
    for reason in ["project_identity_conflict", "duplicate_of_other_project"] {
        let error = crate::error::CasError::Other(format!(
            "Push failed with status 409: {}",
            serde_json::json!({"error": reason})
        ));
        assert_eq!(push_reason_from_error(&error).as_deref(), Some(reason));
    }
}

#[tokio::test]
async fn cas_fd42_incomplete_task_inventory_cannot_resurrect_endpoints() {
    let (_temp, queue, result, _syncer, _server) =
        fd42_repair_fixture(true, serde_json::json!({"status":"ok"}), false).await;
    assert_eq!(result.healed_task_dependencies_to_cloud, 0);
    assert!(
        result
            .errors
            .iter()
            .any(|error| error.contains("missing tasks inventory"))
    );
    assert!(
        queue
            .pending_for_team("fd42-team", 10, 5)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        queue.list_all(10).unwrap()[0].last_reason.as_deref(),
        Some("orphan_dependency")
    );
}

/// cas-9b5d fixture: a pinned personal store whose push replies acknowledge
/// every task and dependency it receives, with a deliberately small batch so
/// the prowl head-of-line shape (one full batch of waiting edges) is cheap.
async fn cas_9b5d_personal_fixture(
    batch_size: usize,
) -> (
    tempfile::TempDir,
    Arc<SyncQueue>,
    CloudSyncer,
    wiremock::MockServer,
) {
    use crate::cloud::CloudConfig;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/sync/push"))
        .respond_with(|request: &wiremock::Request| {
            let body = decode_push_body(request);
            let mut reply = serde_json::Map::new();
            for key in ["tasks", "task_dependencies"] {
                if let Some(rows) = body.get(key).and_then(|rows| rows.as_array()) {
                    reply.insert(
                        key.to_string(),
                        serde_json::json!({"inserted": rows.len(), "updated": 0, "skipped": 0}),
                    );
                }
            }
            ResponseTemplate::new(200).set_body_json(serde_json::Value::Object(reply))
        })
        .mount(&server)
        .await;
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    crate::store::open_store_local(temp.path()).unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    let syncer = CloudSyncer::new_for_project(
        queue.clone(),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".into()),
            ..Default::default()
        },
        CloudSyncerConfig {
            batch_size,
            ..Default::default()
        },
        "p".into(),
        temp.path(),
    );
    (temp, queue, syncer, server)
}

fn cas_9b5d_enqueue_task(queue: &SyncQueue, id: &str) {
    use crate::cloud::{EntityType, SyncOperation};
    queue
        .enqueue(
            EntityType::Task,
            id,
            SyncOperation::Upsert,
            Some(&format!(r#"{{"id":"{id}","title":"{id}","origin_project":"p"}}"#)),
        )
        .unwrap();
}

fn cas_9b5d_enqueue_edge(queue: &SyncQueue, from: &str, to: &str) {
    use crate::cloud::{EntityType, SyncOperation};
    queue
        .enqueue(
            EntityType::TaskDependency,
            &format!("{from}:{to}:blocks"),
            SyncOperation::Upsert,
            Some(&format!(
                r#"{{"from_id":"{from}","to_id":"{to}","dep_type":"blocks","origin_project":"p"}}"#
            )),
        )
        .unwrap();
}

/// cas-9b5d (prowl gabber-studio): the endpoint tasks were rejected as
/// team_owned_project and parked, and the oldest pending batch was made of
/// edges waiting on them. The edges waited forever, every round pushed
/// nothing, and the push stopped "after making no progress" on every daemon
/// tick, so the thousands of rows behind them were never sent.
#[tokio::test]
async fn cas_9b5d_parked_endpoints_do_not_wedge_the_personal_push() {
    let (_temp, queue, syncer, server) = cas_9b5d_personal_fixture(2).await;
    let max_retries = CloudSyncerConfig::default().max_retries;
    for id in ["parked-a", "parked-b"] {
        cas_9b5d_enqueue_task(&queue, id);
        let row = queue
            .list_all(10)
            .unwrap()
            .into_iter()
            .find(|row| row.entity_id == id)
            .unwrap();
        queue
            .record_row_outcome(row.id, "rejected", Some("team_owned_project"))
            .unwrap();
        queue
            .park_failed(
                row.id,
                "cloud rejected tasks: reason=team_owned_project",
                max_retries,
            )
            .unwrap();
    }
    cas_9b5d_enqueue_edge(&queue, "parked-a", "parked-b");
    cas_9b5d_enqueue_edge(&queue, "parked-b", "parked-a");
    cas_9b5d_enqueue_task(&queue, "live-task");

    let result = syncer.push().unwrap();

    assert!(
        !result
            .errors
            .iter()
            .any(|error| error.contains("no progress")),
        "{:?}",
        result.errors
    );
    assert_eq!(result.pushed_tasks, 1, "the row behind the edges is sent");
    assert_eq!(result.pushed_task_dependencies, 0, "edges stay withheld");
    let rows = queue.list_all(10).unwrap();
    assert!(rows.iter().all(|row| row.entity_id != "live-task"));
    let edges: Vec<_> = rows
        .iter()
        .filter(|row| row.entity_type == crate::cloud::EntityType::TaskDependency)
        .collect();
    assert_eq!(edges.len(), 2);
    for edge in edges {
        assert_eq!(edge.retry_count, max_retries, "edge leaves the pending queue");
        assert_eq!(
            edge.last_reason.as_deref(),
            Some("dependency_endpoint_unavailable")
        );
        let error = edge.last_error.as_deref().unwrap();
        assert!(error.contains("team_owned_project"), "{error}");
    }
    assert_eq!(
        queue
            .intentional_park_counts(None, max_retries)
            .unwrap()
            .get("dependency_endpoint_unavailable"),
        Some(&2)
    );
    let posts = server.received_requests().await.unwrap();
    assert!(posts.iter().all(|request| {
        decode_push_body(request)
            .get("task_dependencies")
            .is_none()
    }));
}

/// cas-9b5d: edges older than their still-pending endpoint tasks must not
/// fill the FIFO batch either, or the endpoints are never reached.
#[tokio::test]
async fn cas_9b5d_edges_ahead_of_pending_endpoints_do_not_fill_the_batch() {
    let (_temp, queue, syncer, server) = cas_9b5d_personal_fixture(2).await;
    cas_9b5d_enqueue_edge(&queue, "late-a", "late-b");
    cas_9b5d_enqueue_edge(&queue, "late-b", "late-a");
    cas_9b5d_enqueue_task(&queue, "late-a");
    cas_9b5d_enqueue_task(&queue, "late-b");

    let result = syncer.push().unwrap();

    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(result.pushed_tasks, 2);
    assert_eq!(result.pushed_task_dependencies, 2);
    assert!(queue.list_all(10).unwrap().is_empty());
    let posts = server.received_requests().await.unwrap();
    let first = decode_push_body(&posts[0]);
    assert!(first.get("tasks").is_some(), "{first}");
    assert!(first.get("task_dependencies").is_none(), "{first}");
}


/// GH1268: only an exact, itemized equivalent write retires personal transport.
/// All stores and the HTTP boundary are disposable; no live queue is opened.
#[tokio::test]
async fn cas_5986_team_linked_mixed_transport_requires_exact_delivery_cas_d152() {
    for (explicit_team, team_only) in [(true, false), (true, true), (false, false)] {
        check(explicit_team, team_only).await;
    }

    async fn check(explicit_team: bool, team_only: bool) {
    use crate::cloud::{CloudConfig, EntityType, SyncOperation};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    let tasks = crate::store::open_task_store_local(temp.path()).unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    let mut legacy = crate::types::Task::new("legacy".into(), "Legacy personal copy".into());
    legacy.origin_project = Some("p".into());
    tasks.add(&legacy).unwrap();
    queue.enqueue(EntityType::Task, "legacy", SyncOperation::Upsert,
        Some(&serde_json::to_string(&legacy).unwrap())).unwrap();
    for id in [
        "absent",
        "different",
        "duplicate",
        "lww",
        "transformed",
        "raced",
        "aggregate",
    ] {
        let mut value = serde_json::json!({"id":id, "scope":"project", "origin_project":"p", "title":"personal"});
        if id == "transformed" {
            value.as_object_mut().unwrap().remove("scope");
        }
        let kind = if id == "aggregate" {
            EntityType::Skill
        } else {
            EntityType::Task
        };
        queue
            .enqueue(kind, id, SyncOperation::Upsert, Some(&value.to_string()))
            .unwrap();
        if id != "absent" {
            if id == "different" {
                value["title"] = "team".into();
            }
            queue
                .enqueue_for_team(
                    kind,
                    id,
                    SyncOperation::Upsert,
                    Some(&value.to_string()),
                    "team-1",
                )
                .unwrap();
        }
    }
    let race_queue = queue.clone();
    Mock::given(method("POST")).and(path("/api/teams/team-1/sync/push"))
        .respond_with(move |request: &wiremock::Request| {
            let body = decode_push_body(request);
            if body.get("skills").is_some() {
                return ResponseTemplate::new(200).set_body_json(serde_json::json!({"synced":{"skills":1}}));
            }
            let replacement = serde_json::json!({"id":"raced", "scope":"project", "origin_project":"p", "title":"newer mutation"}).to_string();
            race_queue.enqueue(EntityType::Task, "raced", SyncOperation::Upsert, Some(&replacement)).unwrap();
            race_queue.enqueue_for_team(EntityType::Task, "raced", SyncOperation::Upsert, Some(&replacement), "team-1").unwrap();
            let mut rows = vec![
                    serde_json::json!({"id":"different","outcome":"updated"}),
                    serde_json::json!({"id":"duplicate","outcome":"inserted"}),
                    serde_json::json!({"id":"lww","outcome":"skipped_lww"}),
                    serde_json::json!({"id":"transformed","outcome":"inserted"}),
                    serde_json::json!({"id":"raced","outcome":"inserted"})
                ];
            let has_legacy = body["tasks"].as_array().unwrap().iter().any(|row| row["id"] == "legacy");
            if has_legacy {
                rows.push(serde_json::json!({"id":"legacy","outcome":"inserted"}));
            }
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "canonical_id":"p", "synced":{"tasks":{"inserted":3 + usize::from(has_legacy),"updated":1,"skipped":1}},
                "rows":rows
            }))
        }).mount(&server).await;
    let syncer = CloudSyncer::new_for_project(
        queue.clone(),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".into()),
            team_id: explicit_team.then(|| "team-1".into()),
            team_auto_promote: Some(true),
            team_only,
            ..Default::default()
        },
        CloudSyncerConfig::default(),
        "p".into(),
        temp.path(),
    );
    let result = syncer.push_team("team-1").unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let personal = queue.personal_delivery_snapshots().unwrap();
    assert_eq!(
        personal
            .iter()
            .map(|row| row.entity_id.as_str())
            .collect::<Vec<_>>(),
        if explicit_team { vec![
            "absent",
            "different",
            "lww",
            "transformed",
            "raced",
            "aggregate"
        ] } else { vec!["legacy", "absent", "different", "duplicate", "lww", "transformed", "raced", "aggregate"] }
    );
    let remaining_team = queue.pending_for_team("team-1", 20, 5).unwrap();
    assert_eq!(
        remaining_team.len(),
        1,
        "HTTP acknowledgment cannot consume a newer queued team mutation"
    );
    assert_eq!(remaining_team[0].entity_id, "raced");
    assert_eq!(
        queue
            .list_metadata()
            .unwrap()
            .iter()
            .filter(|(key, _)| key.starts_with("team_delivery_ack:")).count(),
        usize::from(!explicit_team),
        "only an explicit team link consumes delivery receipts"
    );
    }
}

/// cas-abad: Cloud answers a personal pull for a team-owned project with an
/// empty envelope flagged `team_owned_project`. That is not an inventory: a
/// full `cas cloud pull` healed every local edge (and its endpoint tasks)
/// against it and staged them all for personal push (rocketship-template,
/// 2026-10-19: 412 task + 919 dependency rows from one pull).
#[tokio::test]
async fn personal_pull_of_a_team_owned_project_stages_nothing_cas_abad() {
    use crate::store::{
        open_commit_link_store, open_event_store, open_file_change_store, open_prompt_store,
        open_rule_store_local, open_skill_store_local, open_spec_store, open_store_local,
        open_task_store_local,
    };
    use crate::types::{Dependency, DependencyType};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(super::pull::PULL_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": [], "tasks": [], "rules": [], "skills": [], "task_dependencies": [],
            "team_owned_project": {"team_id": "team-cas-abad"},
            "pulled_at": "2026-10-19T14:40:52Z",
        })))
        .mount(&server)
        .await;
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(temp.path().join("config.toml"), "[project]\ncanonical_id = \"p\"\n").unwrap();
    let task_store = open_task_store_local(temp.path()).unwrap();
    for id in ["cas-abad-from", "cas-abad-to"] {
        let mut task = Task::new(id.to_string(), id.to_string());
        task.origin_project = Some("p".into());
        task_store.add(&task).unwrap();
    }
    task_store
        .add_dependency(&Dependency::new("cas-abad-from".into(), "cas-abad-to".into(), DependencyType::Blocks))
        .unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    let syncer = CloudSyncer::new_for_project(
        queue.clone(),
        crate::cloud::CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".into()),
            ..Default::default()
        },
        CloudSyncerConfig::default(),
        "p".into(),
        temp.path(),
    );
    let result = syncer
        .pull(
            open_store_local(temp.path()).unwrap().as_ref(),
            task_store.as_ref(),
            open_rule_store_local(temp.path()).unwrap().as_ref(),
            open_skill_store_local(temp.path()).unwrap().as_ref(),
            open_spec_store(temp.path()).unwrap().as_ref(),
            open_event_store(temp.path()).unwrap().as_ref(),
            open_prompt_store(temp.path()).unwrap().as_ref(),
            open_file_change_store(temp.path()).unwrap().as_ref(),
            open_commit_link_store(temp.path()).unwrap().as_ref(),
        )
        .unwrap();
    assert_eq!(result.healed_task_dependencies_to_cloud, 0);
    assert!(
        queue.list_all(10).unwrap().is_empty(),
        "an empty team-owned envelope is not an inventory to heal against"
    );
    assert_eq!(task_store.list_dependencies(None).unwrap().len(), 1, "local edges are untouched");
}
