use std::path::PathBuf;
use std::sync::Arc;

use cas_store::MemoryIdentity;

use super::*;
use crate::cloud::{CloudConfig, CloudSyncerConfig, SyncQueue, set_canonical_id_in_config_toml};
use crate::store::init_cas_dir;
use crate::test_env_guard::TestEnvGuard;

pub(crate) const PROJECT: &str = "demo";
pub(crate) const TEAM: &str = "t1";
pub(crate) const VIEWER: &str = "u1";
pub(crate) const MEMORY_PATH: &str = super::MEMORY_PATH;

pub(crate) struct Replica {
    pub(crate) _temp: tempfile::TempDir,
    pub(crate) root: PathBuf,
    pub(crate) syncer: CloudSyncer,
}

impl Replica {
    pub(crate) fn new(endpoint: &str, token: &str) -> Self {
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

    pub(crate) fn memory(&self) -> VersionedMemorySync<'_> {
        self.syncer.versioned_memory(VIEWER, Some(TEAM)).unwrap()
    }

    pub(crate) fn seed_cached_revisions(&self, records: &[MemoryPageRecord]) {
        let memory = self.memory();
        let state = memory
            .store
            .record_memory_scope_access(&memory.scope, None, true)
            .unwrap();
        memory
            .store
            .apply_memory_sync_page(&memory.scope, &state, records, "c2")
            .unwrap();
    }

    pub(crate) fn cached_revisions(first: Value, second: Value) -> [MemoryPageRecord; 2] {
        [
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
        })
    }

    pub(crate) fn daemon_sync(&self) -> super::super::SyncResult {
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

    pub(crate) fn reopened(&self) -> SqliteStore {
        SqliteStore::open(&self.root).unwrap()
    }

    pub(crate) fn cursor(&self) -> Option<String> {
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

pub(crate) fn replacement(request: &Value) -> MemoryMutation {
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

pub(crate) fn identity(id: &str, author: &str, team: Option<&str>) -> MemoryIdentity {
    MemoryIdentity {
        entry_id: id.into(),
        owner_id: author.into(),
        project_canonical_id: PROJECT.into(),
        team_id: team.map(str::to_owned),
    }
}

pub(crate) fn seed() -> (Value, Value) {
    let fixture: Value = serde_json::from_str(include_str!("wire-v1.json")).unwrap();
    let mut seed = fixture["seed"].clone();
    let fields = seed.as_object_mut().unwrap();
    fields.remove("cursor");
    fields.insert("recorded_at".into(), fields["valid_from"].clone());
    (fixture, seed)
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
