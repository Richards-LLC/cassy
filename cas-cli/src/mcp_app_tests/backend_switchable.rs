//! MCP tests from `crates/cas-mcp-server/src/server/backend.rs` that need the `cas` application.
#![cfg(unix)]

use std::sync::Arc;
use std::sync::atomic::Ordering;

// `crate::mcp::server` is this crate's own test module, so name the server
// crate's backend directly.
use cas_mcp_server::server::backend::Switchable;
use serde_json::json;

#[tokio::test(start_paused = true)]
async fn background_tool_work_defers_backend_swap_cas_5fd5() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let backend = Switchable::standby(dir.path().join(".cas"));
    let service = backend.passive.clone();
    backend.active.set(service.clone()).ok().unwrap();
    let finish = Arc::new(tokio::sync::Notify::new());
    let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let work_finish = finish.clone();
    let work_finished = finished.clone();
    let arguments = json!({"action":"close", "id":"cas-background"});
    let response = service.call_with_deadline_and_grace("task", arguments.as_object(),
        std::time::Duration::from_secs(60), std::time::Duration::ZERO, async move {
            crate::mcp::tools::service::mutation_receipt::task_terminal_committed("cas-background");
            work_finish.notified().await;
            work_finished.store(true, Ordering::Release);
            Ok(rmcp::model::CallToolResult::success(Vec::new()))
        }).await.unwrap();
    assert_ne!(response.is_error, Some(true));
    assert!(!finished.load(Ordering::Acquire), "the response must precede background completion");
    // The front times out in another process. Its abandoned idle request
    // stays alive in this backend, including after the 45s switch budget.
    let idle_backend = backend.clone();
    let idle = tokio::spawn(async move { idle_backend.wait_idle().await });
    tokio::task::yield_now().await;
    tokio::time::advance(std::time::Duration::from_secs(46)).await;
    assert!(!idle.is_finished(), "background work still prevents retirement");
    let fresh = tokio::time::timeout(std::time::Duration::from_secs(1),
        service.call_with_deadline_and_grace("task", Some(&serde_json::Map::new()),
            std::time::Duration::from_secs(55), std::time::Duration::ZERO,
            async { Ok(rmcp::model::CallToolResult::success(Vec::new())) })).await
        .expect("an idle wait past the front timeout must not block a new tool before its budget starts")
        .unwrap();
    assert_ne!(fresh.is_error, Some(true));
    assert!(!idle.is_finished(), "the fresh call cannot release the unfinished background work");
    finish.notify_one();
    idle.await.expect("backend idle completes once background work finishes");
    assert!(finished.load(Ordering::Acquire));
}

#[tokio::test]
async fn standby_heartbeats_and_renews_crown_during_slow_sync_cas_1045() {
    use std::time::Duration;

    use crate::mcp::tools::service::agent_liveness::{
        WORKER_STALE_SECS, evaluate_supervision_liveness_with,
    };

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let root = crate::store::init_cas_dir(&env.home().join("project")).unwrap();
    // An absent project proxy config installs the managed user upstream.
    // Keep this fixture's only network traffic on its Cloud mock.
    #[cfg(feature = "mcp-proxy")]
    std::fs::write(root.join("proxy.toml"), "[servers]\n").unwrap();
    let id = "standby-supervisor-cas-1045";
    env.set("CAS_ROOT", &root);
    env.set("CAS_SESSION_ID", id);
    env.set("CAS_AGENT_NAME", id);
    env.set("CAS_AGENT_ROLE", "supervisor");
    crate::cloud::set_canonical_id_in_config_toml(&root, "standby-heartbeat").unwrap();

    let quality_started = Arc::new(tokio::sync::Notify::new());
    let release_quality = Arc::new(tokio::sync::Semaphore::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let team = "550e8400-e29b-41d4-a716-446655440000";
    let mut cloud = crate::cloud::CloudConfig {
        endpoint: format!("http://{}", listener.local_addr().unwrap()),
        token: Some("synthetic-standby-token".into()),
        ..Default::default()
    };
    cloud.set_team(team, "fixture-team");
    cloud.save_to_cas_dir(&root).unwrap();
    let app = axum::Router::new()
        .route(
            "/api/teams/{team}/sync/pull",
            axum::routing::get(|| async {
                axum::Json(json!({
                    "entries": [], "tasks": [], "rules": [], "skills": [],
                    "task_dependencies": [], "pulled_at": "2026-11-12T00:00:00Z",
                }))
            }),
        )
        .route("/api/teams/{team}/quality-events", {
            let started = quality_started.clone();
            let release = release_quality.clone();
            axum::routing::get(move || {
                let started = started.clone();
                let release = release.clone();
                async move {
                    started.notify_one();
                    let _ = release.acquire().await;
                    axum::Json(json!({"events": [], "next_cursor": null}))
                }
            })
        });
    let http = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let backend = Switchable::standby(root.clone());
    let agents = crate::store::open_agent_store(&root).unwrap();
    assert!(agents.get(id).is_err(), "standby cannot register a supervisor");
    let prepare = cas_mcp_server::server::runtime::prepare_service_with_credentials(
        root.clone(),
        #[cfg(feature = "mcp-proxy")]
        |_| panic!("the fixture has no machine proxy credentials"),
    );
    let daemon = backend.activate(prepare).await.unwrap().unwrap();
    let mut last_heartbeat = agents.get(id).unwrap().last_heartbeat;
    assert!(crate::cloud::crown::snapshot(&root).is_none());
    tokio::time::timeout(Duration::from_secs(10), quality_started.notified())
        .await
        .expect("startup quality sync did not reach the held Cloud request");

    // Advance the daemon timer while keeping startup sync held. No MCP
    // call refreshes the registered timestamp or the local crown record.
    for _ in 0..2 {
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(30)).await;
        tokio::time::resume();
        last_heartbeat = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let heartbeat = agents.get(id).unwrap().last_heartbeat;
                if heartbeat > last_heartbeat {
                    break heartbeat;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the activated supervisor heartbeat stalled during startup sync");
    }
    let crown = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(crown) = crate::cloud::crown::snapshot(&root) {
                break crown;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the activated supervisor crown stalled during startup sync");
    assert_eq!(crown.holder.agent_id, id);
    assert!(crown.holder.expires_at > crown.observed_at);
    let agent = agents.get(id).unwrap();
    assert!(evaluate_supervision_liveness_with(&agent, false, WORKER_STALE_SECS).is_live());

    daemon.shutdown();
    release_quality.close();
    tokio::time::timeout(Duration::from_secs(10), async {
        while daemon.status().await.running {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the retired backend daemon did not stop");
    http.abort();
}
