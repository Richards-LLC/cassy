//! Real-store regressions for cas-1a2a: a committed archive must not fail its
//! post-write read, and archived IDs remain addressable by memory operations.

use std::sync::Arc;

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::ErrorCode;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::CasService;
use crate::cloud::SyncQueue;
use crate::config::Config;
use crate::hybrid_search::DocType;
use crate::mcp::server::CasCore;
use crate::store::{MarkdownStore, SqliteStore, Store, SyncingEntryStore};
use crate::types::{BeliefType, Entry, MemoryTier};

fn service(markdown: bool) -> (TempDir, CasService, Arc<dyn Store>, Arc<SyncQueue>) {
    let dir = TempDir::new().unwrap();
    let inner: Arc<dyn Store> = if markdown {
        Arc::new(MarkdownStore::open(dir.path()).unwrap())
    } else {
        Arc::new(SqliteStore::open(dir.path()).unwrap())
    };
    inner.init().unwrap();
    let queue = Arc::new(SyncQueue::open(dir.path()).unwrap());
    queue.init().unwrap();
    let store: Arc<dyn Store> = Arc::new(SyncingEntryStore::new(inner, queue.clone()));
    let core = CasCore::with_daemon(dir.path().to_path_buf(), None, None);
    assert!(core.cached_store.set(store.clone()).is_ok());
    assert!(core.cached_config.set(Config::default()).is_ok());
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    (dir, service, store, queue)
}

