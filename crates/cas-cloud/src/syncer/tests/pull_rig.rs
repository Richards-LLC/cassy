use std::sync::Arc;

use crate::SyncQueue;
use crate::store::TaskStore;
use crate::syncer::SyncResult;

/// Install `sql` on `conn` with a function `busy_once(name)`, which fails as a
/// busy database on its first call per name. Temporary triggers and views hold
/// it to one statement of one connection, which a held lock cannot do.
pub fn busy_once(conn: &rusqlite::Connection, sql: &str) {
    use rusqlite::{ffi, functions::FunctionFlags};
    let met = std::sync::Mutex::new(std::collections::HashSet::new());
    conn.create_scalar_function("busy_once", 1, FunctionFlags::SQLITE_UTF8, move |call| {
        if met.lock().unwrap().insert(call.get::<String>(0)?) {
            let busy = ffi::Error::new(ffi::SQLITE_BUSY);
            return Err(rusqlite::Error::SqliteFailure(busy, None));
        }
        Ok(false)
    })
    .unwrap();
    conn.execute_batch(sql).unwrap();
}

/// Pulls through the real HTTP route of either scope into a temporary store.
/// `bodies` answers the pulls in order; the last one repeats.
pub struct PullRig {
    _env: crate::test_env_guard::TestEnvGuard,
    _temp: tempfile::TempDir,
    _server: wiremock::MockServer,
    pub root: std::path::PathBuf,
    pub queue: Arc<SyncQueue>,
    pub syncer: crate::syncer::CloudSyncer,
    pub tasks: Arc<dyn TaskStore>,
    pub bodies: Arc<std::sync::Mutex<std::collections::VecDeque<serde_json::Value>>>,
    pub team: bool,
    /// Runs once, while Cloud is answering the next pull.
    pub during_pull: Arc<std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>>,
}

impl PullRig {
    pub const PROJECT: &str = "pull-rig";
    pub const TEAM: &str = "team-1";

    pub async fn new(team: bool, hooks: &'static dyn crate::syncer::pull::PullHooks) -> Self {
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        crate::set_canonical_id_in_config_toml(&root, Self::PROJECT).unwrap();
        let queue = Arc::new(SyncQueue::open(&root).unwrap());
        queue.init().unwrap();
        let bodies: Arc<std::sync::Mutex<std::collections::VecDeque<serde_json::Value>>> =
            Arc::default();
        let answers = Arc::clone(&bodies);
        let during_pull: Arc<std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>> = Arc::default();
        let during = Arc::clone(&during_pull);
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(move |request: &wiremock::Request| {
                if !request.url.path().ends_with("/sync/pull") {
                    return ResponseTemplate::new(404);
                }
                if let Some(step) = during.lock().unwrap().take() {
                    step();
                }
                let mut answers = answers.lock().unwrap();
                let body = if answers.len() > 1 {
                    answers.pop_front()
                } else {
                    answers.front().cloned()
                };
                ResponseTemplate::new(200).set_body_json(body.expect("no pull was expected"))
            })
            .mount(&server)
            .await;
        let syncer = crate::syncer::CloudSyncer::new_with_pull_hooks(
            Arc::clone(&queue),
            crate::CloudConfig {
                endpoint: server.uri(),
                token: Some("test-token".into()),
                ..Default::default()
            },
            crate::CloudSyncerConfig::default(),
            Some((Self::PROJECT.into(), &root)),
            hooks,
        );
        let tasks = crate::store::open_task_store_local(&root).unwrap();
        // These tables exist only once their store has been opened.
        crate::store::open_spec_store(&root).unwrap();
        crate::store::open_event_store(&root).unwrap();
        crate::store::open_prompt_store(&root).unwrap();
        crate::store::open_file_change_store(&root).unwrap();
        crate::store::open_commit_link_store(&root).unwrap();
        Self {
            _env,
            _temp: temp,
            _server: server,
            root,
            queue,
            syncer,
            tasks,
            bodies,
            team,
            during_pull,
        }
    }

