//! MCP tests from `crates/cas-mcp-server/src/daemon_tests/tests.rs` that need the `cas` application.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::cloud::CloudConfig;
use crate::mcp::daemon::{EmbeddedDaemon, EmbeddedDaemonConfig};
use crate::store::init_cas_dir;
use crate::test_env_guard::TestEnvGuard;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// The actual daemon must keep pulling while its index worker is held, and
/// quality-event HTTP must not own the entity-sync lease.
#[tokio::test]
async fn cloud_pull_ticks_while_indexing_is_held_cas_154b() {
    use std::sync::atomic::AtomicUsize;
    let env = TestEnvGuard::temp_home();
    let root = init_cas_dir(&env.home().join("project")).unwrap();
    crate::cloud::set_canonical_id_in_config_toml(&root, "pull-schedule").unwrap();
    let server = MockServer::start().await;
    let team = "550e8400-e29b-41d4-a716-446655440000";
    let mut cloud = CloudConfig::default();
    cloud.endpoint = server.uri();
    cloud.token = Some("synthetic-schedule-token".into());
    cloud.set_team(team, "fixture-team");
    cloud.save_to_cas_dir(&root).unwrap();
    let pulls = Arc::new(AtomicUsize::new(0));
    let pulled_again = Arc::new(tokio::sync::Notify::new());
    let count = pulls.clone();
    let again = pulled_again.clone();
    Mock::given(method("GET")).and(path(format!("/api/teams/{team}/sync/pull")))
        .respond_with(move |_: &wiremock::Request| {
            if count.fetch_add(1, Ordering::SeqCst) == 1 { again.notify_one(); }
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "entries": [], "tasks": [], "rules": [], "skills": [],
                "task_dependencies": [], "pulled_at": "2026-11-12T00:00:00Z",
            }))
        }).mount(&server).await;
    let quality_seen = Arc::new(tokio::sync::Notify::new());
    let quality_released_entity = Arc::new(AtomicBool::new(false));
    let seen = quality_seen.clone();
    let released = quality_released_entity.clone();
    let lease_root = root.clone();
    Mock::given(method("GET")).and(path(format!("/api/teams/{team}/quality-events")))
        .respond_with(move |_: &wiremock::Request| {
            released.store(crate::cloud::sync_lease::SyncLease::try_acquire(&lease_root).unwrap().is_some(), Ordering::SeqCst);
            seen.notify_one();
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"events": [], "next_cursor": null}))
        }).mount(&server).await;
    let daemon = Arc::new(EmbeddedDaemon::new(EmbeddedDaemonConfig {
        cas_root: root, index_code: true, min_idle_secs: 0, code_index_interval_secs: 1000,
        cloud_sync_interval_secs: 2000, maintenance_interval_secs: 10000,
        index_history: false, index_history_docs: false, embed_drain: false,
        ..Default::default()
    }));
    let watcher = daemon.code_watcher.as_ref().unwrap().clone();
    let (locked, acquired) = std::sync::mpsc::channel();
    let (release, held) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let _guard = watcher.lock().unwrap();
        locked.send(()).unwrap();
        let _ = held.recv();
    });
    acquired.recv().unwrap();
    let worker = daemon.clone();
    let run = tokio::spawn(async move { worker.run().await });
    tokio::time::timeout(Duration::from_secs(10), quality_seen.notified()).await.unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(1000)).await;
    daemon.code_index_started.notified().await;
    tokio::time::advance(Duration::from_secs(1000)).await;
    tokio::time::resume();
    let periodic_pull = tokio::time::timeout(Duration::from_secs(5), pulled_again.notified()).await;
    daemon.shutdown();
    drop(release);
    holder.join().unwrap();
    tokio::time::timeout(Duration::from_secs(10), run).await.unwrap().unwrap().unwrap();
    assert!(periodic_pull.is_ok(), "an indexing job suppressed the next scheduled pull");
    assert!(quality_released_entity.load(Ordering::SeqCst), "quality events retained the entity-sync lease");
}