async fn memory(service: &CasService, request: Value) -> String {
    let result = service
        .memory(Parameters(serde_json::from_value(request).unwrap()))
        .await
        .expect("memory action must succeed");
    assert_eq!(result.is_error, Some(false));
    result
        .content
        .iter()
        .filter_map(|content| content.as_text().map(|text| text.text.as_str()))
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn memory_update_persists_titles_through_dispatch_cas_13b1() {
    for markdown in [false, true] {
        let (_dir, service, store, _queue) = service(markdown);
        let mut entry = Entry::new("title-update".into(), "Original body".into());
        entry.title = Some("Original title".into());
        entry.tags = vec!["audit".into()];
        entry.importance = 0.75;
        entry.domain = Some("memory".into());
        entry.source_ids = vec!["source-observation".into()];
        entry.helpful_count = 3;
        store.add(&entry).unwrap();

        for (patch, fields) in [
            (json!({"title": "Historical policy"}), json!(["title"])),
            (
                json!({"title": "Corrected policy", "content": "Corrected body"}),
                json!(["title", "content"]),
            ),
            (json!({"content": "Content-only correction"}), json!(["content"])),
        ] {
            let mut expected = store.get(&entry.id).unwrap();
            if let Some(title) = patch["title"].as_str() {
                expected.title = Some(title.into());
            }
            if let Some(content) = patch["content"].as_str() {
                expected.content = content.into();
            }
            let mut request = json!({"action": "update", "id": entry.id});
            request.as_object_mut().unwrap().extend(patch.as_object().unwrap().clone());
            let result = service
                .memory(Parameters(serde_json::from_value(request).unwrap()))
                .await
                .unwrap();
            assert_eq!(result.is_error, Some(false));
            // Compare the entire persisted record: omitted fields and metadata
            // must survive the same public dispatch as the supplied edits.
            assert_eq!(
                serde_json::to_value(store.get(&entry.id).unwrap()).unwrap(),
                serde_json::to_value(expected).unwrap()
            );
            assert_eq!(
                result.structured_content,
                Some(json!({"id": entry.id, "changes": fields}))
            );
        }
    }
}

async fn archive_lifecycle(markdown: bool) {
    let (_dir, service, store, queue) = service(markdown);
    let entry = Entry::new("archive-lifecycle".into(), "Lifecycle fixture".into());
    store.add(&entry).unwrap();
    queue.clear().unwrap();
    let search = service.inner.open_search_index().unwrap();
    search.index_entry(&entry).unwrap();

    memory(&service, json!({"action": "get", "id": entry.id})).await;
    memory(&service, json!({"action": "archive", "id": entry.id})).await;
    assert!(store.get_archived(&entry.id).unwrap().archived);
    assert!(store.list().unwrap().is_empty());
    assert_eq!(search.count_documents(DocType::Entry).unwrap(), 0);
    let pending = queue.pending(10, 5).unwrap();
    assert_eq!(pending.len(), 1);
    let payload: Entry = serde_json::from_str(pending[0].payload.as_ref().unwrap()).unwrap();
    assert!(payload.archived);
    queue.clear().unwrap();

    // Simulate the stale index left by the old post-write failure. Retrying
    // archive must repair it while accurately reporting the existing state.
    search.index_entry(&entry).unwrap();
    assert_eq!(search.count_documents(DocType::Entry).unwrap(), 1);

    memory(&service, json!({"action": "archive", "id": entry.id})).await;
    assert!(queue.pending(10, 5).unwrap().is_empty());
    assert_eq!(search.count_documents(DocType::Entry).unwrap(), 0);
    memory(&service, json!({"action": "get", "id": entry.id})).await;
    assert!(
        store.get(&entry.id).is_err(),
        "get must not silently restore the entry"
    );

    memory(&service, json!({"action": "unarchive", "id": entry.id})).await;
    assert!(!store.get(&entry.id).unwrap().archived);
    assert_eq!(search.count_documents(DocType::Entry).unwrap(), 1);
    memory(&service, json!({"action": "unarchive", "id": entry.id})).await;
}

#[tokio::test]
async fn memory_archive_lifecycle_resolves_archived_ids_sqlite() {
    archive_lifecycle(false).await;
}

#[tokio::test]
async fn memory_archive_lifecycle_resolves_archived_ids_markdown() {
    archive_lifecycle(true).await;
}

#[tokio::test]
async fn memory_id_mutations_resolve_archived_entries_without_restoring_them() {
    let (_dir, service, store, queue) = service(false);
    let mut entry = Entry::new("archived-mutations".into(), "Archived fixture".into());
    entry.belief_type = BeliefType::Opinion;
    entry.confidence = 0.5;
    store.add(&entry).unwrap();
    store.archive(&entry.id).unwrap();

    memory(
        &service,
        json!({"action": "set_tier", "id": entry.id, "tier": "archive"}),
    )
    .await;
    assert_eq!(
        store.get_archived(&entry.id).unwrap().memory_tier,
        MemoryTier::Archive
    );
    queue.clear().unwrap();
    memory(&service, json!({"action": "get", "id": entry.id})).await;
    assert_eq!(
        store.get_archived(&entry.id).unwrap().memory_tier,
        MemoryTier::Archive
    );
    assert!(
        queue.pending(10, 5).unwrap().is_empty(),
        "get only updates local access metadata"
    );
    for action in [
        "helpful",
        "harmful",
        "mark_reviewed",
        "update",
        "opinion_reinforce",
        "opinion_weaken",
        "opinion_contradict",
    ] {
        memory(
            &service,
            json!({"action": action, "id": entry.id,
                               "content": "Edited archived fixture"}),
        )
        .await;
        assert!(store.get_archived(&entry.id).unwrap().archived, "{action}");
    }
    let persisted = store.get_archived(&entry.id).unwrap();
    assert_eq!(persisted.content, "Edited archived fixture");
    assert_eq!(persisted.helpful_count, 2);
    assert_eq!(persisted.harmful_count, 4);
    assert!(persisted.last_reviewed.is_some());
    assert!((persisted.confidence - 0.4).abs() < 0.001);
    memory(&service, json!({"action": "delete", "id": entry.id})).await;
    assert!(store.get_archived(&entry.id).is_err());
}

#[tokio::test]
async fn memory_contradiction_archives_live_opinion_without_false_failure() {
    let (_dir, service, store, queue) = service(false);
    let mut entry = Entry::new("weak-opinion".into(), "Low-confidence opinion".into());
    entry.belief_type = BeliefType::Opinion;
    entry.confidence = 0.15;
    store.add(&entry).unwrap();
    queue.clear().unwrap();
    memory(
            &service,
            json!({"action": "opinion_contradict", "id": entry.id,
                                   "content": "Contradicting evidence"})
        ).await;
    assert!(store.get_archived(&entry.id).unwrap().archived);
    let pending = queue.pending(10, 5).unwrap();
    assert_eq!(pending.len(), 1);
    let payload: Entry = serde_json::from_str(pending[0].payload.as_ref().unwrap()).unwrap();
    assert!(payload.archived);
}

#[tokio::test]
async fn memory_missing_id_remains_a_lookup_error() {
    let (_dir, service, _store, _queue) = service(false);
    for action in [
        "get",
        "archive",
        "unarchive",
        "set_tier",
        "update",
        "delete",
        "helpful",
        "harmful",
        "mark_reviewed",
        "opinion_reinforce",
        "opinion_weaken",
        "opinion_contradict",
    ] {
        let error = service
            .memory(Parameters(
                serde_json::from_value(json!({
                    "action": action, "id": "missing", "tier": "cold", "content": "Evidence",
                }))
                .unwrap(),
            ))
            .await
            .expect_err("unknown IDs must remain errors");
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS, "{action}");
    }
}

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
async fn cas_e29c_search_provenance_never_exposes_unknown_birth_as_a_date() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_dir, service, store, _queue) = service(false);
    let entry: Entry = serde_json::from_value(json!({
        "id":"unknown-fold0123456789ab", "content":"unique sentinel probe"
    }))
    .unwrap();
    store.add(&entry).unwrap();
    service
        .inner
        .open_search_index()
        .unwrap()
        .index_entry(&entry)
        .unwrap();
    let result = service.search(Parameters(serde_json::from_value(json!({
        "action":"search", "query":"sentinel probe", "doc_type":"entry", "provenance_version":1
    })).unwrap())).await.unwrap();
    let text = result
        .content
        .iter()
        .filter_map(|c| c.as_text().map(|t| t.text.as_str()))
        .collect::<Vec<_>>()
        .join("\n");
    let payload: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(payload["hits"][0]["id"], entry.id);
    assert!(
        payload["hits"][0]["provenance"]["freshness"]["created_at"].is_null(),
        "{text}"
    );
    assert!(!text.contains("0001-01-01"), "{text}");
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

