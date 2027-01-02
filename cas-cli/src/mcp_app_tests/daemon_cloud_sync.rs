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

/// GH #3000: `cas serve` opens its stores and syncer once, so a switch to
/// `cloud.team_only` in another process left it queueing and pushing as before.
#[tokio::test]
async fn a_live_server_follows_a_switch_to_team_only_gh_3000() {
    use crate::mcp::tools::core::memory::secret_refusal_fixtures::remember;
    use crate::mcp::tools::types::{IdRequest, RememberRequest};
    use crate::cloud::{EntityType, SyncOperation, SyncQueue};
    use crate::types::Task;
    use rmcp::handler::server::wrapper::Parameters;

    const TEAM: &str = "550e8400-e29b-41d4-a716-446655440000";
    const TEAM_B: &str = "650e8400-e29b-41d4-a716-446655440000";
    const PROJECT: &str = "live-switch";
    let env = TestEnvGuard::temp_home();
    let server = MockServer::start().await;
    let pushed: Arc<std::sync::Mutex<Vec<(String, String, String, String)>>> = Arc::default();
    let log = pushed.clone();
    Mock::given(method("POST"))
        .respond_with(move |request: &wiremock::Request| {
            let route = request.url.path().to_string();
            if !route.ends_with("/sync/push") {
                return ResponseTemplate::new(404);
            }
            let body = cas_cloud::syncer::task_fixtures::decode_push_body(request);
            let mut synced = serde_json::Map::new();
            for kind in ["entries", "tasks", "rules", "skills"] {
                let Some(rows) = body[kind].as_array().filter(|rows| !rows.is_empty()) else { continue };
                let ids: std::collections::HashSet<_> = rows.iter().map(|row| row["id"].as_str()).collect();
                if ids.len() != rows.len() {
                    return ResponseTemplate::new(500);
                }
                for row in rows {
                    let text = |value: &serde_json::Value| value.as_str().unwrap_or_default().to_string();
                    let shown = text(&row[if kind == "rules" { "content" } else { "title" }]);
                    log.lock().unwrap().push((route.clone(), text(&body["project_canonical_id"]), text(&row["id"]), shown));
                }
                synced.insert(kind.into(), rows.len().into());
            }
            ResponseTemplate::new(200).set_body_json(serde_json::json!({ "synced": synced }))
        })
        .mount(&server)
        .await;
    let log = pushed.clone();
    Mock::given(method("DELETE"))
        .respond_with(move |request: &wiremock::Request| {
            log.lock().unwrap().push((request.url.path().into(), "DELETE".into(), String::new(), String::new()));
            ResponseTemplate::new(200)
        })
        .mount(&server)
        .await;
    let origin_project = Some(PROJECT.to_string());
    let task = Task { origin_project: origin_project.clone(), ..Task::new("cas-pulled".into(), "from cloud".into()) };
    let rule = crate::types::Rule { origin_project, ..crate::types::Rule::new("rule-pulled".into(), "r".into()) };
    // Team B made its own, older rules under ids that are in use here.
    let team_b_rules = ["rule-after", "rule-clash"].map(|id| {
        let mut row = serde_json::to_value(crate::types::Rule { id: id.into(), content: "team B's own".into(), ..rule.clone() }).unwrap();
        row["created"] = "2026-01-01T00:00:00Z".into();
        row["updated_at"] = "2026-01-01T00:00:00Z".into();
        row
    });
    Mock::given(method("GET"))
        .respond_with(move |request: &wiremock::Request| {
            let team_a = request.url.path() == format!("/api/teams/{TEAM}/sync/pull");
            let team_b = request.url.path() == format!("/api/teams/{TEAM_B}/sync/pull");
            let rows = |row: serde_json::Value| if team_a { vec![row] } else { Vec::new() };
            let rules = if team_b { team_b_rules.to_vec() } else { rows(serde_json::to_value(&rule).unwrap()) };
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "entries": [], "tasks": rows(serde_json::to_value(&task).unwrap()),
                "rules": rules, "skills": [], "task_dependencies": [],
                "events": [], "next_cursor": null, "pulled_at": "2027-01-02T12:00:00Z",
            }))
        })
        .mount(&server)
        .await;
    let login = CloudConfig {
        endpoint: server.uri(),
        token: Some("synthetic-test-token".into()),
        ..Default::default()
    };
    let project = |name: &str| {
        let root = init_cas_dir(&env.home().join(name)).unwrap();
        crate::cloud::set_canonical_id_in_config_toml(&root, name).unwrap();
        login.save_to_cas_dir(&root).unwrap();
        root
    };
    let (root, other_root) = (project(PROJECT), project("unrelated"));
    let daemon = Arc::new(EmbeddedDaemon::new(EmbeddedDaemonConfig {
        cas_root: root.clone(),
        index_code: false,
        ..Default::default()
    }));
    let live = crate::mcp::CasCore::with_daemon(root.clone(), None, Some(daemon.clone()));
    let other = crate::mcp::CasCore::with_daemon(other_root.clone(), None, None);
    let save = |core: &crate::mcp::CasCore, id: &str| {
        core.open_task_store().unwrap().add(&Task::new(id.into(), "saved".into())).unwrap();
    };
    let queue = SyncQueue::open(&root).unwrap();
    // (id, queued for the team) for every row waiting in `queue`.
    let waiting = |queue: &SyncQueue| {
        let mut rows: Vec<_> = queue.list_all(100).unwrap().into_iter()
            .map(|row| (row.entity_id, row.team_id.as_deref() == Some(TEAM))).collect();
        rows.sort();
        rows
    };
    let row = |id: &str, team: bool| (id.to_string(), team);
    let sent = || {
        let mut rows = std::mem::take(&mut *pushed.lock().unwrap());
        rows.sort();
        rows
    };

    save(&live, "cas-before");
    save(&other, "cas-other-1");
    daemon.trigger_cloud_sync().await.unwrap();
    let personal = "/api/sync/push".to_string();
    assert_eq!(sent(), [(personal, PROJECT.into(), "cas-before".into(), "saved".into())]);

    // Team-only without a team: the write waits here and nothing is sent.
    let mut config = crate::config::Config::load(&root).unwrap();
    config.set("cloud.team_only", "true").unwrap();
    config.save(&root).unwrap();
    save(&live, "cas-no-team");
    assert!(daemon.trigger_cloud_sync().await.is_err());
    assert_eq!(waiting(&queue), [row("cas-no-team", false)]);
    assert_eq!(sent(), []);

    let mut linked = login.clone();
    linked.set_team(TEAM, "fixture-team");
    linked.save_to_cas_dir(&root).unwrap();
    live.open_task_store().unwrap().append_note("cas-before", "switched").unwrap();
    save(&live, "cas-after");
    live.open_store().unwrap().add(&crate::types::Entry::new("mem-after".into(), "m".into())).unwrap();
    live.open_rule_store().unwrap().add(&crate::types::Rule::new("rule-after".into(), "r".into())).unwrap();
    live.open_skill_store().unwrap().add(&crate::types::Skill::with_scope("skill-after".into(), "s".into(), crate::types::Scope::Project)).unwrap();
    save(&other, "cas-other-2");
    assert_eq!(waiting(&queue), [
        row("cas-after", true), row("cas-before", true), row("cas-no-team", false),
        row("mem-after", true), row("rule-after", true), row("skill-after", true),
    ]);
    let other_queue = SyncQueue::open(&other_root).unwrap();
    assert_eq!(waiting(&other_queue), [row("cas-other-1", false), row("cas-other-2", false)]);

    // Rows an older build queued without a project, or a record of their team:
    // one older than the routed row, and one newer whose routed row had used up
    // its retries. Each also has an older personal copy.
    for (id, queued_at, retries) in [("cas-after", "2026-01-01T00:00:00+00:00", 0), ("cas-before", "2099-01-01T00:00:00+00:00", 5)] {
        let mut legacy = serde_json::to_value(live.open_task_store().unwrap().get(id).unwrap()).unwrap();
        legacy["title"] = "legacy".into();
        queue.enqueue_for_team(EntityType::Task, id, SyncOperation::Upsert, Some(&legacy.to_string()), TEAM).unwrap();
        legacy["title"] = "stale".into();
        queue.enqueue(EntityType::Task, id, SyncOperation::Upsert, Some(&legacy.to_string())).unwrap();
        let db = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        db.execute("UPDATE sync_queue SET created_at = '2025-12-01T00:00:00+00:00' WHERE entity_id = ?1 AND team_id = ''", [id]).unwrap();
        db.execute("DELETE FROM sync_row_teams WHERE entity_id = ?1", [id]).unwrap();
        db.execute("UPDATE sync_queue SET retry_count = ?2 WHERE entity_id = ?1 AND project_id IS NOT NULL", rusqlite::params![id, retries]).unwrap();
        db.execute("UPDATE sync_queue SET created_at = ?2 WHERE entity_id = ?1 AND project_id IS NULL", [id, queued_at]).unwrap();
    }
    let result = daemon.trigger_cloud_sync().await.unwrap();
    assert_eq!(result.errors, Vec::<String>::new());
    let team = format!("/api/teams/{TEAM}/sync/push");
    let expected = [
        ("cas-after", "saved"), ("cas-before", "legacy"), ("cas-no-team", "saved"),
        ("mem-after", ""), ("rule-after", "r"), ("skill-after", ""),
    ].map(|(id, title)| (team.clone(), PROJECT.to_string(), id.to_string(), title.to_string()));
    assert_eq!(sent(), expected);
    assert!(queue.pending_for_team(TEAM, 100, i32::MAX).unwrap().is_empty());
    daemon.trigger_cloud_sync().await.unwrap();
    assert_eq!(sent(), [], "a second push sends no older personal copy");
    for id in ["cas-after", "cas-before"] {
        assert!(waiting(&queue).contains(&row(id, false)), "{id}: an unsent personal edit is kept");
    }

    let save_memory = async |title: &str, personal: bool| {
        let request = RememberRequest {
            personal: Some(personal),
            ..remember("synthetic learning", Some(title))
        };
        live.cas_remember(Parameters(request)).await.unwrap();
        let entries = live.open_store().unwrap().list().unwrap();
        entries.into_iter().find(|entry| entry.title.as_deref() == Some(title)).unwrap().id
    };
    let shared = save_memory("shared", false).await;
    save_memory("private under a team", true).await;
    let withdrawn = save_memory("made private before the push", false).await;
    let memories = live.open_store().unwrap();
    memories.update(&crate::types::Entry {
        share: Some(cas_types::ShareScope::Private), ..memories.get(&withdrawn).unwrap()
    }).unwrap();
    daemon.trigger_cloud_sync().await.unwrap();
    let to = |team: &str, rows: &[(&str, &str)]| {
        let route = format!("/api/teams/{team}/sync/push");
        let mut rows: Vec<_> = rows.iter()
            .map(|(id, title)| (route.clone(), PROJECT.to_string(), id.to_string(), title.to_string())).collect();
        rows.sort();
        rows
    };
    assert_eq!(sent(), to(TEAM, &[(&shared, "shared")]));

    let held = |text: &'static str| vec![
        ("cas-after", "saved"), ("cas-pulled", "from cloud"), ("mem-after", ""), ("rule-after", text),
        ("rule-pulled", text), ("skill-after", ""), (shared.as_str(), "shared"),
    ];
    let edit_held = async |text: &str| {
        for id in ["cas-after", "cas-pulled"] {
            live.open_task_store().unwrap().append_note(id, text).unwrap();
        }
        for id in ["mem-after", shared.as_str()] {
            live.cas_helpful(Parameters(IdRequest { id: id.into() })).await.unwrap();
        }
        let rules = live.open_rule_store().unwrap();
        for id in ["rule-after", "rule-pulled"] {
            rules.update(&crate::types::Rule { content: text.into(), ..rules.get(id).unwrap() }).unwrap();
        }
        let skills = live.open_skill_store().unwrap();
        skills.update(&crate::types::Skill {
            description: text.into(), scope: crate::types::Scope::Project, ..skills.get("skill-after").unwrap()
        }).unwrap();
    };
    let link = |team: Option<&str>| {
        let mut config = linked.clone();
        config.clear_team();
        if let Some(team) = team {
            config.set_team(team, "fixture-team");
        }
        config.save_to_cas_dir(&root).unwrap();
    };

    // Team A is lost and comes back: its rows get the edit, and no delete.
    link(None);
    edit_held("edited without a team").await;
    save_memory("private without a team", true).await;
    assert!(daemon.trigger_cloud_sync().await.is_err());
    assert_eq!(sent(), []);
    link(Some(TEAM));
    daemon.trigger_cloud_sync().await.unwrap();
    assert_eq!(sent(), to(TEAM, &held("edited without a team")));

    // Rows from before this build recorded teams: a teammate's task, which
    // names team A, and a rule that names none.
    let origin_project = Some(PROJECT.to_string());
    let plain_rule = |id: &str| crate::types::Rule {
        origin_project: origin_project.clone(), ..crate::types::Rule::new(id.into(), "before".into())
    };
    crate::store::open_task_store_local(&root).unwrap().add(&Task {
        team_id: Some(TEAM.into()), origin_project: origin_project.clone(),
        ..Task::new("cas-teammate".into(), "teammate".into())
    }).unwrap();
    crate::store::open_rule_store_local(&root).unwrap().add(&plain_rule("rule-old")).unwrap();
    rusqlite::Connection::open(root.join("cas.db")).unwrap()
        .execute("DELETE FROM sync_row_teams WHERE entity_type = 'store'", []).unwrap();
    queue.init().unwrap();
    crate::store::open_rule_store_local(&root).unwrap().add(&plain_rule("rule-clash")).unwrap();
    let edit_rule = |id: &str, text: &str| {
        let rules = live.open_rule_store().unwrap();
        rules.update(&crate::types::Rule { content: text.into(), ..rules.get(id).unwrap() }).unwrap();
    };

    // Team B never gets team A's rows, whenever they are edited.
    link(None);
    edit_held("edited before team B").await;
    link(Some(TEAM_B));
    edit_held("edited under team B").await;
    live.open_task_store().unwrap().append_note("cas-teammate", "first edited under team B").unwrap();
    edit_rule("rule-old", "first edited under team B");
    save(&live, "cas-b");
    let for_team_a = || serde_json::to_value(queue.pending_for_team(TEAM, 100, i32::MAX).unwrap()).unwrap();
    let before = for_team_a();
    daemon.trigger_cloud_sync().await.unwrap();
    daemon.trigger_cloud_sync().await.unwrap();
    assert_eq!(sent(), to(TEAM_B, &[("cas-b", "saved")]));
    assert_eq!(for_team_a(), before, "a sync with team B leaves what team A is owed");
    let rules = live.open_rule_store().unwrap();
    assert_eq!(rules.get("rule-after").unwrap().content, "edited under team B");

    // Nobody owns this rule and team B has another under its id: it is held.
    assert_eq!(rules.get("rule-clash").unwrap().content, "before");
    edit_rule("rule-clash", "edited after the clash");
    daemon.trigger_cloud_sync().await.unwrap();
    assert_eq!(sent(), []);
    let conflicts = rusqlite::Connection::open(root.join("cas.db")).unwrap().query_row(
        "SELECT COUNT(*) FROM sync_conflicts WHERE entity_id = 'rule-clash' AND strategy = 'team_ownership_held'
         AND discarded_row_json LIKE '%edited after the clash%'", [], |row| row.get::<_, i64>(0),
    ).unwrap();
    assert_eq!(conflicts, 1);

    link(Some(TEAM));
    daemon.trigger_cloud_sync().await.unwrap();
    daemon.trigger_cloud_sync().await.unwrap();
    let mut owed = held("edited under team B");
    owed.extend([("cas-teammate", "teammate"), ("rule-old", "first edited under team B")]);
    assert_eq!(sent(), to(TEAM, &owed));
}
