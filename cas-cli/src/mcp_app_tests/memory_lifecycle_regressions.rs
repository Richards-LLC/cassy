//! MCP tests from `crates/cas-mcp-server/src/tools/service/memory_lifecycle_tests.rs` that need the `cas` application.
//!
//! Real-store regressions for cas-1a2a: a committed archive must not fail its
//! post-write read, and archived IDs remain addressable by memory operations.

use std::sync::Arc;

use rmcp::handler::server::wrapper::Parameters;
use serde_json::{Value, json};

use crate::mcp::CasService;
use crate::mcp::CasCore;
use crate::store::{SqliteStore, Store};
use crate::types::{Entry, MemoryTier};
pub(super) use crate::mcp::test_fixtures::memory_lifecycle_regressions::*;

#[tokio::test]
async fn cas_e29c_unknown_birth_is_labelled_and_sorts_after_known_dates() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_dir, service, store, _queue) = service(false);
    let unknown: Entry = serde_json::from_value(json!({
        "id": "unknown-fold0123456789ab", "content": "undated memory"
    }))
    .unwrap();
    let mut known = Entry::new("known-date".into(), "dated memory".into());
    known.created = "2026-10-01T00:00:00Z".parse().unwrap();
    store.add(&unknown).unwrap();
    store.add(&known).unwrap();
    for sort in ["created", "updated"] {
        for order in ["asc", "desc"] {
            let listed = memory(
                &service,
                json!({"action":"list", "sort":sort, "sort_order":order}),
            )
            .await;
            assert!(!listed.contains("0001-01-01"), "{listed}");

            assert!(
                listed.find("[known-date]").unwrap() < listed.find("[unknown-fold").unwrap(),
                "{listed}"
            );
        }
    }
    let shown = memory(&service, json!({"action":"get", "id":unknown.id})).await;

    assert!(!shown.contains("0001-01-01"), "{shown}");
}

#[tokio::test]
async fn search_and_context_budget_default_text_and_allow_expansion() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (dir, service, _, _) = service(false);
    env.set("CAS_ROOT", dir.path());
    let tasks = service.inner.open_task_store().unwrap();
    for index in 0..15 {
        let mut task = cas_types::Task::new(
            format!("cas-eb51-{index}"),
            format!("Findable quasar {index} {}", "Detailed evidence ".repeat(80)),
        );
        if index < 5 {
            task.status = cas_types::TaskStatus::InProgress;
        }
        tasks.add(&task).unwrap();
    }
    let service = &service;
    let read = |request: Value| async move {
        let result = service.search(Parameters(serde_json::from_value(request).unwrap()))
            .await.unwrap();
        assert_eq!(result.is_error, Some(false));
        result.content[0].as_text().unwrap().text.clone()
    };
    for mut request in [
        json!({"action":"search", "query":"quasar", "doc_type":"task"}),
        json!({"action":"context", "limit":10}),
    ] {
        let compact = read(request.clone()).await;
        assert!(compact.chars().count() <= 1_000, "{}", compact.chars().count());
        assert!(compact.contains("max_tokens="), "{compact}");
        assert!(compact.find("cas-eb51-").unwrap() < compact.find("Findable quasar").unwrap());
        request["max_tokens"] = json!(10_000);
        let expanded = read(request).await;
        assert!(expanded.chars().count() > 1_000);
        assert!(!expanded.contains("Repeat this request with max_tokens="));
    }
}

#[tokio::test]
async fn superseding_a_memory_expires_it_and_removes_it_from_session_start() {
    use cas_core::hooks::{
        config::DefaultHooksConfig,
        context::{ContextStores, build_context_with_stores},
        types::HookInput,
    };
    for markdown in [false, true] {
        let (_dir, service, store, _queue) = service(markdown);
        let mut old = Entry::new(
            "stale-freeze".into(),
            "A superseded stakeholder gate".into(),
        );
        old.memory_tier = MemoryTier::InContext;
        store.add(&old).unwrap();
        let render = || {
            let stores = ContextStores {
                project_store: Some(store.as_ref()),
                ..ContextStores::empty()
            };
            build_context_with_stores(
                &HookInput::default(),
                &stores,
                &DefaultHooksConfig::new(),
                10,
                None,
                "mcp__cs__",
            )
            .unwrap()
            .0
        };
        assert!(render().contains("stale-freeze"));
        memory(&service, json!({"action": "update", "id": old.id, "tags": "superseded,superseded-by:current-policy"})).await;
        let stored = store.get(&old.id).unwrap();
        assert!(
            stored
                .valid_until
                .is_some_and(|until| until <= chrono::Utc::now()),
            "supersession must persist expiry"
        );
        assert!(!render().contains("stale-freeze"));
        assert_eq!(stored.content, old.content, "history stays available by ID");
    }
    versioned_supersession_through_mcp().await;
}