fn policy_service() -> (TempDir, CasService) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join(".cas");
    std::fs::create_dir(&root).unwrap();
    let core = CasCore::with_daemon(root, None, None);
    assert!(core.cached_config.set(Config::default()).is_ok());
    core.open_rule_store().unwrap().init().unwrap();
    #[cfg(feature = "mcp-proxy")]
    let service = CasService::new(core, None);
    #[cfg(not(feature = "mcp-proxy"))]
    let service = CasService::new(core);
    (dir, service)
}

fn register_policy_supervisor(service: &CasService) {
    let core = &service.inner;
    let mut agent = crate::types::Agent::new("policy-supervisor".into(), "supervisor".into());
    agent.role = crate::types::AgentRole::Supervisor;
    core.open_agent_store().unwrap().register(&agent).unwrap();
    core.bind_agent_identity(
        agent.id,
        crate::mcp::server::AgentIdentitySource::ServerInternal,
    )
    .unwrap();
}

fn policy_operator_message(root: &std::path::Path, words: &str) -> i64 {
    let queue = crate::store::open_prompt_queue_store(&root.join(".cas")).unwrap();
    let stamp = cas_store::OperatorStamp {
        operator: "Operator".into(),
        device_id: "device-fixture".into(),
        device_label: "Phone".into(),
        scopes: Vec::new(),
        verified: true,
    };
    let cas_store::EnqueueOutcome::Created(id) = queue
        .enqueue_operator_message(
            "commander:Operator@Phone",
            "supervisor",
            words,
            None,
            None,
            None,
            false,
            None,
            &stamp,
        )
        .unwrap()
    else {
        panic!("expected a new operator message")
    };
    id
}

async fn rule_request(
    service: &CasService,
    value: Value,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    service
        .rule(Parameters(serde_json::from_value(value).unwrap()))
        .await
}

