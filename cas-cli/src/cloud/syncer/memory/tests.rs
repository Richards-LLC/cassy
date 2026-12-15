use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use cas_store::{MemoryIdentity, Store};
use rmcp::handler::server::wrapper::Parameters;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use super::*;
use crate::cloud::{CloudConfig, CloudSyncerConfig, SyncQueue, set_canonical_id_in_config_toml};
use crate::store::init_cas_dir;
use crate::test_env_guard::TestEnvGuard;

const PROJECT: &str = "demo";
const TEAM: &str = "t1";
const VIEWER: &str = "u1";
const TOKEN: &str = "memory-fixture-token";

struct Replica {
    _temp: tempfile::TempDir,
    root: PathBuf,
    syncer: CloudSyncer,
}

impl Replica {
    fn new(endpoint: &str, token: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = init_cas_dir(temp.path()).unwrap();
        set_canonical_id_in_config_toml(&root, PROJECT).unwrap();
        let queue = Arc::new(SyncQueue::open(&root).unwrap());
        queue.init().unwrap();
        let config = CloudConfig {
            endpoint: endpoint.into(),
            token: Some(token.into()),
            team_id: Some(TEAM.into()),
            ..Default::default()
        };
        config.save_to_cas_dir(&root).unwrap();
        let syncer = CloudSyncer::new_for_project(
            queue,
            config,
            CloudSyncerConfig::default(),
            PROJECT.into(),
            &root,
        );
        Self {
            _temp: temp,
            root,
            syncer,
        }
    }

    fn memory(&self) -> VersionedMemorySync<'_> {
        self.syncer.versioned_memory(VIEWER, Some(TEAM)).unwrap()
    }

    fn daemon_sync(&self) -> super::super::SyncResult {
        use crate::store::*;
        let root = &self.root;
        self.syncer
            .sync_with_sessions(
                &self.reopened(),
                open_task_store_local(root).unwrap().as_ref(),
                open_rule_store_local(root).unwrap().as_ref(),
                open_skill_store_local(root).unwrap().as_ref(),
                open_spec_store(root).unwrap().as_ref(),
                open_event_store(root).unwrap().as_ref(),
                open_prompt_store(root).unwrap().as_ref(),
                open_file_change_store(root).unwrap().as_ref(),
                open_commit_link_store(root).unwrap().as_ref(),
                &[],
            )
            .unwrap()
    }

    async fn manual_sync(
        &self,
        flags: &[&str],
        json: bool,
    ) -> anyhow::Result<(Vec<crate::cli::cloud::SyncSummary>, String)> {
        use crate::cli::Cli;
        use crate::cli::cloud::{CloudSyncArgs, execute_sync_with_output};
        use clap::Parser;

        let cli = Cli::parse_from(
            ["cas", "cloud", "sync"].into_iter().chain(json.then_some("--json")),
        );
        let args = CloudSyncArgs::parse_from(std::iter::once("sync").chain(flags.iter().copied()));
        let root = self.root.clone();
        tokio::task::spawn_blocking(move || {
            let mut output = Vec::new();
            let summaries = execute_sync_with_output(&args, &cli, &root, Some(&mut output))?;
            Ok((summaries, String::from_utf8(output)?))
        })
        .await
        .unwrap()
    }

    fn reopened(&self) -> SqliteStore {
        SqliteStore::open(&self.root).unwrap()
    }

    fn core(&self) -> crate::mcp::CasCore {
        crate::mcp::CasCore::with_daemon(self.root.clone(), None, None)
    }

    fn cursor(&self) -> Option<String> {
        rusqlite::Connection::open(self.root.join("cas.db"))
            .unwrap()
            .query_row(
                "SELECT cursor FROM memory_sync_scopes
                 WHERE owner_id = '' AND project_canonical_id = ?1 AND team_id = ?2",
                [PROJECT, TEAM],
                |row| row.get(0),
            )
            .unwrap()
    }
}

#[derive(Clone, Default)]
struct Transcript(Arc<Mutex<VecDeque<(Value, u16, Value)>>>);

impl Transcript {
    fn exchange(&self, request: Value, status: u16, response: Value) {
        self.0
            .lock()
            .unwrap()
            .push_back((request, status, response));
    }

    fn negotiate(&self) {
        self.exchange(json!({"op":"negotiate"}), 200, json!({"protected":true}));
    }

    fn page(&self, cursor: Option<&str>, next: &str, rows: Vec<Value>, more: bool) {
        self.exchange(
            json!({"op":"pull","cursor":cursor,"limit":50}),
            200,
            json!({"entry_versions":rows,"next_cursor":next,"has_more":more}),
        );
    }

    fn case(&self, case: &Value, request: Value) {
        self.exchange(
            request,
            case["status"].as_u64().unwrap().try_into().unwrap(),
            case["response"].clone(),
        );
    }

    fn complete(&self) {
        assert!(
            self.0.lock().unwrap().is_empty(),
            "unconsumed HTTP exchanges"
        );
    }
}

impl Respond for Transcript {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let (mut expected, status, mut response) = self
            .0
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected protected memory request");
        expected["memory_versions"] = json!(1);
        expected["project_canonical_id"] = json!(PROJECT);
        if expected.get("team_id").is_none() {
            expected["team_id"] = json!(TEAM);
        }
        assert_eq!(
            serde_json::from_slice::<Value>(&request.body).unwrap(),
            expected
        );
        response["memory_versions"] = json!(1);
        ResponseTemplate::new(status).set_body_json(response)
    }
}

fn replacement(request: &Value) -> MemoryMutation {
    MemoryMutation {
        id: request["id"].as_str().unwrap().into(),
        revision: request["revision"].as_str().unwrap().into(),
        client_mutation_id: request["client_mutation_id"].as_str().unwrap().into(),
        change: MemoryChange::Replace {
            data: request["data"].as_object().unwrap().clone(),
            valid_from: serde_json::from_value(request["valid_from"].clone()).unwrap(),
            valid_until: serde_json::from_value(request["valid_until"].clone()).unwrap(),
            change_reason: request["change_reason"].as_str().map(str::to_owned),
            source_ids: request["source_ids"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|id| id.as_str().unwrap().to_owned())
                .collect(),
        },
    }
}