    /// Accept every push of either scope whose base is `revision`; refuse the
    /// others as Cloud does. The accepted rows reach the returned list.
    pub async fn accept_pushes(&self, revision: Option<i64>) -> Arc<std::sync::Mutex<Vec<serde_json::Value>>> {
        use wiremock::{Mock, ResponseTemplate, matchers::method};
        let accepted: Arc<std::sync::Mutex<Vec<serde_json::Value>>> = Arc::default();
        let log = Arc::clone(&accepted);
        Mock::given(method("POST"))
            .respond_with(move |request: &wiremock::Request| {
                if !request.url.path().ends_with("/sync/push") {
                    return ResponseTemplate::new(404);
                }
                let body = crate::syncer::task_fixtures::decode_push_body(request);
                let mut synced = serde_json::Map::new();
                for kind in ["entries", "tasks", "rules", "skills"] {
                    let Some(rows) = body[kind].as_array().filter(|rows| !rows.is_empty()) else { continue };
                    let (mut taken, mut rejected, mut outcomes) = (serde_json::Map::new(), Vec::new(), Vec::new());
                    for row in rows {
                        let id = row["id"].as_str().unwrap();
                        // Rules and skills are pushed without a base.
                        let guarded = matches!(kind, "entries" | "tasks") && revision.is_some();
                        if guarded && crate::wire_revision(row) != revision {
                            rejected.push(serde_json::json!({"id": id, "reason": "revision_conflict",
                                "existing_canonical_id": Self::PROJECT, "current_revision": revision.unwrap().to_string()}));
                            outcomes.push(serde_json::json!({"id": id, "outcome": "rejected", "reason": "revision_conflict"}));
                        } else {
                            taken.insert(id.into(), serde_json::json!({
                                "revision": (revision.unwrap_or(0) + 1).to_string(), "canonical_id": Self::PROJECT}));
                            outcomes.push(serde_json::json!({"id": id, "outcome": "updated"}));
                            log.lock().unwrap().push(row.clone());
                        }
                    }
                    synced.insert(kind.into(), serde_json::json!({"inserted": 0, "updated": taken.len(),
                        "skipped": rejected.len(), "accepted": taken, "rejected": rejected, "rows": outcomes}));
                }
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"synced": synced}))
            })
            .mount(&self._server)
            .await;
        accepted
    }

    /// One ordinary sync, as the daemon runs it for a store linked to the team.
    pub fn sync(&mut self) -> SyncResult {
        use crate::store::*;
        self.syncer.cloud_config.team_id = Some(Self::TEAM.into());
        let root = &self.root;
        self.syncer.sync(
            &*open_store_local(root).unwrap(),
            &*self.tasks,
            &*open_rule_store_local(root).unwrap(),
            &*open_skill_store_local(root).unwrap(),
            &*open_spec_store(root).unwrap(),
            &*open_event_store(root).unwrap(),
            &*open_prompt_store(root).unwrap(),
            &*open_file_change_store(root).unwrap(),
            &*open_commit_link_store(root).unwrap(),
        ).unwrap()
    }

    pub fn push(&self) -> SyncResult {
        if self.team { self.syncer.push_team(Self::TEAM) } else { self.syncer.push() }.unwrap()
    }

    pub fn answer(&self, bodies: impl IntoIterator<Item = serde_json::Value>) {
        *self.bodies.lock().unwrap() = bodies.into_iter().collect();
    }

    /// A row this project owns, as Cloud sends it.
    pub fn owned(row: impl serde::Serialize) -> serde_json::Value {
        let mut row = serde_json::to_value(row).unwrap();
        row["project_id"] = serde_json::json!(Self::PROJECT);
        row["origin_project"] = serde_json::json!(Self::PROJECT);
        row
    }

    /// The configuration local edits are queued under in this scope.
    pub fn cloud_config(&self) -> Arc<crate::CloudConfig> {
        Arc::new(crate::CloudConfig {
            team_id: self.team.then(|| Self::TEAM.into()),
            team_only: self.team,
            ..Default::default()
        })
    }

    pub fn position_key(&self) -> String {
        if self.team {
            format!("last_team_pull_at_{}_{}", Self::TEAM, Self::PROJECT)
        } else {
            "last_pull_at".into()
        }
    }

    pub fn position(&self) -> Option<String> {
        self.queue.get_metadata(&self.position_key()).unwrap()
    }

    /// The query strings of the pulls sent so far.
    pub async fn pull_queries(&self) -> Vec<String> {
        let requests = self._server.received_requests().await.unwrap();
        requests
            .iter()
            .filter(|request| request.url.path().ends_with("/sync/pull"))
            .map(|request| request.url.query().unwrap_or_default().to_owned())
            .collect()
    }

    pub fn sql(&self, sql: &str) {
        rusqlite::Connection::open(self.root.join("cas.db"))
            .unwrap()
            .execute_batch(sql)
            .unwrap();
    }

    /// Make every write matching `event` (such as `INSERT ON rules`) fail.
    pub fn fail(&self, event: &str) {
        self.sql(&format!(
            "CREATE TRIGGER \"{event}\" BEFORE {event} BEGIN SELECT RAISE(ABORT, 'injected'); END;"
        ));
    }

    pub fn pull(&self) -> SyncResult {
        self.try_pull().unwrap()
    }

    /// Preview the next pull on a queue that cannot be written.
    pub fn preview(&self) -> crate::syncer::PullPreview {
        use crate::store::*;
        let root = &self.root;
        let syncer = crate::syncer::CloudSyncer::new_with_pull_hooks(
            Arc::new(SyncQueue::open_for_preview(root).unwrap()),
            self.syncer.cloud_config.clone(),
            self.syncer.config.clone(),
            Some((Self::PROJECT.into(), root)),
            &(),
        );
        syncer
            .preview_pull(self.team.then_some(Self::TEAM), &crate::syncer::PullStores {
                entries: &*open_store_local(root).unwrap(),
                tasks: &*self.tasks,
                rules: &*open_rule_store_local(root).unwrap(),
                skills: &*open_skill_store_local(root).unwrap(),
                specs: &*open_spec_store(root).unwrap(),
                prompts: &*open_prompt_store(root).unwrap(),
                file_changes: &*open_file_change_store(root).unwrap(),
                commit_links: &*open_commit_link_store(root).unwrap(),
            })
            .unwrap()
    }

    /// Every row of every table, to show that nothing was written.
    pub fn contents(&self) -> Vec<String> {
        let db = rusqlite::Connection::open(self.root.join("cas.db")).unwrap();
        let tables: Vec<String> = db
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let mut contents = Vec::new();
        for table in tables {
            let mut rows = db.prepare(&format!("SELECT * FROM \"{table}\"")).unwrap();
            let columns = rows.column_count();
            let mut rows = rows.query([]).unwrap();
            while let Some(row) = rows.next().unwrap() {
                let cells: Vec<_> = (0..columns).map(|i| row.get_ref(i).unwrap()).collect();
                contents.push(format!("{table}: {cells:?}"));
            }
        }
        contents
    }

    pub fn try_pull(&self) -> Result<SyncResult, crate::error::CasError> {
        use crate::store::*;
        let root = &self.root;
        let entries = open_store_local(root).unwrap();
        let (rules, skills) = (
            open_rule_store_local(root).unwrap(),
            open_skill_store_local(root).unwrap(),
        );
        if self.team {
            self.syncer.pull_team(
                Self::TEAM,
                Self::PROJECT,
                &*entries,
                &*self.tasks,
                &*rules,
                &*skills,
            )
        } else {
            self.syncer.pull(
                &*entries,
                &*self.tasks,
                &*rules,
                &*skills,
                &*open_spec_store(root).unwrap(),
                &*open_event_store(root).unwrap(),
                &*open_prompt_store(root).unwrap(),
                &*open_file_change_store(root).unwrap(),
                &*open_commit_link_store(root).unwrap(),
            )
        }
    }
}