#[tokio::test]
async fn tracked_rule_deletions_wait_for_keep_or_retire() {
    use cas_types::{Rule, RuleStatus};
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (dir, service) = policy_service();
    register_policy_supervisor(&service);
    let git = |args: &[&str]| {
        let result = crate::bounded_process::Command::new("git")
            .current_dir(dir.path())
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q"]);
    std::fs::write(
        dir.path().join(".cas/config.toml"),
        "[project]\ncanonical_id='policy-fixture'\n",
    )
    .unwrap();
    let store = service.inner.open_rule_store().unwrap();
    for id in ["rule-keep", "rule-retire", "rule-generated"] {
        let mut rule = Rule::new(id.into(), "Current policy".into());
        rule.status = RuleStatus::Proven;
        rule.helpful_count = 3;
        store.add(&rule).unwrap();
    }
    rule_request(&service, json!({"action": "sync"}))
        .await
        .unwrap();
    let keep = ".claude/rules/cas/rule-keep.md";
    let retire = ".claude/rules/cas/rule-retire.md";
    let generated = dir.path().join(".claude/rules/cas/rule-generated.md");
    git(&["add", "-f", "--", keep, retire]);
    git(&["commit", "-qm", "Track rule projections"]);
    let before_deletion = git(&["rev-parse", "HEAD"]);
    git(&["rm", "-q", "--", keep]);
    std::fs::remove_file(dir.path().join(retire)).unwrap();
    std::fs::remove_file(&generated).unwrap();

    let drift = rule_request(&service, json!({"action": "drift"}))
        .await
        .unwrap()
        .structured_content
        .unwrap();
    let deletions = &drift["pending_deletions"];
    assert_eq!(deletions["rule-keep"]["path"], keep);
    assert_eq!(deletions["rule-keep"]["revision"], before_deletion);
    assert_eq!(deletions["rule-keep"]["location"], "index");
    assert_eq!(deletions["rule-retire"]["location"], "worktree");
    assert!(deletions.get("rule-generated").is_none());
    assert!(!generated.exists());
    let store_rows = drift["snapshot"]["rules"].as_array().unwrap();
    assert!(store_rows.iter().all(|row| row["status"] == "proven"));
    git(&["commit", "-qm", "Remove tracked retirement projection", "--", retire]);
    let retirement_revision = git(&["rev-parse", "HEAD"]);
    rule_request(&service, json!({"action": "sync"}))
        .await
        .unwrap();
    assert!(generated.is_file());
    assert!(!dir.path().join(keep).exists());
    assert!(!dir.path().join(retire).exists());
    assert_eq!(store.get("rule-keep").unwrap().status, RuleStatus::Proven);
    assert_eq!(store.get("rule-retire").unwrap().status, RuleStatus::Proven);

    let decision = |id, decision, approval| {
        json!({
            "action": "reconcile", "id": id, "decision": decision, "approval_notification_id": approval,
        })
    };
    assert_eq!(
        rule_request(&service, decision("rule-retire", "retire", None))
            .await
            .unwrap_err()
            .code,
        ErrorCode::INVALID_PARAMS
    );
    let keep_approval = policy_operator_message(dir.path(), &format!("keep rule-keep {before_deletion}"));
    rule_request(&service, decision("rule-keep", "keep", Some(keep_approval)))
        .await
        .unwrap();
    git(&["commit", "-qm", "Remove tracked keep projection"]);
    std::fs::remove_file(dir.path().join(keep)).unwrap();
    let retirement = policy_operator_message(dir.path(), &format!("retire rule-retire {retirement_revision}"));
    rule_request(
        &service,
        decision("rule-retire", "retire", Some(retirement)),
    )
    .await
    .unwrap();
    rule_request(&service, json!({"action": "sync"}))
        .await
        .unwrap();
    assert!(dir.path().join(keep).is_file());
    assert_eq!(store.get("rule-keep").unwrap().status, RuleStatus::Proven);
    assert!(!dir.path().join(retire).exists());
    let history = store.list_versions("rule-retire").unwrap();
    assert_eq!(history[0].status, RuleStatus::Retired);
    let audit: Value = serde_json::from_str(&history[0].change_note).unwrap();
    assert_eq!(audit["deletion"]["revision"], retirement_revision);
    assert_eq!(audit["approval"]["notification_id"], retirement);
}

#[tokio::test]
async fn relayed_hard_rule_approval_requires_verified_verbatim_source() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (dir, service) = policy_service();
    register_policy_supervisor(&service);
    let store = service.inner.open_rule_store().unwrap();
    let words = "Review prompt changes in pull requests.";
    let verified = policy_operator_message(dir.path(), words);
    let queue = crate::store::open_prompt_queue_store(&dir.path().join(".cas")).unwrap();
    let spoofed = queue
        .enqueue("commander:Operator@Phone", "supervisor", words)
        .unwrap();
    let create = |quote, approval| {
        json!({
            "action": "create", "content": format!("HARD RULE: {quote}"), "stakeholder": "Operator",
            "stakeholder_quote": quote, "stakeholder_scope": "Prompt changes",
            "review_after": "2100-01-01T00:00:00Z", "approval_notification_id": approval,
        })
    };
    for (quote, approval) in [
        (words, None),
        (words, Some(spoofed)),
        ("Use pull requests.", Some(verified)),
    ] {
        let error = rule_request(&service, create(quote, approval))
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
        assert!(store.list().unwrap().is_empty());
    }
    rule_request(&service, create(words, Some(verified)))
        .await
        .unwrap();
    let rule = store.list().unwrap().pop().unwrap();
    assert!(rule.is_operator_hard_rule());
    let initial = store.list_versions(&rule.id).unwrap();
    let snapshot: cas_types::Rule = serde_json::from_str(&initial[0].snapshot_json).unwrap();
    let attribution = snapshot.stakeholder.unwrap();
    assert_eq!(attribution.quote, words);
    assert_eq!(attribution.approval.unwrap().notification_id, verified);

    let revised_words = "Review configuration changes in pull requests.";
    let update = |approval| {
        json!({
            "action": "update", "id": rule.id, "content": format!("HARD RULE: {revised_words}"),
            "stakeholder_quote": revised_words, "stakeholder_scope": "Configuration changes", "approval_notification_id": approval,
        })
    };
    assert_eq!(
        rule_request(&service, update(Some(verified)))
            .await
            .unwrap_err()
            .code,
        ErrorCode::INVALID_PARAMS
    );
    assert_eq!(store.list_versions(&rule.id).unwrap().len(), initial.len());
    let revised = policy_operator_message(dir.path(), revised_words);
    rule_request(&service, update(Some(revised))).await.unwrap();
    let saved = store.get(&rule.id).unwrap().stakeholder.unwrap();
    assert_eq!(saved.quote, revised_words);
    assert_eq!(saved.approval.unwrap().notification_id, revised);
}