fn identity(id: &str, author: &str, team: Option<&str>) -> MemoryIdentity {
    MemoryIdentity {
        entry_id: id.into(),
        owner_id: author.into(),
        project_canonical_id: PROJECT.into(),
        team_id: team.map(str::to_owned),
    }
}

fn seed() -> (Value, Value) {
    let fixture: Value = serde_json::from_str(include_str!("wire-v1.json")).unwrap();
    let mut seed = fixture["seed"].clone();
    let fields = seed.as_object_mut().unwrap();
    fields.remove("cursor");
    fields.insert("recorded_at".into(), fields["valid_from"].clone());
    (fixture, seed)
}

#[tokio::test]
async fn cas_bc76_two_client_memory_v1_transcript() {
    let _env = TestEnvGuard::temp_home();
    let server = MockServer::start().await;
    let auth = format!("Bearer {TOKEN}");
    Mock::given(method("GET"))
        .and(path("/api/me"))
        .and(header("Authorization", auth.as_str()))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"user_id":VIEWER,"teams":[]})),
        )
        .mount(&server)
        .await;
    let transcript = Transcript::default();
    Mock::given(method("POST"))
        .and(path(MEMORY_PATH))
        .and(header("Authorization", auth.as_str()))
        .respond_with(transcript.clone())
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/api/teams/{TEAM}/sync/pull")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "entries": [], "tasks": [], "rules": [], "skills": [],
            "team_id": TEAM, "pulled_at": "2027-02-01T00:00:00Z", "status": "ok",
        })))
        .mount(&server)
        .await;

    let (fixture, mut seed) = seed();
    // The wire fixture uses future scheduling dates. The decision readback
    // below exercises the effective revision at the client's current time.
    seed["recorded_at"] = json!("2025-01-01T00:00:00Z");
    seed["valid_from"] = seed["recorded_at"].clone();
    let cases = fixture["cases"].as_array().unwrap();
    let second = cases[3]["response"]["entry_versions"][0].clone();
    let fence = cases[5]["response"]["entry_versions"][0].clone();
    let e1 = identity("e1", VIEWER, Some(TEAM));
    let private = identity("e1", VIEWER, None);
    let linked = identity("e2", "u2", Some(TEAM));
    let scheduled = identity("e3", VIEWER, Some(TEAM));

    for reverse in [false, true] {
        let clients = [
            Replica::new(&server.uri(), TOKEN),
            Replica::new(&server.uri(), TOKEN),
        ];
        let (winner, stale) = if reverse {
            (&clients[1], &clients[0])
        } else {
            (&clients[0], &clients[1])
        };
        let personal = stale.syncer.versioned_memory(VIEWER, None).unwrap();
        transcript.exchange(
            json!({"op":"negotiate","team_id":null}),
            200,
            json!({"protected":false}),
        );
        assert_eq!(personal.sync().unwrap(), MemorySyncOutcome::Legacy);
        assert!(
            stale
                .reopened()
                .memory_sync_state(&personal.scope)
                .unwrap()
                .is_none()
        );
        for client in &clients {
            transcript.case(&cases[0], cases[0]["request"].clone());
            transcript.page(None, "c1", vec![seed.clone()], false);
            client.memory().sync().unwrap();
        }
        let blue = || {
            let mut request = cases[1]["request"].clone();
            request["valid_from"] = json!("2025-02-01T00:00:00Z");
            request["valid_until"] = Value::Null;
            replacement(&request)
        };
        let red = || replacement(&cases[2]["request"]);
        let (first, late): (&dyn Fn() -> MemoryMutation, &dyn Fn() -> MemoryMutation) = if reverse {
            (&red, &blue)
        } else {
            (&blue, &red)
        };
        let winning_id = first().client_mutation_id;
        let stale_id = late().client_mutation_id;
        let mut accepted = second.clone();
        accepted["recorded_at"] = json!("2025-01-18T00:00:00Z");
        accepted["valid_from"] = json!("2025-02-01T00:00:00Z");
        accepted["valid_until"] = Value::Null;
        let mut receipt = cases[1]["response"].clone();
        if reverse {
            accepted["data"] = cases[2]["request"]["data"].clone();
            accepted["valid_from"] = accepted["recorded_at"].clone();
            accepted["valid_until"] = Value::Null;
            accepted["change_reason"] = Value::Null;
            receipt["client_mutation_id"] = json!(winning_id);
        }
        stale.memory().enqueue(late()).unwrap();
        winner.memory().enqueue(first()).unwrap();
        winner.memory().enqueue(first()).unwrap();
        let mut changed_payload = first();
        changed_payload.revision = "0".into();
        assert!(winner.memory().enqueue(changed_payload).is_err());
        assert_eq!(winner.memory().drafts().unwrap().len(), 1);
        assert_eq!(
            winner
                .reopened()
                .memory_revision_history(&e1, 10)
                .unwrap()
                .len(),
            1
        );

        let winning_wire = serde_json::to_value(first()).unwrap();
        transcript.negotiate();
        transcript.page(Some("c1"), "c1", vec![], false);
        // Cloud accepted the first draft, but the first attempt did not receive its receipt.
        transcript.exchange(
            winning_wire.clone(),
            503,
            json!({"error":"internal_server_error"}),
        );
        assert!(winner.memory().sync().is_err());
        assert_eq!(winner.memory().drafts().unwrap()[0].mutation_id, winning_id);
        transcript.negotiate();
        transcript.page(Some("c1"), "c2", vec![accepted.clone()], false);
        transcript.exchange(winning_wire.clone(), 200, receipt.clone());
        transcript.page(Some("c2"), "c2", vec![], false);
        let cycle = winner.daemon_sync();
        assert_eq!(cycle.pushed_entries, 1, "offline draft was not acknowledged: {:?}", cycle.errors);
        assert!(cycle.errors.is_empty());
        assert!(winner.memory().drafts().unwrap().is_empty());

        let mut missing_predecessor = accepted.clone();
        missing_predecessor["id"] = json!("missing");
        transcript.negotiate();
        transcript.page(
            Some("c1"),
            "uncommittable",
            vec![accepted.clone(), missing_predecessor],
            true,
        );
        assert!(matches!(
            stale.memory().sync(),
            Err(CasError::StoreErr(
                cas_store::StoreError::MemoryRevisionConflict {
                    current_revision: None
                }
            ))
        ));
        assert_eq!(stale.cursor().as_deref(), Some("c1"));
        assert_eq!(
            stale
                .reopened()
                .memory_revision_history(&e1, 10)
                .unwrap()
                .len(),
            1
        );
        transcript.negotiate();
        transcript.page(Some("c1"), "c2", vec![accepted.clone()], false);
        transcript.case(&cases[2], serde_json::to_value(late()).unwrap());
        transcript.page(Some("c2"), "c2", vec![], false);
        assert!(stale.daemon_sync().errors.is_empty());
        let drafts = stale.memory().drafts().unwrap();
        assert_eq!(drafts[0].mutation_id, stale_id);
        let conflict: Value =
            serde_json::from_str(drafts[0].rejection.as_deref().unwrap()).unwrap();
        assert_eq!(conflict["current_revision"], "2");
        assert_eq!(
            stale.reopened().memory_revision_history(&e1, 10).unwrap(),
            winner.reopened().memory_revision_history(&e1, 10).unwrap()
        );
        let result = stale
            .core()
            .cas_get(Parameters(crate::mcp::tools::IdRequest { id: "e1".into() }))
            .await
            .unwrap();
        let content = accepted["data"]["content"].as_str().unwrap();
        assert!(result.content[0].as_text().unwrap().text.ends_with(content));

        if !reverse {
            let projects = format!("/api/teams/{TEAM}/projects");
            Mock::given(method("GET"))
                .and(path(projects.as_str()))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"projects":[{
                    "id":"project-uuid-1", "canonical_id":PROJECT, "name":"CAS",
                    "contributor_count":1, "memory_count":0,
                }]})))
                .mount(&server)
                .await;
            let manual = Replica::new(&server.uri(), TOKEN);
            let get = || Parameters(crate::mcp::tools::IdRequest { id: "e1".into() });
            let core = manual.core();
            transcript.negotiate();
            transcript.page(None, "c1", vec![seed.clone()], false);
            let (_, output) = manual.manual_sync(&["--full"], true).await.unwrap();
            let output: Value = serde_json::from_str(&output).unwrap();
            assert_eq!(output["pull"]["team_counts"], json!({"entries": 1}));
            assert_eq!(output["pull"]["counts"], json!({}));
            let original = core.cas_get(get()).await.unwrap();
            assert!(original.content[0].as_text().unwrap().text.ends_with("green"));

            let before = server.received_requests().await.unwrap().len();
            let (_, output) = manual.manual_sync(&["--dry-run"], true).await.unwrap();
            assert!(output.is_empty());
            assert_eq!(server.received_requests().await.unwrap().len(), before);
            assert_eq!(manual.cursor().as_deref(), Some("c1"));

            manual.memory().enqueue(first()).unwrap();
            let mut rejected = cases[2]["request"].clone();
            rejected["revision"] = json!("2");
            rejected["source_ids"] = json!(["missing-source"]);
            let rejected = replacement(&rejected);
            let rejected_wire = serde_json::to_value(&rejected).unwrap();
            manual.memory().enqueue(rejected).unwrap();
            transcript.negotiate();
            transcript.page(Some("c1"), "c2", vec![accepted.clone()], false);
            transcript.exchange(winning_wire, 200, receipt);
            transcript.page(Some("c2"), "c2", vec![], false);
            transcript.exchange(rejected_wire, 400, json!({"error":"invalid_source_ids"}));
            let (summaries, output) = manual.manual_sync(&[], false).await.unwrap();
            let [push, pull] = summaries.as_slice() else {
                panic!("expected one push and one pull summary");
            };
            for summary in [push, pull] {
                assert_eq!(summary.team_counts.get("entries"), Some(&1));
                assert!(!summary.counts.contains_key("entries"));
            }
            assert_eq!(output.matches("team 1 entry").count(), 2, "{output}");
            assert!(!output.contains("nothing newer"), "{output}");
            let current = core.cas_get(get()).await.unwrap();
            assert!(current.content[0].as_text().unwrap().text.ends_with(content));
            let store = manual.reopened();
            let history = store.memory_revision_history(&e1, 10).unwrap();
            let revisions: Vec<_> = history
                .iter()
                .map(|row| row.snapshot.revision.as_str())
                .collect();
            assert_eq!(revisions, ["2", "1"]);
            assert_eq!(
                winner.reopened().memory_revision_history(&e1, 10).unwrap(),
                history
            );
            assert_eq!(manual.cursor().as_deref(), Some("c2"));

            transcript.negotiate();
            transcript.page(Some("c2"), "c2", vec![], false);
            let (summaries, output) = manual.manual_sync(&[], false).await.unwrap();
            assert!(summaries.iter().all(|summary| summary.team_counts.is_empty()));
            assert!(output.contains("nothing newer"), "{output}");

            let mut projection = cas_types::Entry::new("e1".into(), "legacy projection".into());
            projection.team_id = Some(TEAM.into());
            store.add(&projection).unwrap();
            let personal = manual.syncer.versioned_memory(VIEWER, None).unwrap();
            let personal_id = identity("personal-e1", VIEWER, None);
            let mut personal_seed = seed.clone();
            personal_seed["id"] = json!(personal_id.entry_id);
            transcript.exchange(
                json!({"op":"negotiate","team_id":null}),
                200,
                json!({"protected":true}),
            );
            transcript.exchange(
                json!({"op":"pull","team_id":null,"cursor":null,"limit":50}),
                200,
                json!({"entry_versions":[personal_seed],"next_cursor":"personal-1","has_more":false}),
            );
            personal.sync().unwrap();
            let other_scope = store.memory_sync_state(&personal.scope).unwrap().unwrap();

            transcript.negotiate();
            transcript.case(&cases[6], json!({"op":"pull","cursor":"c2","limit":50}));
            let denied_registration = Mock::given(method("GET"))
                .and(path(projects.as_str()))
                .respond_with(ResponseTemplate::new(403))
                .with_priority(1)
                .expect(1)
                .mount_as_scoped(&server)
                .await;
            let before = server.received_requests().await.unwrap().len();
            let error = manual.manual_sync(&["--full"], true).await.unwrap_err();
            assert!(format!("{error:#}").contains("scope access revoked"), "{error:#}");
            let requests = server.received_requests().await.unwrap();
            assert!(
                requests[before..].iter().all(|request| {
                    let path = request.url.path();
                    path == projects || matches!(path, "/api/me" | MEMORY_PATH)
                }),
                "revocation sent a legacy request"
            );
            drop(denied_registration);

            assert_eq!(
                core.cas_get(get()).await.unwrap_err().code,
                rmcp::model::ErrorCode::INVALID_PARAMS
            );
            assert!(store.memory_revision_history(&e1, 10).unwrap().is_empty());
            assert_eq!(store.get("e1").unwrap().content, projection.content);
            assert!(manual.cursor().is_none());
            assert_eq!(
                store.memory_revision_history(&personal_id, 10).unwrap().len(),
                1
            );
            assert_eq!(
                store.memory_sync_state(&personal.scope).unwrap().unwrap(),
                other_scope
            );
            assert_eq!(
                winner.reopened().memory_revision_history(&e1, 10).unwrap(),
                history
            );
            let control = winner.core().cas_get(get()).await.unwrap();
            assert!(control.content[0].as_text().unwrap().text.ends_with(content));
            transcript.complete();
        }

        transcript.exchange(
            json!({"op":"negotiate","team_id":null}),
            200,
            json!({"protected":true}),
        );
        transcript.exchange(
            json!({"op":"pull","team_id":null,"cursor":null,"limit":50}),
            200,
            json!({"entry_versions":[seed.clone()],"next_cursor":"personal-1","has_more":false}),
        );
        personal.sync().unwrap();

        let mut link1 = seed.clone();
        link1["id"] = json!("e2");
        link1["author_id"] = json!("u2");
        link1["source_ids"] = json!(["e1"]);
        let mut link2 = second.clone();
        link2["id"] = json!("e2");
        link2["author_id"] = json!("u2");
        link2["source_ids"] = json!(["e1"]);
        let mut schedule1 = seed.clone();
        schedule1["id"] = json!("e3");
        let mut schedule2 = second.clone();
        schedule2["id"] = json!("e3");
        let mut backdate = schedule2.clone();
        backdate["revision"] = json!("3");
        backdate["supersedes_revision"] = json!("2");
        backdate["recorded_at"] = json!("2027-01-28T00:00:00Z");
        backdate["valid_from"] = json!("2027-01-26T00:00:00Z");
        backdate["valid_until"] = json!("2027-01-28T00:00:00Z");
        backdate["data"]["content"] = json!("yellow");
        for client in &clients {
            transcript.negotiate();
            transcript.page(
                Some("c2"),
                "partial",
                vec![link1.clone(), schedule1.clone()],
                true,
            );
            transcript.page(
                Some("partial"),
                "before-delete",
                vec![link2.clone(), schedule2.clone(), backdate.clone()],
                false,
            );
            client.memory().sync().unwrap();
            for (day, content) in [
                ("2027-01-25", Some("green")),
                ("2027-01-26", Some("yellow")),
                ("2027-01-28", None),
                ("2027-01-31", None),
                ("2027-02-01", Some("blue")),
            ] {
                let at = format!("{day}T00:00:00Z").parse().unwrap();
                let fact = client
                    .reopened()
                    .memory_revision_at(&scheduled, at)
                    .unwrap();
                assert_eq!(
                    fact.as_ref()
                        .and_then(|fact| fact.snapshot.data["content"].as_str()),
                    content
                );
            }
        }

        let destroy = MemoryMutation {
            id: "e1".into(),
            revision: "2".into(),
            client_mutation_id: "m4".into(),
            change: MemoryChange::Delete,
        };
        winner.memory().enqueue(destroy).unwrap();
        transcript.negotiate();
        transcript.page(Some("before-delete"), "before-delete", vec![], false);
        transcript.case(&cases[4], cases[4]["request"].clone());
        transcript.exchange(
            json!({"op":"pull","cursor":"before-delete","limit":50}),
            503,
            json!({"error":"internal_server_error"}),
        );
        assert!(winner.memory().sync().is_err());
        assert_eq!(winner.cursor().as_deref(), Some("before-delete"));
        assert!(
            winner
                .reopened()
                .memory_revision_history(&e1, 10)
                .unwrap()
                .is_empty()
        );
        transcript.negotiate();
        transcript.page(Some("before-delete"), "c3", vec![fence.clone()], false);
        winner.memory().sync().unwrap();

        let raced = || {
            replacement(&json!({
                "id": "e1", "revision": "2", "client_mutation_id": "m-raced",
                "data": {"content": "offline draft"},
            }))
        };
        let at = "2027-02-15T00:00:00Z".parse().unwrap();
        assert!(
            stale
                .reopened()
                .memory_revision_at(&e1, at)
                .unwrap()
                .is_some()
        );
        stale.memory().enqueue(raced()).unwrap();
        transcript.negotiate();
        transcript.page(Some("before-delete"), "before-delete", vec![], false);
        transcript.exchange(
            serde_json::to_value(raced()).unwrap(),
            410,
            json!({"error":"entry_deleted"}),
        );
        transcript.exchange(
            json!({"op":"pull","cursor":"before-delete","limit":50}),
            503,
            json!({"error":"internal_server_error"}),
        );
        assert!(stale.memory().sync().is_err());
        assert_eq!(stale.cursor().as_deref(), Some("before-delete"));
        let store = stale.reopened();
        assert!(store.memory_revision_at(&e1, at).unwrap().is_none());
        assert!(store.memory_revision_history(&e1, 10).unwrap().is_empty());
        assert!(
            store
                .memory_revision_history(&linked, 10)
                .unwrap()
                .iter()
                .all(|row| row.snapshot.source_ids.is_empty())
        );
        assert_eq!(
            store.memory_revision_history(&private, 10).unwrap().len(),
            1
        );
        assert!(stale.memory().drafts().unwrap().is_empty());
        assert!(stale.memory().enqueue(raced()).is_err());
        let stale_revision = serde_json::from_value(accepted.clone()).unwrap();
        assert!(matches!(
            store.accept_memory_revision(&e1, &stale_revision),
            Err(cas_store::StoreError::MemoryRevisionConflict {
                current_revision: None
            })
        ));
        let db = rusqlite::Connection::open(stale.root.join("cas.db")).unwrap();
        let server_revisions: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM memory_revisions WHERE team_id = ?1 AND entry_id = 'e1'",
                [TEAM],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(server_revisions, 0);
        drop(store);

        transcript.negotiate();
        transcript.page(
            Some("before-delete"),
            "catch-up",
            vec![accepted.clone(), link2.clone()],
            false,
        );
        stale.memory().sync().unwrap();
        assert!(
            stale
                .reopened()
                .memory_revision_history(&e1, 10)
                .unwrap()
                .is_empty()
        );
        transcript.negotiate();
        transcript.page(Some("catch-up"), "c3", vec![fence.clone()], false);
        stale.memory().sync().unwrap();
        let tombstone: (i64, bool) = db.query_row(
            "SELECT revision, snapshot IS NULL FROM memory_revisions WHERE team_id = ?1 AND entry_id = 'e1'",
            [TEAM], |row| Ok((row.get(0)?, row.get(1)?)),
        ).unwrap();
        assert_eq!(tombstone, (3, true));

        let fresh = Replica::new(&server.uri(), TOKEN);
        link1["source_ids"] = json!([]);
        link2["source_ids"] = json!([]);
        transcript.negotiate();
        transcript.page(
            None,
            "c3",
            vec![link1, schedule1, link2, schedule2, backdate, fence.clone()],
            false,
        );
        assert_eq!(fresh.daemon_sync().pulled_entries, 6);
        for client in [winner, stale, &fresh] {
            let store = client.reopened();
            assert!(store.memory_revision_history(&e1, 10).unwrap().is_empty());
            assert_eq!(store.memory_revision_history(&linked, 10).unwrap().len(), 2);
            assert_eq!(
                store.memory_revision_history(&linked, 10).unwrap(),
                fresh
                    .reopened()
                    .memory_revision_history(&linked, 10)
                    .unwrap()
            );
            assert!(
                store
                    .memory_revision_history(&linked, 10)
                    .unwrap()
                    .iter()
                    .all(|row| row.snapshot.source_ids.is_empty())
            );
        }

        let mut stranded = red();
        stranded.id = "e3".into();
        stale.memory().enqueue(stranded).unwrap();
        transcript.negotiate();
        transcript.case(&cases[6], json!({"op":"pull","cursor":"c3","limit":50}));
        assert_eq!(stale.daemon_sync().errors.len(), 1);
        assert!(stale.memory().drafts().is_err());
        assert!(stale.cursor().is_none());
        let db = rusqlite::Connection::open(stale.root.join("cas.db")).unwrap();
        let drafts: i64 = db
            .query_row("SELECT COUNT(*) FROM memory_sync_drafts", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(drafts, 0);
        assert!(
            stale
                .reopened()
                .memory_revision_history(&linked, 10)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            stale
                .reopened()
                .memory_revision_history(&private, 10)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            winner
                .reopened()
                .memory_revision_history(&linked, 10)
                .unwrap()
                .len(),
            2
        );

        let before = server.received_requests().await.unwrap().len();
        transcript.exchange(json!({"op":"negotiate"}), 200, json!({"protected":false}));
        assert_eq!(stale.daemon_sync().errors.len(), 1);
        let requests = server.received_requests().await.unwrap();
        assert!(requests[before..].iter().all(|request| {
            matches!(request.url.path(), "/api/me" | MEMORY_PATH)
        }), "downgrade sent a legacy request");
        transcript.complete();
    }
}

