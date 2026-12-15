use std::sync::Arc;

use crate::cloud::SyncQueue;
use crate::cloud::syncer::*;

/// GH #668: the deployed cloud returns per-row verdicts in a TOP-LEVEL `rows`
/// array (verified against /api/sync/push on 2026-09-03). A row the cloud kept
/// a newer version of leaves the queue and is reported as an acknowledgement,
/// not as a failure.
#[tokio::test]
async fn top_level_rows_ack_lww_skips_and_park_rejections_by_reason() {
    use crate::cloud::{CloudConfig, EntityType, SyncOperation, SyncQueue};
    use tempfile::tempdir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/sync/push"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": {"inserted": 1, "updated": 0, "skipped": 2},
            "rows": [
                {"entity_type": "entries", "id": "entry-written", "outcome": "inserted"},
                {"entity_type": "entries", "id": "entry-kept-newer", "outcome": "skipped_lww"},
                {
                    "entity_type": "entries",
                    "id": "entry-refused",
                    "outcome": "rejected",
                    "reason": "project_mismatch"
                }
            ],
            "canonical_id": "test-project"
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
    for id in ["entry-written", "entry-kept-newer", "entry-refused"] {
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

    assert_eq!(
        result.skipped_lww_acked, 1,
        "the LWW loss is an acknowledgement"
    );
    let remaining = queue.list_all(10).unwrap();
    assert_eq!(remaining.len(), 1, "only the refused row is retained");
    assert_eq!(remaining[0].entity_id, "entry-refused");
    assert_eq!(
        result
            .remaining_backlog
            .rejected_by_reason
            .get("project_mismatch")
            .copied(),
        Some(1),
        "the cloud's reason is persisted for reporting"
    );
    assert!(
        result.remaining_backlog.failed_errors[0].contains("cas cloud projects"),
        "the diagnostic carries the remediation for its reason: {:?}",
        result.remaining_backlog.failed_errors
    );
}


/// A cloud build that answers with aggregate counts only must behave exactly as
/// it did before per-row results existed.
#[tokio::test]
async fn responses_without_rows_keep_the_legacy_aggregate_behaviour() {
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
    for id in ["entry-one", "entry-two"] {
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

    assert!(result.errors.is_empty());
    assert_eq!(result.pushed_entries, 2);
    assert_eq!(
        result.skipped_lww_acked, 1,
        "an aggregate skip is still reported as a kept-newer row"
    );
    assert!(queue.list_all(10).unwrap().is_empty());
    assert!(result.remaining_backlog.rejected_by_reason.is_empty());
}

#[tokio::test]
async fn cas_fd42_team_push_names_origin_null_memory_park() {
    use crate::cloud::{CloudConfig, CloudSyncerConfig, EntityType, SyncOperation};
    use cas_store::{SqliteStore, Store};
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"fd42-project\"\n",
    )
    .unwrap();
    let store = SqliteStore::open(temp.path()).unwrap();
    store.init().unwrap();
    let entry = crate::types::Entry::new("fd42-legacy-memory".into(), "legacy local memory".into());
    store.add(&entry).unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    queue
        .enqueue_for_team(
            EntityType::Entry,
            &entry.id,
            SyncOperation::Upsert,
            Some(&serde_json::to_string(&entry).unwrap()),
            "fd42-team",
        )
        .unwrap();
    let syncer = CloudSyncer::new_for_project(
        queue.clone(),
        CloudConfig {
            token: Some("test-token".into()),
            ..Default::default()
        },
        CloudSyncerConfig::default(),
        "fd42-project".into(),
        temp.path(),
    );
    syncer.push_team("fd42-team").unwrap();
    let row = queue.list_all(10).unwrap().pop().unwrap();
    assert_eq!(row.last_outcome.as_deref(), Some("parked"));
    assert_eq!(row.last_reason.as_deref(), Some("unattributed_origin"));
    assert_eq!(
        store.get(&entry.id).unwrap().origin_project,
        None,
        "the pushing project must never invent legacy provenance"
    );
    // The original three rows are already terminal, so no pending iteration
    // runs. Their old client-only diagnostic still gets a named safety park.
    queue.record_row_outcome(row.id, "", None).unwrap();
    queue
        .park_failed(row.id, "row has no attributable origin_project", 5)
        .unwrap();
    syncer.push_team("fd42-team").unwrap();
    assert_eq!(
        queue
            .intentional_park_counts(Some("fd42-team"), 5)
            .unwrap()
            .get("unattributed_origin"),
        Some(&1)
    );
    assert_eq!(queue.failed_count_for_team("fd42-team", 5).unwrap(), 0);
}
