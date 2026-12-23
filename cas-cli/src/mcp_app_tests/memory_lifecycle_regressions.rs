//! MCP tests from `crates/cas-mcp-server/src/tools/service/memory_lifecycle_tests.rs` that need the `cas` application.
//!
//! Real-store regressions for cas-1a2a: a committed archive must not fail its
//! post-write read, and archived IDs remain addressable by memory operations.

use crate::hybrid_search::DocType;
use rmcp::model::ErrorCode;
use std::sync::Arc;
use rmcp::handler::server::wrapper::Parameters;
use serde_json::{Value, json};
use crate::mcp::CasService;
use crate::mcp::CasCore;
use crate::store::{SqliteStore, Store};
use crate::types::{BeliefType, Entry, MemoryTier};
pub(super) use crate::mcp::test_fixtures::memory_lifecycle_regressions::*;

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