#[tokio::test]
async fn cas_5206_mcp_account_denial_revokes_cached_memory() {
    use crate::mcp::tools::CasService;

    let _env = TestEnvGuard::temp_home();
    let server = MockServer::start().await;
    let auth = format!("Bearer {TOKEN}");
    let account_failures = [503, 401];
    for status in account_failures {
        Mock::given(method("GET"))
            .and(path("/api/me"))
            .and(header("Authorization", auth.as_str()))
            .respond_with(ResponseTemplate::new(status))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/api/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"user_id": VIEWER})))
        .expect(2)
        .mount(&server)
        .await;
    let transcript = Transcript::default();
    Mock::given(method("POST"))
        .and(path(MEMORY_PATH))
        .respond_with(transcript.clone())
        .mount(&server)
        .await;

    let (fixture, first) = seed();
    let second = fixture["cases"][3]["response"]["entry_versions"][0].clone();
    let records = [
        (first, "2025-01-01T00:00:00Z"),
        (second, "2025-02-01T00:00:00Z"),
    ]
    .map(|(mut record, at)| {
        record["recorded_at"] = json!(at);
        record["valid_from"] = record["recorded_at"].clone();
        record["valid_until"] = Value::Null;
        serde_json::from_value::<WireRecord>(record)
            .unwrap()
            .into_record()
            .unwrap()
    });
    let endpoint = server.uri();
    let replica = |token| {
        let client = Replica::new(&endpoint, token);
        let memory = client.memory();
        let state = memory
            .store
            .record_memory_scope_access(&memory.scope, None, true)
            .unwrap();
        memory
            .store
            .apply_memory_sync_page(&memory.scope, &state, &records, "c2")
            .unwrap();
        drop(memory);
        client
    };
    let client = replica(TOKEN);
    let control = replica("authorized-client-token");
    client
        .memory()
        .enqueue(replacement(&fixture["cases"][2]["request"]))
        .unwrap();
    let service = |client: &Replica| {
        CasService::new(
            client.core(),
            #[cfg(feature = "mcp-proxy")]
            None,
        )
    };
    let req = |action| {
        Parameters(
            serde_json::from_value(json!({
                "action": action, "id": "e1", "team_id": TEAM,
            }))
            .unwrap(),
        )
    };
    let denied = service(&client);
    let visible = denied.memory(req("get")).await.unwrap();
    assert!(visible.content[0].as_text().unwrap().text.contains("blue"));
    let visible = denied.memory(req("list")).await.unwrap();
    assert!(visible.content[0].as_text().unwrap().text.contains("blue"));

    for status in account_failures {
        let before = server.received_requests().await.unwrap().len();
        denied
            .memory(req("history"))
            .await
            .expect_err("account check must fail");
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), before + 1);
        assert_eq!(requests[before].url.path(), "/api/me");
        if status == 503 {
            assert!(denied.memory(req("get")).await.is_ok());
            assert_eq!(client.cursor().as_deref(), Some("c2"));
            assert_eq!(client.memory().drafts().unwrap().len(), 1);
        }
    }

    drop(denied);
    let reopened = service(&client);
    let get_error = reopened
        .memory(req("get"))
        .await
        .expect_err("revoked revision is visible");
    assert_eq!(get_error.code, rmcp::model::ErrorCode::INVALID_PARAMS);
    let listed = reopened.memory(req("list")).await.unwrap();
    let recall = listed.content[0].as_text().unwrap().text.as_str();
    assert!(!recall.contains("green") && !recall.contains("blue"));
    let cache: (bool, Option<String>, i64, i64) =
        rusqlite::Connection::open(client.root.join("cas.db"))
            .unwrap()
            .query_row(
                "SELECT authorized, cursor, (SELECT count(*) FROM memory_revisions),
                    (SELECT count(*) FROM memory_sync_drafts)
             FROM memory_sync_scopes
             WHERE owner_id = '' AND project_canonical_id = ?1 AND team_id = ?2",
                [PROJECT, TEAM],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
    assert_eq!(cache, (false, None, 0, 0));

    transcript.negotiate();
    transcript.page(None, "empty", vec![], false);
    let reopened_history = reopened.memory(req("history")).await.unwrap();
    assert_eq!(
        reopened_history.structured_content.unwrap()["revisions"],
        json!([])
    );

    transcript.negotiate();
    transcript.page(Some("c2"), "c2", vec![], false);
    let control_history = service(&control).memory(req("history")).await.unwrap();
    let control_history = control_history.structured_content.unwrap();
    assert_eq!(control_history["revisions"][0]["content"], "blue");
    assert_eq!(control_history["revisions"][1]["content"], "green");
    transcript.complete();
}