/// cas-2c75: a shutdown that lands while the entity-sync worker is mid-pull
/// lets that pull finish, so the final sync gets the store lease and runs
/// instead of finding it busy and reporting nothing pending.
#[tokio::test]
async fn shutdown_mid_sync_still_runs_the_final_sync_cas_2c75() {
    use std::sync::atomic::AtomicUsize;
    let env = TestEnvGuard::temp_home();
    let root = init_cas_dir(&env.home().join("project")).unwrap();
    crate::cloud::set_canonical_id_in_config_toml(&root, "shutdown-sync").unwrap();
    let server = MockServer::start().await;
    let team = "550e8400-e29b-41d4-a716-446655440000";
    let mut cloud = CloudConfig::default();
    cloud.endpoint = server.uri();
    cloud.token = Some("synthetic-shutdown-token".into());
    cloud.set_team(team, "fixture-team");
    cloud.save_to_cas_dir(&root).unwrap();
    // Pull 1 is the startup sync; pull 2 is the worker's, still in flight at
    // shutdown; pull 3 can only be the final sync.
    let pulls = Arc::new(AtomicUsize::new(0));
    let worker_pulling = Arc::new(tokio::sync::Notify::new());
    let (count, pulling) = (pulls.clone(), worker_pulling.clone());
    Mock::given(method("GET")).and(path(format!("/api/teams/{team}/sync/pull")))
        .respond_with(move |_: &wiremock::Request| {
            let body = ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "entries": [], "tasks": [], "rules": [], "skills": [],
                "task_dependencies": [], "pulled_at": "2026-11-21T00:00:00Z",
            }));
            if count.fetch_add(1, Ordering::SeqCst) == 1 {
                pulling.notify_one();
                return body.set_delay(Duration::from_secs(3));
            }
            body
        }).mount(&server).await;
    let daemon = Arc::new(EmbeddedDaemon::new(EmbeddedDaemonConfig {
        cas_root: root, index_code: false, min_idle_secs: 0, code_index_interval_secs: 1000,
        cloud_sync_interval_secs: 1, maintenance_interval_secs: 10000,
        index_history: false, index_history_docs: false, embed_drain: false,
        ..Default::default()
    }));
    let worker = daemon.clone();
    let run = tokio::spawn(async move { worker.run().await });
    tokio::time::timeout(Duration::from_secs(20), worker_pulling.notified()).await.unwrap();
    daemon.shutdown();
    tokio::time::timeout(Duration::from_secs(30), run).await.unwrap().unwrap().unwrap();
    assert_eq!(pulls.load(Ordering::SeqCst), 3, "the final sync found the store lease still held");
}

/// cas-625f: the startup sync recorded a completed sync and no error although
/// a pulled row was not saved.
#[tokio::test]
async fn startup_sync_records_a_row_that_was_not_saved_cas_625f() {
    let team = "550e8400-e29b-41d4-a716-446655440000";
    for team in [None, Some(team)] {
        let env = TestEnvGuard::temp_home();
        let root = init_cas_dir(&env.home().join("project")).unwrap();
        crate::cloud::set_canonical_id_in_config_toml(&root, "lost-row").unwrap();
        let server = MockServer::start().await;
        let mut cloud = CloudConfig::default();
        cloud.endpoint = server.uri();
        cloud.token = Some("synthetic-token".into());
        if let Some(team) = team {
            cloud.set_team(team, "fixture-team");
        }
        cloud.save_to_cas_dir(&root).unwrap();
        let mut row = serde_json::to_value(crate::types::Entry::new("mem-lost".into(), "cloud".into())).unwrap();
        row["project_id"] = serde_json::json!("lost-row");
        let route = team.map_or("/api/sync/pull".into(), |team| format!("/api/teams/{team}/sync/pull"));
        Mock::given(method("GET")).and(path(route))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "entries": [row], "pulled_at": "2026-12-01T01:00:00Z",
            }))).mount(&server).await;
        rusqlite::Connection::open(root.join("cas.db")).unwrap().execute_batch(
            "CREATE TRIGGER fault BEFORE INSERT ON entries BEGIN SELECT RAISE(ABORT, 'injected'); END;",
        ).unwrap();
        let daemon = Arc::new(EmbeddedDaemon::new(EmbeddedDaemonConfig {
            cas_root: root, index_code: false, min_idle_secs: 0, code_index_interval_secs: 1000,
            cloud_sync_interval_secs: 2000, maintenance_interval_secs: 10000,
            index_history: false, index_history_docs: false, embed_drain: false,
            ..Default::default()
        }));
        let worker = daemon.clone();
        let run = tokio::spawn(async move { worker.run().await });
        let status = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let status = daemon.status().await;
                if status.last_cloud_sync.is_some() { break status; }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }).await.unwrap();
        daemon.shutdown();
        tokio::time::timeout(Duration::from_secs(30), run).await.unwrap().unwrap().unwrap();
        assert!(status.last_error.is_some_and(|error| error.contains("mem-lost")), "team={team:?}");
    }
}