async fn versioned_supersession_through_mcp() {
    use std::sync::Mutex;

    use cas_store::{MemoryIdentity, MemoryRevision};
    use rmcp::{ServiceExt, model::CallToolRequestParams};
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    const PROJECT: &str = "memory-lifecycle";
    const TEAM: &str = "decision-team";
    const OWNER: &str = "author-u1";
    const ID: &str = "release-freeze";
    const SOURCE: &str = "review-receipt";
    const TOKEN: &str = "fixture-memory-token";
    const BEFORE: &str = "2027-01-01T00:00:00Z";
    const CHANGE: &str = "2027-02-01T00:00:00Z";
    const END: &str = "2027-03-01T00:00:00Z";
    const RECORDED: &str = "2026-12-13T00:00:00Z";

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.remove(crate::mcp::QA_SANDBOX_ENV);
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    env.set("CAS_ROOT", &root);
    crate::cloud::set_canonical_id_in_config_toml(&root, PROJECT).unwrap();
    let cloud = MockServer::start().await;
    crate::cloud::CloudConfig {
        token: Some(TOKEN.into()),
        endpoint: cloud.uri(),
        ..Default::default()
    }
    .save_to_cas_dir(&root)
    .unwrap();
    let auth = format!("Bearer {TOKEN}");
    Mock::given(method("GET"))
        .and(path("/api/me"))
        .and(header("Authorization", auth.as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"user_id":OWNER})))
        .mount(&cloud)
        .await;

    let events = Arc::new(Mutex::new(vec![json!({
        "id": SOURCE, "author_id": OWNER, "revision": "1", "recorded_at": RECORDED,
        "valid_from": BEFORE, "data": {"content": "A permitted review receipt"}
    })]));
    let cloud_events = Arc::clone(&events);
    Mock::given(method("POST"))
        .and(path("/api/sync/memory"))
        .and(header("Authorization", auth.as_str()))
        .respond_with(move |request: &Request| {
            let req: Value = serde_json::from_slice(&request.body).unwrap();
            assert_eq!(req["memory_versions"], 1);
            assert_eq!(req["project_canonical_id"], PROJECT);
            let mut events = cloud_events.lock().unwrap();
            let (status, mut reply) = match req["op"].as_str().unwrap() {
                "negotiate" => (200, json!({"protected": req["team_id"] == TEAM})),
                "pull" => {
                    assert_eq!(req["team_id"], TEAM);
                    let cursor = req["cursor"].as_str().map(|cursor| cursor.parse().unwrap()).unwrap_or(0);
                    (200, json!({
                        "entry_versions": &events[cursor..], "next_cursor": events.len().to_string(), "has_more": false,
                    }))
                }
                "replace" => {
                    assert_eq!(req["team_id"], TEAM);
                    assert_eq!(req["id"], ID);
                    let current = events.iter().rev().find(|event| event["id"] == ID)
                        .map_or("0", |event| event["revision"].as_str().unwrap());
                    if req["revision"] != current {
                        (409, json!({"error": "revision_conflict", "current_revision": current}))
                    } else {
                        let revision = (current.parse::<u32>().unwrap() + 1).to_string();
                        events.push(json!({
                            "id": ID, "author_id": OWNER, "revision": revision,
                            "supersedes_revision": req["revision"], "recorded_at": RECORDED,
                            "valid_from": req["valid_from"], "valid_until": req["valid_until"],
                            "change_reason": req["change_reason"], "source_ids": req["source_ids"],
                            "data": req["data"]
                        }));
                        (200, json!({"id": ID, "revision": revision, "client_mutation_id": req["client_mutation_id"]}))
                    }
                }
                op => panic!("unexpected memory operation {op}"),
            };
            reply["memory_versions"] = json!(1);
            ResponseTemplate::new(status).set_body_json(reply)
        })
        .mount(&cloud)
        .await;

    let store = SqliteStore::open(&root).unwrap();
    let mut legacy = Entry::new(ID.into(), "An unversioned release freeze".into());
    legacy.title = Some("SQLite release freeze".into());
    legacy.tags = vec!["sqlite".into(), "release".into(), "freeze".into()];
    store.add(&legacy).unwrap();
    let core = CasCore::with_daemon(root, None, None);
    core.open_search_index()
        .unwrap()
        .index_entry(&legacy)
        .unwrap();
    let foreign = MemoryIdentity {
        owner_id: OWNER.into(),
        project_canonical_id: PROJECT.into(),
        team_id: Some("foreign-team".into()),
        entry_id: ID.into(),
    };
    store
        .accept_memory_revision(
            &foreign,
            &MemoryRevision {
                revision: "1".into(),
                supersedes_revision: None,
                author_id: OWNER.into(),
                recorded_at: RECORDED.parse().unwrap(),
                valid_from: BEFORE.parse().unwrap(),
                valid_until: None,
                change_reason: None,
                source_ids: Vec::new(),
                data: json!({"content": "Foreign decision"})
                    .as_object()
                    .unwrap()
                    .clone(),
            },
        )
        .unwrap();

    let service = CasService::new(
        core,
        #[cfg(feature = "mcp-proxy")]
        None,
    );
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let server = tokio::spawn(async move {
        service
            .serve(server_io)
            .await
            .unwrap()
            .waiting()
            .await
            .unwrap();
    });
    let client = ().serve(client_io).await.unwrap();
    let call = |request: Value| {
        client.call_tool(
            CallToolRequestParams::new("memory")
                .with_arguments(request.as_object().unwrap().clone()),
        )
    };
    let replace = |expected: &str, mutation: &str, content: &str, valid_from: &str| {
        json!({"action": "replace", "id": ID, "team_id": TEAM, "expected_revision": expected,
            "client_mutation_id": mutation, "content": content, "valid_from": valid_from})
    };
    let history = |limit| json!({"action": "history", "id": ID, "team_id": TEAM, "limit": limit});
    let as_of =
        |instant: &str| json!({"action": "as_of", "id": ID, "team_id": TEAM, "as_of": instant});

    let mut create = replace("0", "intent-1", "Freeze releases", BEFORE);
    create["source_ids"] = json!([SOURCE]);
    let created = call(create).await.unwrap().structured_content.unwrap();
    assert_eq!(created["revision"], "1");
    let mut replacement = replace("1", "intent-2", "Resume releases", CHANGE);
    replacement["valid_until"] = json!(END);
    replacement["change_reason"] = json!("Review approved");
    let replaced = call(replacement).await.unwrap().structured_content.unwrap();
    assert_eq!(replaced["revision"], "2");
    let conflict = call(replace("1", "intent-3", "Stale overwrite", CHANGE))
        .await
        .unwrap();
    assert_eq!(conflict.is_error, Some(true));
    let conflict = conflict.structured_content.unwrap();
    assert_eq!(conflict["error"], "revision_conflict");
    assert_eq!(conflict["current_revision"], "2");

    let legacy_content = "SQLite release freeze remains until WAL checkpointing proof verifies read and write progress on mounted storage.";
    let update = call(json!({"action": "update", "id": ID, "content": legacy_content}))
        .await
        .unwrap();
    assert_eq!(update.is_error, Some(false));
    let autofix = call(json!({"action":"remember", "mode":"autofix", "title":legacy.title,
        "content":format!("{legacy_content} The checkpoint is pending."), "tags": "sqlite,release,freeze"}))
        .await.unwrap().structured_content.unwrap();
    assert_eq!(autofix["status"], "merged");
    assert_eq!(autofix["slug"], ID);
    let read_legacy = call(json!({"action":"get", "id":ID})).await.unwrap();
    assert_eq!(read_legacy.is_error, Some(false));
    assert!(
        store
            .get(ID)
            .unwrap()
            .content
            .ends_with("The checkpoint is pending.")
    );
    assert!(store.get(ID).unwrap().last_accessed.is_some());

    let read = |request| async {
        let result = call(request).await.unwrap();
        assert_eq!(result.is_error, Some(false));
        result.structured_content.unwrap()
    };
    let bounded = read(history(1)).await;
    assert_eq!(bounded["revisions"].as_array().unwrap().len(), 1);
    assert_eq!(bounded["revisions"][0]["revision"], "2");
    let revisions = read(history(1000)).await;
    assert_eq!(revisions["revisions"].as_array().unwrap().len(), 2);
    assert_eq!(revisions["revisions"][1]["source_ids"], json!([SOURCE]));
    assert_eq!(revisions["revisions"][0]["recorded_at"], RECORDED);
    assert_eq!(
        revisions["revisions"][0]["change_reason"],
        "Review approved"
    );
    assert_eq!(revisions["revisions"][0]["supersedes_revision"], "1");
    assert_eq!(revisions["revisions"][0]["source_status"], "unknown");

    for (instant, number, text, end) in [
        ("2027-01-31T23:59:59Z", "1", "Freeze releases", CHANGE),
        (CHANGE, "2", "Resume releases", END),
    ] {
        let answer = read(as_of(instant)).await;
        assert_eq!(answer["revision"]["revision"], number);
        assert_eq!(answer["revision"]["content"], text);
        assert_eq!(answer["revision"]["effective_until"], end);
    }
    assert!(read(as_of(END)).await["revision"].is_null());
    let legacy_scope = call(json!({"action":"history", "id":ID}))
        .await
        .unwrap_err();
    assert!(legacy_scope.to_string().contains("scope is not protected"));

    events
        .lock()
        .unwrap()
        .push(json!({"id":SOURCE, "author_id":OWNER, "revision":"2", "deleted":true}));
    let pruned = read(history(10)).await;
    assert_eq!(pruned["revisions"][1]["source_ids"], json!([]));
    assert_eq!(pruned["revisions"][1]["source_status"], "unknown");
    events
        .lock()
        .unwrap()
        .push(json!({"id":ID, "author_id":OWNER, "revision":"3", "deleted":true}));
    assert_eq!(read(history(10)).await["revisions"], json!([]));
    assert!(read(as_of(BEFORE)).await["revision"].is_null());

    client.cancel().await.unwrap();
    server.await.unwrap();
}