#[tokio::test]
async fn cas_6a4b_revoked_team_projection_stays_hidden_on_reopen() {
    use cas_core::memory::handoff;
    use cas_types::{Agent, AgentRole, Entry, Scope};

    let _env = TestEnvGuard::temp_home();
    let client = Replica::new("http://127.0.0.1:9", TOKEN);
    let memory = client.memory();
    let store = client.reopened();
    let state = store.record_memory_scope_access(&memory.scope, None, true).unwrap();
    let (fixture, seed) = seed();
    let team = identity("e1", VIEWER, Some(TEAM));
    for record in [seed, fixture["cases"][3]["response"]["entry_versions"][0].clone()] {
        store.accept_memory_revision(&team, &serde_json::from_value(record).unwrap()).unwrap();
    }
    let mut projection = cas_types::Entry::new("e1".into(), "revoked projection marker".into());
    projection.title = Some("revoked projection marker".into());
    projection.tags = vec!["revoked-projection".into()];
    projection.team_id = Some(TEAM.into());
    let mut personal = cas_types::Entry::new("private".into(), "surviving personal marker".into());
    personal.share = Some(cas_types::ShareScope::Private);
    let index = client.core().open_search_index().unwrap();
    for entry in [&mut projection, &mut personal] {
        entry.helpful_count = 3;
        store.add(entry).unwrap();
        index.index_entry(entry).unwrap();
    }
    let mut author = Agent::new_with_role(
        "handoff-author".into(),
        "author".into(),
        AgentRole::Supervisor,
    );
    author.machine_id = Some("fixture-machine".into());
    crate::store::open_agent_store(&client.root)
        .unwrap()
        .register(&author)
        .unwrap();
    let mut hidden_handoff = Entry::new("revoked-team-handoff".into(), "Retained team handoff".into());
    hidden_handoff.team_id = Some(TEAM.into());
    hidden_handoff.tags = vec!["handoff".into(), "role:supervisor".into()];
    handoff::HandoffLineage::for_agent(&author).stamp(&mut hidden_handoff);
    store.add(&hidden_handoff).unwrap();
    let mut global_handoff = hidden_handoff.clone();
    global_handoff.id = "global-handoff".into();
    global_handoff.scope = Scope::Global;
    global_handoff.team_id = None;
    store.add(&global_handoff).unwrap();
    store.record_memory_scope_access(&memory.scope, Some(&state), false).unwrap();
    drop(store);
    drop(memory);
    drop(index);

    let core = client.core();
    let get = |id: &str| Parameters(crate::mcp::tools::IdRequest { id: id.into() });
    let revoked = core.cas_get(get("e1")).await;
    assert!(core.cas_get(get(&hidden_handoff.id)).await.is_err());
    let private = core.cas_get(get("private")).await.unwrap();
    let list = core.cas_list(Parameters(serde_json::from_value(json!({"scope":"all"})).unwrap())).await.unwrap();
    let search = core.cas_search(Parameters(serde_json::from_value(json!({
        "query":"marker", "doc_type":"entry",
    })).unwrap())).await.unwrap();
    let service = crate::mcp::tools::CasService::new(
        core,
        #[cfg(feature = "mcp-proxy")]
        None,
    );
    let recent = service
        .memory(Parameters(
            serde_json::from_value(json!({"action": "recent", "limit": 10})).unwrap(),
        ))
        .await
        .unwrap();
    let context = crate::hooks::build_context(
        &cas_core::hooks::HookInput { cwd: client._temp.path().display().to_string(), ..Default::default() },
        20, &client.root,
    ).unwrap();

    assert!(revoked.is_err(), "revoked ID returned {revoked:?}");
    assert!(private.content[0].as_text().unwrap().text.contains(&personal.content));
    for output in [
        list.content[0].as_text().unwrap().text.as_str(),
        search.content[0].as_text().unwrap().text.as_str(),
        recent.content[0].as_text().unwrap().text.as_str(),
        &context,
    ] {
        assert!(output.contains(&personal.content), "personal marker missing: {output}");
        assert!(!output.contains(&projection.content), "revoked projection exposed: {output}");
    }
    let store = client.reopened();
    assert!(store.memory_revision_history(&team, 10).unwrap().is_empty());
    let before = serde_json::to_value(store.get(&projection.id).unwrap()).unwrap();
    let request = json!({
        "action": "remember", "personal": true, "entry_type": "preference",
        "content": projection.content, "title": projection.title, "tags": "revoked-projection",
    });
    let params = || Parameters(serde_json::from_value(request.clone()).unwrap());
    let saved = service.memory(params()).await.unwrap();
    assert_eq!(saved.is_error, Some(false), "{saved:?}");
    let created = saved.structured_content.unwrap();
    assert_eq!(created["status"], "created");
    let saved_id = created["slug"].as_str().unwrap();
    assert_ne!(saved_id, projection.id);
    assert_eq!(created["related_memories"], json!([]));
    assert_eq!(created["refresh_recommended"], false);
    let personal_save = store.get(saved_id).unwrap();
    assert!(personal_save.team_id.is_none());
    assert_eq!(personal_save.tags, ["revoked-projection"]);
    assert_eq!(
        serde_json::to_value(store.get(&projection.id).unwrap()).unwrap(),
        before
    );

    // A fresh reader sees the personal save. Only that visible ID may block a duplicate.
    drop(service);
    let core = client.core();
    core.set_agent_id_for_testing(author.id);
    let service = crate::mcp::tools::CasService::new(
        core,
        #[cfg(feature = "mcp-proxy")]
        None,
    );
    let duplicate = service.memory(params()).await.unwrap();
    assert_eq!(duplicate.is_error, Some(true));
    let blocked = duplicate.structured_content.unwrap();
    assert_eq!(blocked["status"], "blocked");
    assert_eq!(blocked["existing_slug"], saved_id);
    assert_eq!(blocked["other_high_scoring"], json!([]));

    let snapshot = |id: &str| {
        let entry = store.get(id).unwrap();
        (
            serde_json::to_vec(&entry).unwrap(),
            store.recent_timestamp(&entry).unwrap(),
        )
    };
    let hidden_before = snapshot(&hidden_handoff.id);
    let global_before = snapshot(&global_handoff.id);
    let save_handoff = |entry_type, tags| {
        service.memory(Parameters(
            serde_json::from_value(json!({
                "action": "remember", "personal": true, "entry_type": entry_type, "tags": tags,
                "content": "Continue the synthetic project handoff",
            }))
            .unwrap(),
        ))
    };
    let check_handoff = |saved: &rmcp::model::CallToolResult, superseded: Option<&str>| {
        assert_eq!(saved.is_error, Some(false), "{saved:?}");
        let created = saved.structured_content.as_ref().unwrap();
        assert_eq!(created["status"], "created");
        assert_eq!(created["related_memories"], json!([]));
        let output = serde_json::to_string(saved).unwrap();
        assert!(!output.contains(&hidden_handoff.id), "{output}");
        let text = &saved.content[0].as_text().unwrap().text;
        assert_eq!(
            text.lines()
                .find_map(|line| line.strip_prefix("Superseded (kept as history): ")),
            superseded,
        );
        assert_eq!(snapshot(&hidden_handoff.id), hidden_before);
        assert_eq!(snapshot(&global_handoff.id), global_before);
        let id = created["slug"].as_str().unwrap();
        assert!(store.get(id).unwrap().team_id.is_none());
        id.to_owned()
    };

    // A tagged preference is recallable as personal in this team-linked project.
    let first = save_handoff("preference", "handoff,role:supervisor")
        .await
        .unwrap();
    let first_id = check_handoff(&first, None);
    let visible = client.core().cas_get(get(&first_id)).await.unwrap();
    assert!(
        visible.content[0]
            .as_text()
            .unwrap()
            .text
            .contains("Continue the synthetic project handoff")
    );

    let second = save_handoff("handoff", "role:supervisor").await.unwrap();
    let second_id = check_handoff(&second, Some(&first_id));
    let historical = store.get(&first_id).unwrap();
    assert!(handoff::is_superseded(&historical));
    assert!(historical.tags.contains(&format!("superseded-by:{second_id}")));
}