#[tokio::test]
async fn relayed_hard_rule_approval_accepts_a_verified_reply_to_an_ask() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (dir, service) = policy_service();
    register_policy_supervisor(&service);
    let cas_dir = dir.path().join(".cas");
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let ask = queue
        .enqueue_urgent_with_outcome(
            "supervisor",
            "operator",
            "Keep the review rule?",
            Some("factory-1"),
            Some("ask"),
            Some(cas_store::NotificationPriority::Normal),
            false,
            Some(&cas_store::QueueOrigin::Daemon),
        )
        .unwrap()
        .id();
    let words = "Review prompt changes in pull requests.";
    let attribution = crate::ui::factory::MessageAttribution {
        device_id: Some("device-fixture".into()),
        credential_id: Some("credential-fixture".into()),
        device_label: Some("Phone".into()),
        operator_label: Some("Operator".into()),
        controller_origin: None,
        request_id: None,
        scopes: vec!["message:send".into()],
        operator_verified: true,
    };
    // The real Commander ingress wraps a reply's stored prompt.
    let reply = crate::ops::fleet::enqueue_commander_message(
        &cas_dir, "factory-1", "supervisor", words, None, false, Some(ask), &attribution,
    )
    .unwrap()
    .id();
    let wrapped = queue.queued_prompt(reply).unwrap().unwrap().prompt;
    assert_ne!(wrapped, words);

    let create = |quote: &str| {
        json!({
            "action": "create", "content": format!("HARD RULE: {quote}"), "stakeholder": "Operator",
            "stakeholder_quote": quote, "stakeholder_scope": "Prompt changes",
            "review_after": "2100-01-01T00:00:00Z", "approval_notification_id": reply,
        })
    };
    let store = service.inner.open_rule_store().unwrap();
    let error = rule_request(&service, create("Use pull requests."))
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    assert!(store.list().unwrap().is_empty());
    rule_request(&service, create(words)).await.unwrap();
    let saved = store.list().unwrap().pop().unwrap().stakeholder.unwrap();
    assert_eq!(saved.quote, words);
    assert_eq!(saved.approval.unwrap().notification_id, reply);
}