/// Run after starting and resetting Cloud cas-29ce's disposable replay harness.
/// Set CAS_TEST_CLOUD_MEMORY_REPLAY_ENDPOINT, CAS_TEST_CLOUD_MEMORY_REPLAY_TOKEN_FILE (the path
/// returned by its credentials command), and CAS_TEST_CLOUD_MEMORY_REPLAY_HARNESS.
#[test]
#[ignore = "requires the disposable Cloud loopback replay harness"]
fn cas_bc76_two_client_memory_v1_loopback() {
    let _env = TestEnvGuard::temp_home();
    let endpoint = std::env::var("CAS_TEST_CLOUD_MEMORY_REPLAY_ENDPOINT").unwrap();
    let url = url::Url::parse(&endpoint).unwrap();
    assert_eq!(url.scheme(), "http");
    assert!(matches!(url.host(), Some(url::Host::Ipv4(host)) if host.is_loopback()));
    assert!(url.username().is_empty() && url.password().is_none());
    assert!(url.path() == "/" && url.query().is_none() && url.fragment().is_none());
    let port = url.port().expect("an explicit loopback port").to_string();
    let token_file = std::env::var_os("CAS_TEST_CLOUD_MEMORY_REPLAY_TOKEN_FILE").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&token_file).unwrap().permissions().mode() & 0o077,
            0
        );
    }
    let credentials = std::fs::read_to_string(token_file).unwrap();
    let token = |key: &str| {
        credentials
            .lines()
            .filter_map(|line| line.split_once('='))
            .find_map(|(name, token)| (name == key).then_some(token))
            .filter(|token| !token.is_empty())
            .expect("dedicated harness token present")
    };
    let winner = Replica::new(&endpoint, token("REPLAY_U1_TOKEN"));
    let stale = Replica::new(&endpoint, token("REPLAY_U1_TOKEN"));
    let coauthor = Replica::new(&endpoint, token("REPLAY_U2_TOKEN"));

    assert_eq!(
        winner.memory().sync().unwrap(),
        MemorySyncOutcome::Protected {
            pulled: 0,
            mutations: vec![],
        },
        "reset the disposable Cloud data between runs"
    );
    let (fixture, seed) = seed();
    let cases = fixture["cases"].as_array().unwrap();
    let e1 = identity("e1", VIEWER, Some(TEAM));
    let e2 = identity("e2", "u2", Some(TEAM));
    let personal = identity("e1", VIEWER, None);
    let seed_mutation = replacement(&json!({
        "id": "e1", "revision": "0", "client_mutation_id": "m1",
        "data": seed["data"], "valid_from": seed["valid_from"],
    }));
    winner.memory().enqueue(seed_mutation).unwrap();
    winner.memory().sync().unwrap();
    stale.memory().sync().unwrap();
    stale
        .reopened()
        .accept_memory_revision(&personal, &serde_json::from_value(seed).unwrap())
        .unwrap();

    winner
        .memory()
        .enqueue(replacement(&cases[1]["request"]))
        .unwrap();
    stale
        .memory()
        .enqueue(replacement(&cases[2]["request"]))
        .unwrap();
    let draft = winner.memory().drafts().unwrap().pop().unwrap();
    // Submit through the real route, then drop the acknowledgement before
    // settling the local draft. The restarted sync must reach the same receipt.
    let reply = winner.memory().post(&draft.payload).unwrap();
    assert_eq!(reply.status, 200);
    assert_eq!(reply.body, cases[1]["response"]);
    drop(reply);
    let conflict = MemoryMutationOutcome::Conflict {
        mutation_id: "m3".into(),
        current_revision: "2".into(),
    };
    assert!(
        matches!(stale.memory().sync().unwrap(), MemorySyncOutcome::Protected { mutations, .. }
        if mutations.as_slice() == std::slice::from_ref(&conflict))
    );
    let accepted = MemoryMutationOutcome::Accepted {
        mutation_id: "m2".into(),
        revision: "2".into(),
    };
    assert!(
        matches!(winner.memory().sync().unwrap(), MemorySyncOutcome::Protected { mutations, .. }
        if mutations.as_slice() == std::slice::from_ref(&accepted))
    );

    let other = coauthor.syncer.versioned_memory("u2", Some(TEAM)).unwrap();
    other.sync().unwrap();
    for (base, content) in [("0", "derived"), ("1", "updated derivation")] {
        other
            .enqueue(replacement(&json!({
                "id": "e2", "revision": base, "client_mutation_id": format!("u2-e2-{base}"),
                "data": { "content": content }, "source_ids": ["e1"],
            })))
            .unwrap();
        other.sync().unwrap();
    }

    winner
        .memory()
        .enqueue(replacement(&json!({
            "id": "e1", "revision": "2", "client_mutation_id": "m-backdate",
            "data": {"content": "yellow"},
            "valid_from": "2027-01-26T00:00:00Z", "valid_until": "2027-01-28T00:00:00Z",
        })))
        .unwrap();
    winner.memory().sync().unwrap();
    stale.memory().sync().unwrap();
    let winner_history = winner.reopened().memory_revision_history(&e1, 10).unwrap();
    assert_eq!(winner_history.len(), 3);
    assert_eq!(
        stale.reopened().memory_revision_history(&e1, 10).unwrap(),
        winner_history
    );
    for client in [&winner, &stale] {
        assert_eq!(
            client
                .reopened()
                .memory_revision_history(&e2, 10)
                .unwrap()
                .iter()
                .map(|fact| fact.snapshot.source_ids.clone())
                .collect::<Vec<_>>(),
            [vec!["e1".to_owned()], vec!["e1".to_owned()]]
        );
        for (at, expected) in [
            ("2027-01-25T00:00:00Z", Some("green")),
            ("2027-01-26T00:00:00Z", Some("yellow")),
            ("2027-01-28T00:00:00Z", None),
            ("2027-02-01T00:00:00Z", Some("blue")),
        ] {
            let value = client
                .reopened()
                .memory_revision_at(&e1, at.parse().unwrap())
                .unwrap();
            assert_eq!(
                value
                    .as_ref()
                    .and_then(|value| value.snapshot.data["content"].as_str()),
                expected
            );
        }
    }
    assert_eq!(winner.cursor(), stale.cursor());
    assert!(winner.cursor().is_some());

    winner
        .memory()
        .enqueue(MemoryMutation {
            id: "e1".into(),
            revision: "3".into(),
            client_mutation_id: "m-delete".into(),
            change: MemoryChange::Delete,
        })
        .unwrap();
    winner.memory().sync().unwrap();
    stale.memory().sync().unwrap();
    let fresh = Replica::new(&endpoint, token("REPLAY_U1_TOKEN"));
    fresh.memory().sync().unwrap();
    let fresh_history = fresh.reopened().memory_revision_history(&e2, 10).unwrap();
    assert_eq!(fresh_history.len(), 2);
    assert!(
        fresh_history
            .iter()
            .all(|fact| fact.snapshot.source_ids.is_empty())
    );
    for client in [&winner, &stale, &fresh] {
        assert!(
            client
                .reopened()
                .memory_revision_history(&e1, 10)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            client.reopened().memory_revision_history(&e2, 10).unwrap(),
            fresh_history
        );
        assert_eq!(client.cursor(), fresh.cursor());
    }

    stale
        .memory()
        .enqueue(replacement(&json!({
            "id": "stranded", "revision": "0", "client_mutation_id": "m-stranded",
            "data": {"content": "never replay"},
        })))
        .unwrap();
    let harness = std::env::var_os("CAS_TEST_CLOUD_MEMORY_REPLAY_HARNESS").unwrap();
    let revoke = std::process::Command::new(harness)
        .args(["revoke", &port])
        .output()
        .unwrap();
    assert!(revoke.status.success(), "loopback harness revoke failed");
    assert!(stale.memory().sync().is_err());
    assert!(stale.memory().drafts().is_err());
    assert!(stale.cursor().is_none());
    assert!(
        stale
            .reopened()
            .memory_revision_history(&e2, 10)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        stale
            .reopened()
            .memory_revision_history(&personal, 10)
            .unwrap()
            .len(),
        1
    );
}