#[tokio::test]
async fn rule_drift_reports_generated_and_peer_status_without_mutating_policy() {
    use cas_types::{Rule, RuleStatus};
    let (dir, service) = policy_service();
    let rules = service.inner.open_rule_store().unwrap();
    for id in ["rule-177", "rule-183", "rule-192"] {
        let mut rule = Rule::new(id.into(), "Current stakeholder instruction".into());
        rule.status = RuleStatus::Proven;
        rule.helpful_count = 3;
        rules.add(&rule).unwrap();
    }
    service.inner.sync_rules().unwrap();
    let generated = dir.path().join(".claude/rules/cas/rule-177.md");
    std::fs::write(&generated, "Stale broad gate").unwrap();
    let peer = json!({
        "machine": "soundwave", "project": "policy-fixture", "captured_at": "2026-11-03T12:00:00Z",
        "cloud": {"auto_sync": true, "pull_on_start": true, "interval_secs": 60},
        "rules": rules.list().unwrap().into_iter().map(|mut r| {
            if r.id != "rule-177" { r.status = RuleStatus::Retired; }
            r
        }).collect::<Vec<_>>()
    });
    // Bind fixture project identity for cross-machine snapshots.
    std::fs::write(
        dir.path().join(".cas/config.toml"),
        "[project]\ncanonical_id='policy-fixture'\n",
    )
    .unwrap();
    let result = service
        .rule(Parameters(
            serde_json::from_value(json!({
                "action": "drift", "peer_snapshot": peer.to_string()
            }))
            .unwrap(),
        ))
        .await
        .expect("report-only drift action must be available");
    assert_eq!(result.is_error, Some(false));
    let report = result
        .content
        .iter()
        .filter_map(|c| c.as_text())
        .map(|c| c.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    for finding in [
        "rule-177",
        "generated",
        "rule-183",
        "rule-192",
        "proven",
        "retired",
        "cloud",
        "soundwave",
    ] {
        assert!(report.contains(finding), "missing {finding}: {report}");
    }
    // pin: A report-only check must preserve the stale generated file byte for byte.
    assert_eq!(
        std::fs::read_to_string(&generated).unwrap(),
        "Stale broad gate"
    );
    assert!(
        rules
            .list()
            .unwrap()
            .iter()
            .all(|r| r.status == RuleStatus::Proven)
    );
    assert!(
        result.structured_content.is_some(),
        "the local snapshot must be exportable for a peer check"
    );
    let snapshot = &result.structured_content.as_ref().unwrap()["snapshot"];
    assert!(
        snapshot["cloud"].is_null(),
        "missing [cloud] must stay visible in the export"
    );
    let mut wrong_project = peer;
    wrong_project["project"] = json!("another-project");
    let rejected = service
        .rule(Parameters(
            serde_json::from_value(
                json!({"action": "drift", "peer_snapshot": wrong_project.to_string()}),
            )
            .unwrap(),
        ))
        .await;
    assert!(
        rejected.is_err(),
        "a different project's policy must not be compared as a peer"
    );
    std::fs::write(dir.path().join(".cas/config.toml"), "[project]\ncanonical_id='policy-fixture'\n[cloud]\nauto_sync=true\npull_on_start=true\ninterval_secs=60\n").unwrap();
    let fresh = service
        .rule(Parameters(
            serde_json::from_value(json!({"action": "drift"})).unwrap(),
        ))
        .await
        .unwrap();
    assert_eq!(
        fresh.structured_content.unwrap()["snapshot"]["cloud"]["auto_sync"],
        true,
        "the check must read current source config even when the MCP server cached older settings"
    );
}

#[tokio::test]
async fn stakeholder_rule_requires_and_preserves_verbatim_scope_and_review_date() {
    let (_dir, service) = policy_service();
    let words = "  Review PROMPT changes via PR.\nDon't ask me to approve wording in Slack.  ";
    let scope = "Prompt changes in this project; staging delivery remains immediate.";
    for extra in [
        json!({}),
        json!({"stakeholder_quote": words}),
        json!({"stakeholder_quote": words, "stakeholder_scope": scope}),
    ] {
        let mut request = json!({"action": "create", "content": "HARD RULE: Prompt changes via PR", "stakeholder": "Ben"});
        request
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let result = service
            .rule(Parameters(serde_json::from_value(request).unwrap()))
            .await;
        assert!(
            result.is_err() || result.as_ref().is_ok_and(|r| r.is_error == Some(true)),
            "incomplete attribution was accepted"
        );
    }
    assert!(
        service
            .inner
            .open_rule_store()
            .unwrap()
            .list()
            .unwrap()
            .is_empty()
    );
    let result = service.rule(Parameters(serde_json::from_value(json!({
        "action": "create", "content": "HARD RULE: Prompt changes via PR", "stakeholder": "Ben", "tags": "stakeholder:Ben,testing",
        "stakeholder_quote": words, "stakeholder_scope": scope, "review_after": "2100-01-01T00:00:00Z"
    })).unwrap())).await.unwrap();
    assert_ne!(result.is_error, Some(true));
    let rule = service
        .inner
        .open_rule_store()
        .unwrap()
        .list()
        .unwrap()
        .pop()
        .unwrap();
    let saved = serde_json::to_value(&rule).unwrap();
    assert_eq!(saved["stakeholder"]["name"], "Ben");
    assert_eq!(
        saved["stakeholder"]["quote"], words,
        "never paraphrase or trim the quote"
    );
    assert_eq!(saved["stakeholder"]["scope"], scope);
    assert!(rule.review_after.is_some());
    let shown = service
        .rule(Parameters(
            serde_json::from_value(json!({"action": "show", "id": rule.id})).unwrap(),
        ))
        .await
        .unwrap();
    let text = shown
        .content
        .iter()
        .filter_map(|c| c.as_text())
        .map(|c| c.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains(words) && text.contains(scope), "{text}");
    let changed_quote = "Keep shipping to staging; review prompts via PR.";
    let updated = service
        .rule(Parameters(
            serde_json::from_value(
                json!({"action": "update", "id": rule.id, "stakeholder_quote": changed_quote}),
            )
            .unwrap(),
        ))
        .await
        .unwrap();
    assert_ne!(updated.is_error, Some(true));
    let updated = service
        .inner
        .open_rule_store()
        .unwrap()
        .get(&rule.id)
        .unwrap();
    assert_eq!(updated.stakeholder.as_ref().unwrap().quote, changed_quote);
    assert_eq!(updated.stakeholder.as_ref().unwrap().scope, scope);
    let cleared = service.rule(Parameters(serde_json::from_value(json!({
        "action": "update", "id": rule.id, "stakeholder": "", "change_note": "Explicitly clear attribution"
    })).unwrap())).await.expect("explicit empty stakeholder must clear attribution");
    assert_ne!(cleared.is_error, Some(true));
    let store = service.inner.open_rule_store().unwrap();
    let cleared_rule = store.get(&rule.id).unwrap();
    assert!(cleared_rule.stakeholder.is_none());
    // pin: Clearing attribution removes its tags while preserving unrelated tags verbatim.
    assert_eq!(cleared_rule.tags, vec!["testing"]);
    let latest: cas_types::Rule =
        serde_json::from_str(&store.list_versions(&rule.id).unwrap()[0].snapshot_json).unwrap();
    assert!(
        latest.stakeholder.is_none(),
        "clear and resulting history must commit together"
    );
}

#[tokio::test]
async fn stakeholder_constraint_memories_require_an_explicit_expiry() {
    let (_dir, service, store, _queue) = service(false);
    let mut request = json!({"action": "remember", "content": "Freeze SMS edits for this review", "tags": "stakeholder:Ben,constraint", "bypass_overlap": true, "personal": true});
    let result = service
        .memory(Parameters(serde_json::from_value(request.clone()).unwrap()))
        .await;
    assert!(
        result.is_err() || result.as_ref().is_ok_and(|r| r.is_error == Some(true)),
        "stakeholder constraints must not become permanent memories"
    );
    assert!(store.list().unwrap().is_empty());
    request["valid_until"] = json!("2100-01-01T00:00:00Z");
    memory(&service, request).await;
    let entry = store.list().unwrap().pop().unwrap();
    assert!(entry.valid_until.is_some());
    memory(
        &service,
        json!({"action": "update", "id": entry.id, "valid_until": "2101-01-01T00:00:00Z"}),
    )
    .await;
    memory(&service, json!({"action": "update", "id": entry.id, "tags": "stakeholder:Ben,constraint,superseded-by:new-policy"})).await;
    assert!(store.get(&entry.id).unwrap().is_expired());
}
