use std::sync::Arc;
use std::time::Duration;

use super::pull_rig::PullRig;
use super::team_task_fixture;
use crate::SyncQueue;
use crate::syncer::*;
use crate::types::TaskStatus;

/// cas-9b5d: one automatic daemon sync (`sync_with_sessions`) against a mock
/// cloud, for a store that is personal, team-linked, or team-only. Returns the
/// requests per endpoint, the queue and the sync result.
async fn cas_9b5d_daemon_sync(
    team_id: Option<&str>,
    team_only: bool,
) -> (
    std::collections::BTreeMap<&'static str, usize>,
    tempfile::TempDir,
    Arc<SyncQueue>,
    SyncResult,
) {
    use crate::{CloudConfig, EntityType, SyncOperation};
    use crate::store::{
        open_commit_link_store, open_event_store, open_file_change_store, open_prompt_store,
        open_rule_store_local, open_skill_store_local, open_spec_store, open_store_local,
        open_task_store_local,
    };
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/sync/push"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "tasks": {"inserted": 1, "updated": 0, "skipped": 0}
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(crate::syncer::pull::PULL_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": [], "tasks": [], "rules": [], "skills": [],
            "pulled_at": "2026-10-16T12:00:00Z",
        })))
        .mount(&server)
        .await;
    if let Some(team_id) = team_id {
        Mock::given(method("GET"))
            .and(path(format!("/api/teams/{team_id}/sync/pull")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "entries": [], "tasks": [], "rules": [], "skills": [],
                "task_dependencies": [],
                "pulled_at": "2026-10-16T12:00:00Z",
                "team_id": team_id,
                "status": "ok",
            })))
            .mount(&server)
            .await;
    }

    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    let store = open_store_local(temp.path()).unwrap();
    let task_store = open_task_store_local(temp.path()).unwrap();
    let rule_store = open_rule_store_local(temp.path()).unwrap();
    let skill_store = open_skill_store_local(temp.path()).unwrap();
    let spec_store = open_spec_store(temp.path()).unwrap();
    let event_store = open_event_store(temp.path()).unwrap();
    let prompt_store = open_prompt_store(temp.path()).unwrap();
    let file_change_store = open_file_change_store(temp.path()).unwrap();
    let commit_link_store = open_commit_link_store(temp.path()).unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    queue
        .enqueue(
            EntityType::Task,
            "personal-row",
            SyncOperation::Upsert,
            Some(r#"{"id":"personal-row","title":"personal-row","origin_project":"p"}"#),
        )
        .unwrap();
    // petra-stella-cloud's frozen personal watermark (cas-59d9 preflight).
    queue
        .set_metadata("last_pull_at", "2026-10-02T14:27:08.386Z")
        .unwrap();
    if let Some(team_id) = team_id {
        // gabber-studio's stuck team watermark (cas-59d9 preflight).
        queue
            .set_metadata(
                &format!("last_team_pull_at_{team_id}_p"),
                "2026-10-15T21:52:10.801Z",
            )
            .unwrap();
    }

    let syncer = CloudSyncer::new_for_project(
        queue.clone(),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".into()),
            team_id: team_id.map(str::to_string),
            team_only,
            ..Default::default()
        },
        CloudSyncerConfig::default(),
        "p".into(),
        temp.path(),
    );
    let result = syncer
        .sync_with_sessions(
            store.as_ref(),
            task_store.as_ref(),
            rule_store.as_ref(),
            skill_store.as_ref(),
            spec_store.as_ref(),
            event_store.as_ref(),
            prompt_store.as_ref(),
            file_change_store.as_ref(),
            commit_link_store.as_ref(),
            &[],
        )
        .unwrap();

    let mut calls = std::collections::BTreeMap::new();
    for request in server.received_requests().await.unwrap() {
        let key = match (request.method.as_str(), request.url.path()) {
            ("POST", "/api/sync/push") => "personal_push",
            ("GET", crate::syncer::pull::PULL_PATH) => "personal_pull",
            ("GET", p) if p.ends_with("/sync/pull") => "team_pull",
            ("POST", p) if p.ends_with("/sync/push") => "team_push",
            _ => "other",
        };
        *calls.entry(key).or_default() += 1;
    }
    (calls, temp, queue, result)
}

/// cas-9b5d: prowl's team-linked stores (team_id set, team_only off) pushed
/// personal rows the cloud refused as team_owned_project every daemon tick,
/// and never pulled team scope, so gabber-studio's team watermark stayed at
/// a manual sync from the day before. The daemon must follow cas-421e: team
/// scope only, personal rows left queued and untouched.
#[tokio::test]
async fn cas_9b5d_team_linked_daemon_sync_uses_team_scope_only() {
    let (calls, _temp, queue, result) = cas_9b5d_daemon_sync(Some("team-1"), false).await;

    assert_eq!(calls.get("personal_push"), None, "{calls:?}");
    assert_eq!(calls.get("personal_pull"), None, "{calls:?}");
    assert!(calls.get("team_pull").is_some_and(|n| *n >= 1), "{calls:?}");
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(
        queue
            .get_metadata("last_team_pull_at_team-1_p")
            .unwrap()
            .as_deref(),
        Some("2026-10-16T12:00:00Z"),
        "the team watermark advances"
    );
    assert_eq!(
        queue.get_metadata("last_pull_at").unwrap().as_deref(),
        Some("2026-10-02T14:27:08.386Z"),
        "the personal watermark is untouched"
    );
    let rows = queue.list_all(10).unwrap();
    assert_eq!(rows.len(), 1, "the personal row stays queued");
    assert_eq!(rows[0].entity_id, "personal-row");
    assert_eq!(rows[0].team_id.as_deref().unwrap_or(""), "");
    assert_eq!(rows[0].retry_count, 0);
    assert_eq!(rows[0].last_error, None);
}

/// cas-9b5d control: team-only stores already synced in team scope.
#[tokio::test]
async fn cas_9b5d_team_only_daemon_sync_stays_team_scoped() {
    let (calls, _temp, queue, result) = cas_9b5d_daemon_sync(Some("team-1"), true).await;

    assert_eq!(calls.get("personal_push"), None, "{calls:?}");
    assert_eq!(calls.get("personal_pull"), None, "{calls:?}");
    assert!(calls.get("team_pull").is_some_and(|n| *n >= 1), "{calls:?}");
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(
        queue.personal_row_count().unwrap(),
        1,
        "team-only routing cannot erase unacknowledged personal transport"
    );
    assert_eq!(
        queue
            .get_metadata("last_team_pull_at_team-1_p")
            .unwrap()
            .as_deref(),
        Some("2026-10-16T12:00:00Z")
    );
}

/// cas-9b5d control: a personal store keeps its personal push and pull.
#[tokio::test]
async fn cas_9b5d_personal_daemon_sync_is_unchanged() {
    let (calls, _temp, queue, result) = cas_9b5d_daemon_sync(None, false).await;

    assert_eq!(calls.get("personal_push"), Some(&1), "{calls:?}");
    assert_eq!(calls.get("personal_pull"), Some(&1), "{calls:?}");
    assert_eq!(calls.get("team_pull"), None, "{calls:?}");
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(result.pushed_tasks, 1);
    assert!(queue.list_all(10).unwrap().is_empty());
    assert_eq!(
        queue.get_metadata("last_pull_at").unwrap().as_deref(),
        Some("2026-10-16T12:00:00Z")
    );
}

/// cas-581f: another process holding the write lock past the queue
/// connection's own busy wait failed the whole team pull on its first
/// occurrence ("database is locked") while the CLI exited 0. The pull retries.
#[tokio::test]
async fn team_pull_survives_a_write_lock_held_past_the_busy_wait_cas_581f() {
    use crate::{CloudConfig, CloudSyncer, CloudSyncerConfig};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (project, team) = ("busy-pull-project", "busy-pull-team");
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    std::fs::write(root.join("config.toml"), format!("[project]\ncanonical_id = \"{project}\"\n")).unwrap();
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    let queue = Arc::new(SyncQueue::open(&root).unwrap());
    queue.init().unwrap();

    // A foreign row is parked through the queue connection's write path.
    let foreign = team_task_fixture("cas-busy-foreign", TaskStatus::Open, "another-project", "another-project", chrono::Utc::now());
    let server = MockServer::start().await;
    Mock::given(method("GET")).and(path(format!("/api/teams/{team}/sync/pull")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "tasks": [foreign], "task_dependencies": [], "team_id": team,
            "pulled_at": "2026-11-22T23:00:00Z", "status": "ok"
        }))).mount(&server).await;
    let syncer = CloudSyncer::new_for_project(Arc::clone(&queue), CloudConfig {
        endpoint: server.uri(), token: Some("test-token".into()), ..Default::default()
    }, CloudSyncerConfig::default(), project.into(), &root);

    // Open every store first: opening one can write, and must not meet the lock.
    let (entries, rules, skills) = (
        crate::store::open_store_local(&root).unwrap(),
        crate::store::open_rule_store_local(&root).unwrap(),
        crate::store::open_skill_store_local(&root).unwrap(),
    );
    let holder = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    holder.execute_batch("BEGIN IMMEDIATE").unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(5_500));
        holder.execute_batch("COMMIT").unwrap();
    });

    let pulled = syncer.pull_team(team, project, &*entries, &*tasks, &*rules, &*skills);
    release.join().unwrap();

    let pulled = pulled.expect("a lock held past one busy wait must not fail the pull");
    assert!(pulled.errors.is_empty(), "{:?}", pulled.errors);
    assert!(queue.list_conflicts(10).unwrap().iter().any(|row| row.entity_id == "cas-busy-foreign"),
        "foreign row was not parked after the retry");
}

/// cas-4b3a2: a pulled row whose local write failed was an anonymous error, and
/// the saved position moved past it. The position still moves, and the error
/// must name the row.
async fn unsaved_pulled_rows_are_reported(team: bool) {
    use crate::store::{
        open_commit_link_store, open_event_store, open_file_change_store, open_prompt_store,
        open_rule_store_local, open_skill_store_local, open_spec_store, open_store_local,
        open_task_store_local,
    };
    use crate::types::{Entry, Rule, Skill};
    use crate::{CloudConfig, CloudSyncer, CloudSyncerConfig};
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const PROJECT: &str = "unsaved-rows";
    const TEAM: &str = "team-1";
    const PULLED_AT: &str = "2026-12-01T12:10:00Z";
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let owned = |mut row: serde_json::Value| {
        row["project_id"] = serde_json::json!(PROJECT);
        row["origin_project"] = serde_json::json!(PROJECT);
        row
    };
    let entry = owned(serde_json::to_value(Entry::new("mem-lost".into(), "memory".into())).unwrap());
    let rule = owned(serde_json::to_value(Rule::new("rule-901".into(), "rule".into())).unwrap());
    let skill = owned(serde_json::to_value(Skill::new("skill-lost".into(), "skill".into())).unwrap());
    let task = |id: &str| team_task_fixture(id, TaskStatus::Open, PROJECT, PROJECT, chrono::Utc::now());
    let (lost_task, good_task) = (task("cas-lost"), task("cas-good"));
    let lost = [&entry, &lost_task, &rule, &skill].map(|row| row["id"].as_str().unwrap().to_owned());

    // Cloud sends the rows to a pull without `since`, and nothing after that.
    let server = MockServer::start().await;
    Mock::given(method("GET")).respond_with(move |request: &wiremock::Request| {
        if !request.url.path().ends_with("/sync/pull") {
            return ResponseTemplate::new(404);
        }
        let mut body = serde_json::json!({ "team_id": TEAM, "status": "ok", "pulled_at": PULLED_AT });
        if !request.url.query_pairs().any(|(key, _)| key == "since") {
            body["entries"] = serde_json::json!([entry]);
            body["tasks"] = serde_json::json!([lost_task, good_task]);
            body["rules"] = serde_json::json!([rule]);
            body["skills"] = serde_json::json!([skill]);
        }
        ResponseTemplate::new(200).set_body_json(body)
    }).mount(&server).await;

    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    std::fs::write(root.join("config.toml"), format!("[project]\ncanonical_id = \"{PROJECT}\"\n")).unwrap();
    let queue = Arc::new(SyncQueue::open(&root).unwrap());
    queue.init().unwrap();
    let syncer = CloudSyncer::new_for_project(Arc::clone(&queue), CloudConfig {
        endpoint: server.uri(), token: Some("test-token".into()), ..Default::default()
    }, CloudSyncerConfig::default(), PROJECT.into(), &root);
    let (entries, tasks) = (open_store_local(&root).unwrap(), open_task_store_local(&root).unwrap());
    let (rules, skills) = (open_rule_store_local(&root).unwrap(), open_skill_store_local(&root).unwrap());
    let pull = || if team {
        syncer.pull_team(TEAM, PROJECT, &*entries, &*tasks, &*rules, &*skills)
    } else {
        syncer.pull(&*entries, &*tasks, &*rules, &*skills,
            &*open_spec_store(&root).unwrap(), &*open_event_store(&root).unwrap(),
            &*open_prompt_store(&root).unwrap(), &*open_file_change_store(&root).unwrap(),
            &*open_commit_link_store(&root).unwrap())
    }.unwrap();
    let key = if team { format!("last_team_pull_at_{TEAM}_{PROJECT}") } else { "last_pull_at".into() };
    let faults = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    for (table, id) in [("entries", "mem-lost"), ("tasks", "cas-lost"), ("rules", "rule-901"), ("skills", "skill-lost")] {
        faults.execute_batch(&format!(
            "CREATE TRIGGER fault_{table} BEFORE INSERT ON {table} WHEN NEW.id = '{id}'
             BEGIN SELECT RAISE(ABORT, 'injected'); END;"
        )).unwrap();
    }

    let reported = pull().errors;
    for id in &lost {
        assert_eq!(reported.iter().filter(|line| line.contains(id.as_str())).count(), 1, "{id}: {reported:?}");
    }
    assert!(tasks.get("cas-good").is_ok(), "a failed row must not hold back the others");
    assert_eq!(queue.get_metadata(&key).unwrap().as_deref(), Some(PULLED_AT));
    assert!(queue.list_conflicts(1).unwrap().is_empty(), "a failed row must not displace journaled edits");

    // The advice asks for every row again; that must bring the rows back.
    for table in ["entries", "tasks", "rules", "skills"] {
        faults.execute_batch(&format!("DROP TRIGGER fault_{table};")).unwrap();
    }
    assert_eq!(pull().errors, Vec::<String>::new());
    assert!(tasks.get("cas-lost").is_err(), "an incremental pull does not retry the row");
    queue.delete_metadata(&key).unwrap();
    assert_eq!(pull().errors, Vec::<String>::new());
    assert!(entries.get("mem-lost").is_ok() && tasks.get("cas-lost").is_ok());
    assert!(rules.get("rule-901").is_ok() && skills.get("skill-lost").is_ok());
}

#[tokio::test]
async fn personal_pull_reports_unsaved_rows_cas_4b3a2() {
    unsaved_pulled_rows_are_reported(false).await;
}

#[tokio::test]
async fn team_pull_reports_unsaved_rows_cas_4b3a2() {
    unsaved_pulled_rows_are_reported(true).await;
}

/// Host proof hooks: `[PROOF]` in a pulled task's notes is a published proof.
struct ProofHooks;
impl pull::PullHooks for ProofHooks {
    fn take_task_proofs(&self, task: &mut crate::types::Task) -> pull::TaskProofs {
        let published = task.notes.contains("[PROOF]").then(|| "[PROOF]".to_string());
        task.notes = task.notes.replace("[PROOF]", "");
        pull::TaskProofs { published: published.into_iter().collect(), qa_receipts: Vec::new() }
    }
}

const PULLED_AT: &str = "2026-12-01T01:00:00Z";

/// Exactly one reported error names `id`.
fn assert_named(result: &SyncResult, id: &str) {
    let named = result.errors.iter().filter(|line| line.contains(id)).count();
    assert_eq!(named, 1, "{id}: {:?}", result.errors);
}

/// cas-625f: a proof that could not be restored was reported without a way
/// back. The error names the task, and the advised `--full` restores it.
#[tokio::test]
async fn a_failed_proof_restore_is_named_and_full_recovers_it() {
    for team in [false, true] {
        let rig = PullRig::new(team, &ProofHooks).await;
        let mut task = team_task_fixture("cas-proof", TaskStatus::Open, PullRig::PROJECT, PullRig::PROJECT, chrono::Utc::now());
        task["notes"] = serde_json::json!("[PROOF]");
        rig.answer([serde_json::json!({"tasks": [task], "pulled_at": PULLED_AT})]);
        rig.fail("UPDATE OF notes ON tasks");
        let result = rig.pull();
        assert_named(&result, "cas-proof");
        assert!(result.errors[0].contains("cas cloud pull --full"), "{:?}", result.errors);
        rig.sql("DROP TRIGGER \"UPDATE OF notes ON tasks\";");
        rig.queue.delete_metadata(&rig.position_key()).unwrap();
        assert_eq!(rig.pull().errors, Vec::<String>::new());
        assert!(rig.tasks.get("cas-proof").unwrap().notes.contains("[PROOF]"), "team={team}");
    }
}

/// cas-625f: a local task under the project's legacy bare name is the same
/// owner as Cloud's remote spelling, but its proof was dropped in silence.
#[tokio::test]
async fn a_proof_survives_an_alias_spelling_of_the_project() {
    for team in [false, true] {
        let rig = PullRig::new(team, &ProofHooks).await;
        let mut local = crate::types::Task::new("cas-proof".into(), "task cas-proof".into());
        local.origin_project = Some(PullRig::PROJECT.into());
        local.updated_at = chrono::Utc::now() + chrono::Duration::hours(1);
        rig.tasks.add(&local).unwrap();
        let alias = format!("github.com/org/{}", PullRig::PROJECT);
        let mut task = team_task_fixture("cas-proof", TaskStatus::Open, PullRig::PROJECT, &alias, chrono::Utc::now());
        task["notes"] = serde_json::json!("[PROOF]");
        rig.answer([serde_json::json!({"tasks": [task], "pulled_at": PULLED_AT})]);
        assert_eq!(rig.pull().errors, Vec::<String>::new());
        assert!(rig.tasks.get("cas-proof").unwrap().notes.contains("[PROOF]"), "team={team}");
    }
}

/// cas-625f: recovering a rejected team entry runs after the position is
/// saved. Its failure replaced the whole result, so a lost row went unnamed.
#[tokio::test]
async fn a_late_team_failure_keeps_the_errors_already_collected() {
    use crate::types::Entry;
    use crate::{EntityType, SyncOperation};
    let rig = PullRig::new(true, &()).await;
    let stuck = serde_json::to_string(&Entry::new("mem-stuck".into(), "local".into())).unwrap();
    rig.queue.enqueue_for_team(EntityType::Entry, "mem-stuck", SyncOperation::Upsert, Some(&stuck), PullRig::TEAM).unwrap();
    rig.sql("UPDATE sync_queue SET last_reason = 'revision_conflict';");
    rig.fail("INSERT ON entries");
    rig.fail("UPDATE ON sync_queue");
    let lost = PullRig::owned(Entry::new("mem-lost".into(), "cloud".into()));
    rig.answer([
        serde_json::json!({"entries": [lost], "pulled_at": PULLED_AT}),
        serde_json::json!({"entries": []}),
    ]);
    let result = rig.pull();
    assert_eq!(rig.position().as_deref(), Some(PULLED_AT));
    assert_named(&result, "mem-lost");
    assert_eq!(result.errors.len(), 2, "the late failure is reported too: {:?}", result.errors);
}

/// cas-625f: one rejected team entry whose revision could not be read stopped
/// the recovery of the others, and the error did not say which entry it was.
#[tokio::test]
async fn an_unreadable_revision_does_not_stop_the_other_rejected_entries() {
    use crate::types::Entry;
    use crate::{EntityType, SyncOperation};
    let rig = PullRig::new(true, &()).await;
    let mut rows = Vec::new();
    for id in ["mem-stuck", "mem-next"] {
        let local = serde_json::to_string(&Entry::new(id.into(), "local".into())).unwrap();
        rig.queue.enqueue_for_team(EntityType::Entry, id, SyncOperation::Upsert, Some(&local), PullRig::TEAM).unwrap();
        let mut row = PullRig::owned(Entry::new(id.into(), "cloud".into()));
        row["revision"] = serde_json::json!("8");
        rows.push(row);
    }
    rig.queue.record_revision(EntityType::Entry, "mem-stuck", 7).unwrap();
    rig.sql("UPDATE sync_queue SET last_reason = 'revision_conflict'; \
             UPDATE sync_revisions SET revision = 'unreadable';");
    rig.answer([
        serde_json::json!({"entries": [], "pulled_at": PULLED_AT}),
        serde_json::json!({"entries": rows}),
    ]);
    let result = rig.pull();
    assert!(
        result.errors.iter().any(|line| line.starts_with("Entry error: mem-stuck:")),
        "{:?}",
        result.errors
    );
    let entries = crate::store::open_store_local(&rig.root).unwrap();
    assert!(entries.get("mem-stuck").is_err());
    assert_eq!(entries.get("mem-next").unwrap().content, "cloud");
}

/// cas-625f: a position that could not be saved was reported as success.
#[tokio::test]
async fn an_unsaved_pull_position_is_reported() {
    for team in [false, true] {
        let rig = PullRig::new(team, &()).await;
        let entry = PullRig::owned(crate::types::Entry::new("mem-1".into(), "cloud".into()));
        rig.answer([serde_json::json!({"entries": [entry], "pulled_at": PULLED_AT})]);
        let event = format!("INSERT ON sync_metadata WHEN NEW.key = '{}'", rig.position_key());
        rig.fail(&event);
        let result = rig.pull();
        assert_eq!((result.pulled_entries, rig.position()), (1, None));
        assert_eq!(result.errors.len(), 1, "team={team}: {:?}", result.errors);
    }
}

/// cas-625f: an unreadable local revision counted as "none", so the clock let
/// an older Cloud revision replace a newer local row without a word.
#[tokio::test]
async fn an_unreadable_revision_names_the_row_and_writes_nothing() {
    use crate::EntityType;
    use crate::types::{Entry, Skill, Task};
    let old = chrono::Utc::now() - chrono::Duration::hours(2);
    let rig = PullRig::new(false, &()).await;
    let entries = crate::store::open_store_local(&rig.root).unwrap();
    let skills = crate::store::open_skill_store_local(&rig.root).unwrap();
    let mut skill = Skill::new("skill-1".into(), "local".into());
    skill.updated_at = old;
    skills.add(&skill).unwrap();
    let mut task = Task::new("cas-1".into(), "local".into());
    task.origin_project = Some(PullRig::PROJECT.into());
    task.updated_at = old;
    rig.tasks.add(&task).unwrap();
    let mut entry = Entry::new("mem-1".into(), "local".into());
    entry.created = old;
    entries.add(&entry).unwrap();
    for (kind, id) in [(EntityType::Skill, "skill-1"), (EntityType::Task, "cas-1"), (EntityType::Entry, "mem-1")] {
        rig.queue.record_revision(kind, id, 9).unwrap();
    }
    rig.sql("UPDATE sync_revisions SET revision = 'unreadable';");

    let newer = chrono::Utc::now() + chrono::Duration::hours(1);
    (skill.name, skill.updated_at) = ("cloud".into(), newer);
    (task.title, task.updated_at) = ("cloud".into(), newer);
    entry.content = "cloud".into();
    let cloud = |row: serde_json::Value| {
        let mut row = PullRig::owned(row);
        row["revision"] = serde_json::json!("8");
        row["updated_at"] = serde_json::json!(newer.to_rfc3339());
        row
    };
    rig.answer([serde_json::json!({
        "skills": [cloud(serde_json::to_value(&skill).unwrap())],
        "tasks": [cloud(serde_json::to_value(&task).unwrap())],
        "entries": [cloud(serde_json::to_value(&entry).unwrap())],
        "pulled_at": PULLED_AT,
    })]);
    let result = rig.pull();
    for id in ["skill-1", "cas-1", "mem-1"] {
        assert_named(&result, id);
    }
    assert_eq!(skills.get("skill-1").unwrap().name, "local");
    assert_eq!(rig.tasks.get("cas-1").unwrap().title, "local");
    assert_eq!(entries.get("mem-1").unwrap().content, "local");
}

/// cas-625f: a rule or skill was saved without its Cloud revision, silently.
#[tokio::test]
async fn an_unsaved_rule_or_skill_revision_is_reported() {
    use crate::types::{Rule, Skill};
    for team in [false, true] {
        let rig = PullRig::new(team, &()).await;
        let mut rule = PullRig::owned(Rule::new("rule-901".into(), "cloud".into()));
        let mut skill = PullRig::owned(Skill::new("skill-1".into(), "cloud".into()));
        rule["revision"] = serde_json::json!("4");
        skill["revision"] = serde_json::json!("4");
        rig.answer([serde_json::json!({"rules": [rule], "skills": [skill], "pulled_at": PULLED_AT})]);
        rig.fail("INSERT ON sync_revisions");
        let result = rig.pull();
        // Neither is saved without it (cas-0b93), and `--full` brings both back.
        assert_eq!((result.pulled_rules, result.pulled_skills), (0, 0));
        assert_named(&result, "rule-901");
        assert_named(&result, "skill-1");
        rig.sql("DROP TRIGGER \"INSERT ON sync_revisions\";");
        rig.queue.delete_metadata(&rig.position_key()).unwrap();
        let result = rig.pull();
        assert_eq!((result.pulled_rules, result.pulled_skills), (1, 1), "{:?}", result.errors);
        assert_eq!(rig.queue.revision(crate::EntityType::Rule, "rule-901").unwrap(), Some(4));
    }
}

/// cas-625f: these five kinds reported a failed write without saying which row.
#[tokio::test]
async fn personal_only_kinds_name_the_row_that_was_not_saved() {
    use crate::types::{ChangeType, CommitLink, FileChange, Prompt, Spec};
    let rig = PullRig::new(false, &()).await;
    for table in ["specs", "events", "prompts", "file_changes", "commit_links"] {
        rig.fail(&format!("INSERT ON {table}"));
    }
    let event = serde_json::json!({
        "id": 90210, "event_type": "task_created", "entity_type": "task", "entity_id": "cas-x",
        "summary": "s", "metadata": null, "created_at": PULLED_AT, "session_id": null,
    });
    let mut malformed = event.clone();
    malformed["id"] = serde_json::json!(90211);
    malformed["created_at"] = serde_json::json!("not a date");
    rig.answer([serde_json::json!({
        "specs": [PullRig::owned(Spec::new("spec-lost".into(), "s".into()))],
        "events": [PullRig::owned(event), PullRig::owned(malformed)],
        "prompts": [PullRig::owned(Prompt::new("prompt-lost".into(), "s".into(), "a".into(), "p".into()))],
        "file_changes": [PullRig::owned(FileChange::new("change-lost".into(), "s".into(), "a".into(),
            "r".into(), "f".into(), ChangeType::Modified, "t".into(), "h".into()))],
        "commit_links": [PullRig::owned(CommitLink::new("commit-lost".into(), "s".into(), "a".into(),
            "b".into(), "m".into(), Vec::new(), Vec::new(), "x".into()))],
        "pulled_at": PULLED_AT,
    })]);
    let result = rig.pull();
    for id in ["spec-lost", "90210", "90211", "prompt-lost", "change-lost", "commit-lost"] {
        assert_named(&result, id);
    }
    let event = result.errors.iter().find(|line| line.contains("90210")).unwrap();
    assert!(event.contains("second time") && event.contains("local edits"), "{event}");
}

/// cas-0b93: a pull that was already running saved its position after `--full`
/// or purge had cleared it, so the full pull asked only for newer rows.
#[tokio::test]
async fn a_running_pull_does_not_restore_a_cleared_position() {
    type Clear = fn(&SyncQueue, &str);
    let full: Clear = |queue, key| queue.delete_metadata(key).unwrap();
    // The call purge makes for every team scope.
    let purge: Clear = |queue, _| {
        assert_eq!(queue.delete_metadata_with_prefix("last_team_pull_at_").unwrap(), 1);
    };
    for (case, team, knowledge, clear) in [
        ("personal --full", false, false, full),
        ("team --full", true, false, full),
        ("team purge", true, false, purge),
        ("knowledge --full", false, true, full),
    ] {
        let rig = PullRig::new(team, &()).await;
        let key = if knowledge { "last_knowledge_pull_at".into() } else { rig.position_key() };
        let pages = cas_store::SqliteKnowledgeStore::open(&rig.root).unwrap();
        let pull = || {
            if knowledge {
                assert!(rig.syncer.pull_knowledge_pages(&pages).unwrap().errors.is_empty(), "{case}");
            } else {
                assert!(rig.pull().errors.is_empty(), "{case}");
            }
        };
        rig.queue.set_metadata(&key, "2026-12-01T00:00:00Z").unwrap();
        rig.answer([serde_json::json!({"pulled_at": PULLED_AT})]);
        let (queue, cleared) = (Arc::clone(&rig.queue), key.clone());
        *rig.during_pull.lock().unwrap() = Some(Box::new(move || clear(&queue, &cleared)));
        pull();
        assert_eq!(rig.queue.get_metadata(&key).unwrap(), None, "{case}");
        pull();
        let sent = rig.pull_queries().await;
        assert_eq!(
            sent.iter().map(|query| query.contains("since=")).collect::<Vec<_>>(),
            [true, false],
            "{case}: {sent:?}"
        );
    }
}

/// cas-0b93: a task whose revision could not be settled, or a memory whose
/// recovery could not be prepared, stopped the pull without naming the row.
#[tokio::test]
async fn a_row_that_cannot_be_settled_does_not_stop_the_pull() {
    use crate::types::{Entry, Task};
    let old = chrono::Utc::now() - chrono::Duration::hours(2);
    for team in [false, true] {
        let rig = PullRig::new(team, &()).await;
        let mut task = Task::new("cas-stuck".into(), "same".into());
        task.origin_project = Some(PullRig::PROJECT.into());
        task.updated_at = old;
        task.notes = "local note".into();
        rig.tasks.add(&task).unwrap();
        task.notes = "cloud note".into();
        let mut task = PullRig::owned(task);
        task["revision"] = serde_json::json!("8");

        // Two births under one legacy counter ID: the second needs a recovery ID.
        let entries = crate::store::open_store_local(&rig.root).unwrap();
        let mut held = Entry::new("2026-12-01-1".into(), "local".into());
        held.created = old;
        entries.add(&held).unwrap();
        let memory = PullRig::owned(Entry::new("2026-12-01-1".into(), "cloud".into()));
        let next = PullRig::owned(Entry::new("mem-next".into(), "cloud".into()));
        let mut later = Task::new("cas-later".into(), "cloud".into());
        later.origin_project = Some(PullRig::PROJECT.into());
        let [mut saved, mut rule] = [
            PullRig::owned(Task { id: "cas-revision".into(), ..later.clone() }),
            PullRig::owned(crate::types::Rule::new("rule-revision".into(), "cloud".into())),
        ];
        saved["revision"] = serde_json::json!("8");
        rule["revision"] = serde_json::json!("8");

        rig.answer([serde_json::json!({
            "entries": [memory, next],
            "tasks": [task, saved, PullRig::owned(later)],
            "rules": [rule],
            "pulled_at": PULLED_AT,
        })]);
        rig.fail("INSERT ON sync_revisions");
        rig.fail("UPDATE ON tasks WHEN NEW.id = 'cas-stuck'");
        rig.fail("INSERT ON sync_conflicts WHEN NEW.entity_id = '2026-12-01-1'");
        let result = rig.pull();
        for id in ["cas-stuck", "2026-12-01-1", "cas-revision", "rule-revision"] {
            assert_named(&result, id);
        }
        let back = result.errors.iter().filter(|line| line.contains("cas cloud pull --full"));
        assert_eq!(back.count(), 4, "{:?}", result.errors);
        assert_eq!(entries.get("mem-next").unwrap().content, "cloud", "team={team}");
        assert_eq!(rig.tasks.get("cas-later").unwrap().title, "cloud", "team={team}");
        assert_eq!(rig.position().as_deref(), Some(PULLED_AT));
    }
}

/// cas-0b93: a busy database was retried for a team entry only. A personal
/// entry or a dependency in either scope was reported and skipped, and the
/// position moved past it.
#[tokio::test]
async fn a_busy_database_repeats_the_pull_before_its_position_moves() {
    use crate::types::{Dependency, DependencyType, Entry, Event, EventEntityType, EventType, Task};
    const STARTED_AT: &str = "2026-12-01T00:00:00Z";
    for (team, edge) in [(false, false), (false, true), (true, true)] {
        let rig = PullRig::new(team, &()).await;
        for id in ["cas-a", "cas-b"] {
            let mut task = Task::new(id.into(), id.into());
            task.origin_project = Some(PullRig::PROJECT.into());
            rig.tasks.add(&task).unwrap();
        }
        let mut body = serde_json::json!({"pulled_at": PULLED_AT});
        if edge {
            let dependency =
                Dependency::new("cas-a".into(), "cas-b".into(), DependencyType::Blocks);
            body["task_dependencies"] = serde_json::json!([PullRig::owned(dependency)]);
        } else {
            body["entries"] =
                serde_json::json!([PullRig::owned(Entry::new("mem-busy".into(), "cloud".into()))]);
        }
        if !team {
            let event =
                Event::new(EventType::TaskCreated, EventEntityType::Task, "cas-a", "stored once");
            body["events"] = serde_json::json!([PullRig::owned(event)]);
        }
        rig.answer([body]);
        rig.queue.set_metadata(&rig.position_key(), STARTED_AT).unwrap();

        // The store gives up after about two seconds here instead of thirty.
        let db = rig.root.join("cas.db");
        let shared = cas_store::shared_db::shared_connection(&db).unwrap();
        shared.lock().unwrap().busy_timeout(Duration::from_millis(1)).unwrap();
        *rig.during_pull.lock().unwrap() = Some(Box::new(move || {
            let holder = rusqlite::Connection::open(db).unwrap();
            holder.execute_batch("BEGIN IMMEDIATE").unwrap();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(3_500));
                holder.execute_batch("COMMIT").unwrap();
            });
        }));
        let result = rig.pull();
        assert!(result.errors.is_empty(), "team={team} edge={edge}: {:?}", result.errors);
        if edge {
            assert_eq!(rig.tasks.list_dependencies(None).unwrap().len(), 1, "team={team}");
        } else {
            let entries = crate::store::open_store_local(&rig.root).unwrap();
            assert_eq!(entries.get("mem-busy").unwrap().content, "cloud");
        }
        // The dependency repair reads its own snapshot, which has no position.
        let mut sent = rig.pull_queries().await;
        sent.retain(|query| !query.contains("types="));
        assert!(sent.len() > 1, "team={team} edge={edge}: the lock was never met");
        assert!(sent.iter().all(|query| query.contains(STARTED_AT)), "{sent:?}");
        assert_eq!(rig.position().as_deref(), Some(PULLED_AT));
        let events = crate::store::open_event_store(&rig.root).unwrap();
        let copies = events.list_recent(50).unwrap();
        let copies = copies.iter().filter(|event| event.summary == "stored once").count();
        assert_eq!(copies, usize::from(!team));
    }
}

/// Restores a proof on its second call. The first meets a busy database.
struct BusyProof(std::sync::atomic::AtomicBool);
impl pull::PullHooks for BusyProof {
    fn restore_task_qa(
        &self,
        _: Option<&std::path::Path>,
        store: &dyn crate::store::TaskStore,
        _: &crate::types::Task,
        remote: &crate::types::Task,
        _: &[String],
    ) -> Result<(), crate::error::CasError> {
        if !self.0.swap(true, std::sync::atomic::Ordering::SeqCst) {
            let busy = rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY);
            return Err(rusqlite::Error::SqliteFailure(busy, None).into());
        }
        store.append_trusted_note(&remote.id, "[PROOF]")?;
        Ok(())
    }
}

/// cas-0b93: a busy database met after a row was written, or while a local row
/// was looked up, counted as a finished or a missing row. The position moved
/// and the revision, dependency, proof or rule text was lost.
#[tokio::test]
async fn a_busy_step_repeats_the_pull_before_its_position_moves() {
    use super::pull_rig::busy_once;
    use crate::EntityType;
    use crate::types::{Dependency, DependencyType, Entry, Rule, Task};
    for team in [false, true] {
        let hooks: &'static BusyProof = Box::leak(Box::new(BusyProof(false.into())));
        let rig = PullRig::new(team, hooks).await;
        for id in ["cas-a", "cas-b"] {
            let mut task = Task::new(id.into(), id.into());
            task.origin_project = Some(PullRig::PROJECT.into());
            rig.tasks.add(&task).unwrap();
        }
        let mut entry = PullRig::owned(Entry::new("mem-busy".into(), "cloud".into()));
        let mut rule = PullRig::owned(Rule::new("rule-901".into(), "cloud".into()));
        entry["revision"] = serde_json::json!("8");
        rule["revision"] = serde_json::json!("8");
        let edge = Dependency::new("cas-a".into(), "cas-b".into(), DependencyType::Blocks);
        rig.answer([serde_json::json!({
            "entries": [entry], "rules": [rule], "task_dependencies": [PullRig::owned(edge)],
            "pulled_at": PULLED_AT,
        })]);
        let on_revision = "CREATE TEMP TRIGGER busy BEFORE INSERT ON sync_revisions
             BEGIN SELECT busy_once(NEW.entity_type); END;";
        rig.queue.with_connection(|conn| busy_once(conn, on_revision));
        let shared = cas_store::shared_db::shared_connection(&rig.root.join("cas.db")).unwrap();
        busy_once(&shared.lock().unwrap(), &format!("{on_revision}
             CREATE TEMP VIEW tasks AS SELECT * FROM main.tasks
             WHERE id != 'cas-b' OR NOT busy_once('endpoint');"));
        let result = rig.pull();
        shared.lock().unwrap().execute_batch("DROP VIEW temp.tasks;").unwrap();
        let revision = |kind, id| rig.queue.revision(kind, id).unwrap();
        assert_eq!(
            (
                revision(EntityType::Entry, "mem-busy"),
                revision(EntityType::Rule, "rule-901"),
                rig.tasks.list_dependencies(None).unwrap().len(),
                result.errors,
            ),
            (Some(8), Some(8), 1, Vec::new()),
            "team={team}"
        );
        assert_eq!(rig.position().as_deref(), Some(PULLED_AT));

        // A task saved without its proof, and a rule only a marker lets Cloud replace.
        let rules = crate::store::open_rule_store_local(&rig.root).unwrap();
        rules.add(&Rule::new("rule-902".into(), "local".into())).unwrap();
        rig.queue.record_unauthored_pull("rule", "rule-902", "test").unwrap();
        let mut unowned = serde_json::to_value(Rule::new("rule-902".into(), "cloud".into())).unwrap();
        unowned["project_id"] = serde_json::json!(PullRig::PROJECT);
        rig.answer([serde_json::json!({
            "tasks": [accepted_task("cas-proof")], "rules": [unowned], "pulled_at": PULLED_AT,
        })]);
        rig.queue.with_connection(|conn| busy_once(conn,
            "CREATE TEMP VIEW unauthored_pulled_rows AS
             SELECT * FROM main.unauthored_pulled_rows WHERE NOT busy_once('marker');"));
        let result = rig.pull();
        assert_eq!(result.errors, Vec::<String>::new(), "team={team}");
        let notes = rig.tasks.get("cas-proof").unwrap().notes;
        assert!(notes.contains("[PROOF]") && notes.contains("SERVER-ATTESTED"), "team={team}: {notes}");
        // A personal pull keeps the newer of the two rules without asking.
        assert_eq!(rules.get("rule-902").unwrap().content, "cloud", "team={team}");
    }
}

/// A task of this project that was accepted as proposal `proposal-1`.
fn accepted_task(id: &str) -> serde_json::Value {
    let mut task = crate::types::Task::new(id.into(), "cloud".into());
    task.origin_project = Some(PullRig::PROJECT.into());
    let mut task = PullRig::owned(task);
    task["proposal_provenance"] = serde_json::json!({
        "server_attested": {
            "proposal_id": "proposal-1", "target_task_id": id,
            "creator_user_id": "user-1", "team_id": PullRig::TEAM,
            "origin_project_canonical_id": "elsewhere",
            "target_project_canonical_id": PullRig::PROJECT,
            "received_at": "2026-10-20T14:00:00.000Z", "client_request_id": "request-1"
        },
        "client_asserted": {}
    });
    task
}

/// cas-0b93: the note was added after the task was saved, and a repeated pull
/// skipped the saved task and so the note.
#[tokio::test]
async fn a_busy_provenance_note_is_not_lost() {
    for team in [false, true] {
        let rig = PullRig::new(team, &()).await;
        rig.answer([serde_json::json!({"tasks": [accepted_task("cas-new")], "pulled_at": PULLED_AT})]);
        let shared = cas_store::shared_db::shared_connection(&rig.root.join("cas.db")).unwrap();
        super::pull_rig::busy_once(&shared.lock().unwrap(),
            "CREATE TEMP TRIGGER busy BEFORE UPDATE OF notes ON tasks BEGIN SELECT busy_once('note'); END;");
        let errors = rig.pull().errors;
        assert_eq!(errors, Vec::<String>::new(), "team={team}");
        let notes = rig.tasks.get("cas-new").unwrap().notes;
        assert_eq!(notes.matches("BEGIN SERVER-ATTESTED").count(), 1, "team={team}: {notes}");
        assert_eq!(rig.position().as_deref(), Some(PULLED_AT));
    }
}

/// A row that does not say which project it is from.
fn unowned(row: impl serde::Serialize) -> serde_json::Value {
    let mut row = PullRig::owned(row);
    row.as_object_mut().unwrap().remove("origin_project");
    row
}

/// cas-0b93: a row without an origin was saved, and its second marker write
/// met a busy database, which was reported as an ordinary failure of the row.
#[tokio::test]
async fn a_busy_marker_repeats_the_pull() {
    use crate::types::{Entry, Rule, Skill};
    for team in [false, true] {
        let rig = PullRig::new(team, &()).await;
        rig.answer([serde_json::json!({
            "entries": [unowned(Entry::new("mem-legacy".into(), "cloud".into()))],
            "rules": [unowned(Rule::new("rule-legacy".into(), "cloud".into()))],
            "skills": [unowned(Skill::new("skill-legacy".into(), "cloud".into()))],
            "pulled_at": PULLED_AT,
        })]);
        // The first write of each marker and the first repeat of it.
        let on_marker = "CREATE TEMP TRIGGER busy BEFORE INSERT ON unauthored_pulled_rows
             BEGIN SELECT busy_once(NEW.entity_id || (SELECT COUNT(*) FROM unauthored_pulled_rows
                                                      WHERE entity_id = NEW.entity_id)); END;";
        rig.queue.with_connection(|conn| super::pull_rig::busy_once(conn, on_marker));
        let shared = cas_store::shared_db::shared_connection(&rig.root.join("cas.db")).unwrap();
        super::pull_rig::busy_once(&shared.lock().unwrap(), on_marker);
        let errors = rig.pull().errors;
        assert_eq!(errors, Vec::<String>::new(), "team={team}");
        for (kind, id) in [("entry", "mem-legacy"), ("rule", "rule-legacy"), ("skill", "skill-legacy")] {
            assert!(rig.queue.is_unauthored_pull(kind, id).unwrap(), "team={team}: {id}");
        }
        assert_eq!(rig.position().as_deref(), Some(PULLED_AT));
    }
}

/// Restores one proof, and makes the next read of a task meet a busy database.
struct ProofThenBusyRead;
impl pull::PullHooks for ProofThenBusyRead {
    fn take_task_proofs(&self, _: &mut crate::types::Task) -> pull::TaskProofs {
        pull::TaskProofs { published: vec!["[PROOF]".into()], ..Default::default() }
    }
    fn restore_task_qa(
        &self,
        root: Option<&std::path::Path>,
        _: &dyn crate::store::TaskStore,
        _: &crate::types::Task,
        _: &crate::types::Task,
        _: &[String],
    ) -> Result<(), crate::error::CasError> {
        let shared = cas_store::shared_db::shared_connection(&root.unwrap().join("cas.db"))?;
        super::pull_rig::busy_once(&shared.lock().unwrap(),
            "DROP VIEW IF EXISTS temp.tasks;
             CREATE TEMP VIEW tasks AS SELECT * FROM main.tasks WHERE NOT busy_once('clock');");
        Ok(())
    }
}

/// cas-0b93: a restored proof stamped the task with this machine's time, and
/// setting it back needed a read. If that failed, the owner's next change
/// could look older than the task.
#[tokio::test]
async fn a_restored_proof_never_moves_the_clock_of_a_task() {
    for team in [false, true] {
        let rig = PullRig::new(team, &ProofThenBusyRead).await;
        let mut task = crate::types::Task::new("cas-proof".into(), "cloud".into());
        task.origin_project = Some(PullRig::PROJECT.into());
        task.updated_at = chrono::Utc::now() - chrono::Duration::hours(2);
        rig.answer([serde_json::json!({"tasks": [PullRig::owned(&task)], "pulled_at": PULLED_AT})]);
        rig.pull();
        let shared = cas_store::shared_db::shared_connection(&rig.root.join("cas.db")).unwrap();
        shared.lock().unwrap().execute_batch("DROP VIEW temp.tasks;").unwrap();
        let saved = rig.tasks.get("cas-proof").unwrap();
        assert!(saved.notes.contains("[PROOF]"), "team={team}: {}", saved.notes);
        assert_eq!(saved.updated_at, task.updated_at, "team={team}");
    }
}

/// cas-0b93: a local task that could not be read was taken for "no local task".
/// The pull then replaced another task under the same id (cas-b885), hid a
/// local task behind a parked row, or dropped the owner's row.
#[tokio::test]
async fn an_unreadable_local_task_is_never_replaced_or_hidden() {
    use crate::store::{TaskStore, mock::MockTaskStore};
    use cas_store::StoreError;
    let old = chrono::Utc::now() - chrono::Duration::days(99);
    let busy: fn() -> StoreError = || {
        let code = rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY);
        rusqlite::Error::SqliteFailure(code, None).into()
    };
    let broken: fn() -> StoreError = || StoreError::Parse("unreadable".into());
    let mut wrong = Vec::new();
    for (team, is_busy) in [(true, true), (false, false), (true, false)] {
        // One rig for all: this test never yields, and tokio stops a task that
        // drops some 25 mock servers without yielding.
        let mut rig = PullRig::new(team, &()).await;
        for nth in 0.. {
            let local = |id: &str, origin: &str| {
                let mut task = crate::types::Task::new(id.into(), "local".into());
                task.origin_project = Some(origin.into());
                task.created_at = old;
                task
            };
            let store = Arc::new(MockTaskStore::with_tasks(vec![
                local("cas-clash", PullRig::PROJECT),
                local("cas-parked", PullRig::PROJECT),
                local("cas-owned", "elsewhere"),
            ]));
            rig.tasks = store.clone();
            rig.queue.delete_metadata(&rig.position_key()).unwrap();
            let cloud = |id: &str, at| {
                let mut task = local(id, PullRig::PROJECT);
                task.title = "cloud".into();
                (task.created_at, task.updated_at) = (at, at);
                PullRig::owned(task)
            };
            // A newer task under the same id, a row of another project, and
            // the owner's older row.
            let clash = cloud("cas-clash", chrono::Utc::now() + chrono::Duration::hours(1));
            let mut parked = cloud("cas-parked", old);
            parked["origin_project"] = serde_json::json!("elsewhere");
            parked["project_id"] = serde_json::json!("elsewhere");
            rig.answer([serde_json::json!({
                "tasks": [clash, parked, cloud("cas-owned", old)], "pulled_at": PULLED_AT,
            })]);
            store.fail_get(nth, if is_busy { busy } else { broken });
            let errors = rig.pull().errors;
            let met = store.take_fail_get();
            let title = |id| store.get(id).unwrap().title;
            let hidden = rig.queue.quarantined_ids(crate::QUARANTINE_TASK).unwrap();
            let kept = title("cas-clash") == "local" && title("cas-parked") == "local" && hidden.is_empty();
            // A repeat brings back what a busy read held up. Another failure is named.
            let complete = title("cas-owned") == "cloud" && errors.is_empty();
            if !kept || (is_busy && !complete) {
                wrong.push(format!("team={team} busy={is_busy} read={nth}: hidden={hidden:?} {errors:?}"));
            }
            if !met {
                assert!(nth > 3, "team={team}: only {nth} reads were tried");
                break;
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// cas-0b93: a rejected task write that could not be marked for reconciliation,
/// or a dependency that could not be queued for repair, ended the personal pull
/// without its errors and without the rows after it.
#[tokio::test]
async fn a_refused_queue_write_is_named_and_the_pull_goes_on() {
    use crate::types::{Dependency, DependencyType};
    use crate::{EntityType, SyncOperation};
    let rig = PullRig::new(false, &()).await;
    let mut task = crate::types::Task::new("cas-stuck".into(), "local".into());
    task.origin_project = Some(PullRig::PROJECT.into());
    rig.tasks.add(&task).unwrap();
    let mut wire = PullRig::owned(&task);
    rig.queue
        .enqueue(EntityType::Task, &task.id, SyncOperation::Upsert, Some(&wire.to_string()))
        .unwrap();
    rig.sql("UPDATE sync_queue SET last_reason = 'revision_conflict';");
    rig.fail("UPDATE ON sync_queue WHEN NEW.entity_id = 'cas-stuck'");
    let [from, to] = ["cas-from", "cas-to"].map(|id| crate::types::Task { id: id.into(), ..task.clone() });
    rig.tasks.add(&from).unwrap();
    rig.tasks.add(&to).unwrap();
    let edge = Dependency::new(from.id.clone(), to.id.clone(), DependencyType::Blocks);
    rig.tasks.add_dependency(&edge).unwrap();
    rig.fail("INSERT ON sync_queue WHEN NEW.entity_type = 'task_dependency'");
    wire["revision"] = serde_json::json!("8");
    let rule = PullRig::owned(crate::types::Rule::new("rule-later".into(), "cloud".into()));
    rig.answer([serde_json::json!({
        "tasks": [wire, PullRig::owned(&from), PullRig::owned(&to)], "task_dependencies": [], "rules": [rule],
        "pulled_at": PULLED_AT,
    })]);
    let result = rig.pull();
    assert_named(&result, "cas-stuck");
    assert_named(&result, "cas-from");
    let rules = crate::store::open_rule_store_local(&rig.root).unwrap();
    assert_eq!(rules.get("rule-later").unwrap().content, "cloud");
}

/// cas-0b93: the first pass used up its reason to ask for everything, so the
/// repeat asked only for newer rows and moved the position past the others. A
/// team pull that starts incremental must not ask for everything on a repeat:
/// it would put old Cloud rows over newer local ones.
#[tokio::test]
async fn a_busy_repeat_asks_for_what_the_first_pass_asked_for() {
    use crate::store::TaskStore;
    use crate::types::{Entry, Task};
    const STARTED_AT: &str = "2026-12-01T00:00:00Z";
    for (team, reason) in [(false, "conflict"), (true, "conflict"), (true, "quarantine"), (true, "")] {
        let rig = PullRig::new(team, &()).await;
        let mut task = Task::new("cas-park".into(), "parked".into());
        task.origin_project = Some(PullRig::PROJECT.into());
        task.status = TaskStatus::AwaitingMerge;
        let mut body = serde_json::json!({"pulled_at": PULLED_AT});
        match reason {
            "conflict" => {
                crate::store::SyncingTaskStore::new(rig.tasks.clone(), rig.queue.clone())
                    .with_cloud_config(rig.cloud_config())
                    .add(&task)
                    .unwrap();
                rig.sql("UPDATE sync_queue SET last_reason = 'revision_conflict';");
                let mut wire = PullRig::owned(&task);
                wire["revision"] = serde_json::json!("8");
                body["tasks"] = serde_json::json!([wire]);
            }
            "quarantine" => {
                rig.queue.quarantine_row("task", "cas-hidden", "test").unwrap();
            }
            // This pull itself quarantines a row, which is a reason for the next one.
            _ => {
                let mut foreign = PullRig::owned(&task);
                foreign["origin_project"] = serde_json::json!("elsewhere");
                foreign["project_id"] = serde_json::json!("elsewhere");
                body["tasks"] = serde_json::json!([foreign]);
            }
        }
        let mut entry = PullRig::owned(Entry::new("mem-busy".into(), "cloud".into()));
        entry["revision"] = serde_json::json!("8");
        body["entries"] = serde_json::json!([entry]);
        rig.answer([body]);
        rig.queue.set_metadata(&rig.position_key(), STARTED_AT).unwrap();
        rig.queue.with_connection(|conn| super::pull_rig::busy_once(conn,
            "CREATE TEMP TRIGGER busy BEFORE INSERT ON sync_revisions WHEN NEW.entity_type = 'entry'
             BEGIN SELECT busy_once('revision'); END;"));
        // These end their first pass before the position is cleared.
        if !team || reason == "quarantine" {
            rig.queue.with_connection(|conn| conn.execute_batch(
                "CREATE TEMP TRIGGER busy_clear BEFORE DELETE ON sync_metadata
                 WHEN OLD.key LIKE 'last_%pull_at%' BEGIN SELECT busy_once('clear'); END;").unwrap());
        }
        let result = rig.pull();
        assert_eq!(result.errors, Vec::<String>::new(), "team={team} {reason}");
        assert_eq!(rig.queue.revision(crate::EntityType::Entry, "mem-busy").unwrap(), Some(8));
        assert_eq!(rig.position().as_deref(), Some(PULLED_AT));
        let asked: Vec<bool> =
            rig.pull_queries().await.iter().map(|query| query.contains("since=")).collect();
        assert_eq!(asked, [reason.is_empty(); 2], "team={team} {reason}");
        if !reason.is_empty() {
            rig.pull();
            let last = rig.pull_queries().await.pop().unwrap();
            assert!(last.contains(PULLED_AT), "team={team} {reason}: asked for everything again: {last}");
        }
    }
}

/// cas-0b93: a pull that asked for everything cleared the saved position before
/// Cloud answered, so a failed request lost it.
#[tokio::test]
async fn a_failed_request_keeps_the_position() {
    const STARTED_AT: &str = "2026-12-01T00:00:00Z";
    for team in [false, true] {
        let rig = PullRig::new(team, &()).await;
        let mut task = crate::types::Task::new("cas-park".into(), "parked".into());
        task.origin_project = Some(PullRig::PROJECT.into());
        task.status = TaskStatus::AwaitingMerge;
        crate::store::TaskStore::add(
            &crate::store::SyncingTaskStore::new(rig.tasks.clone(), rig.queue.clone())
                .with_cloud_config(rig.cloud_config()),
            &task,
        )
        .unwrap();
        rig.sql("UPDATE sync_queue SET last_reason = 'revision_conflict';");
        rig.queue.set_metadata(&rig.position_key(), STARTED_AT).unwrap();
        rig.answer([serde_json::json!("not a pull answer")]);
        assert!(rig.try_pull().is_err(), "team={team}");
        assert!(!rig.pull_queries().await[0].contains("since="), "team={team}");
        assert_eq!(rig.position().as_deref(), Some(STARTED_AT), "team={team}");
    }
}

/// cas-0b93: a comparison that met a busy database counted as done, so the
/// repeat skipped it and the dependency stayed missing for six hours.
#[tokio::test]
async fn a_busy_dependency_comparison_runs_again() {
    use crate::types::{Dependency, DependencyType, Task};
    for team in [false, true] {
        let rig = PullRig::new(team, &()).await;
        for id in ["cas-a", "cas-b"] {
            let mut task = Task::new(id.into(), id.into());
            task.origin_project = Some(PullRig::PROJECT.into());
            rig.tasks.add(&task).unwrap();
        }
        let edge = Dependency::new("cas-a".into(), "cas-b".into(), DependencyType::Blocks);
        let nothing_newer = serde_json::json!({"task_dependencies": [], "pulled_at": PULLED_AT});
        let snapshot = serde_json::json!({"task_dependencies": [PullRig::owned(edge)]});
        rig.answer([nothing_newer.clone(), snapshot.clone(), nothing_newer, snapshot]);
        rig.queue.set_metadata(&rig.position_key(), "2026-12-01T00:00:00Z").unwrap();
        let shared = cas_store::shared_db::shared_connection(&rig.root.join("cas.db")).unwrap();
        super::pull_rig::busy_once(&shared.lock().unwrap(),
            "CREATE TEMP VIEW tasks AS SELECT * FROM main.tasks
             WHERE id != 'cas-b' OR NOT busy_once('endpoint');");
        let result = rig.pull();
        shared.lock().unwrap().execute_batch("DROP VIEW temp.tasks;").unwrap();
        assert_eq!(result.errors, Vec::<String>::new(), "team={team}");
        assert_eq!(rig.tasks.list_dependencies(None).unwrap().len(), 1, "team={team}");
        assert_eq!(rig.position().as_deref(), Some(PULLED_AT));
    }
}

/// cas-575b: a pulled task was overwritten before its unpushed text was
/// journaled, so a failed journal write left that text nowhere once Cloud
/// refused the queued push.
#[tokio::test]
async fn a_pulled_task_is_replaced_only_after_its_old_text_is_journaled() {
    use crate::store::TaskStore;
    for team in [false, true] {
        let rig = PullRig::new(team, &()).await;
        let mut local = crate::types::Task::new("cas-edit".into(), "base".into());
        local.origin_project = Some(PullRig::PROJECT.into());
        rig.tasks.add(&local).unwrap();
        let writer = crate::store::SyncingTaskStore::new(rig.tasks.clone(), rig.queue.clone())
            .with_cloud_config(rig.cloud_config());
        local.title = "UNPUSHED".into();
        writer.update(&local).unwrap();
        let mut cloud = team_task_fixture("cas-edit", TaskStatus::Open, PullRig::PROJECT, PullRig::PROJECT,
            chrono::Utc::now() + chrono::Duration::hours(1));
        cloud["title"] = serde_json::json!("cloud");
        rig.answer([serde_json::json!({"tasks": [cloud], "pulled_at": PULLED_AT})]);
        let title = || rig.tasks.get("cas-edit").unwrap().title;
        let journaled = || rig.queue.list_conflicts(10).unwrap().iter()
            .filter(|row| row.discarded_row_json.contains("UNPUSHED")).count();

        rig.fail("INSERT ON sync_conflicts");
        assert_named(&rig.pull(), "cas-edit");
        assert_eq!((title().as_str(), journaled()), ("UNPUSHED", 0), "team={team}");

        // The second write fails: the text is still here, and copied once.
        rig.sql("DROP TRIGGER \"INSERT ON sync_conflicts\";");
        rig.fail("UPDATE ON tasks");
        for _ in 0..2 {
            rig.queue.delete_metadata(&rig.position_key()).unwrap();
            assert_named(&rig.pull(), "cas-edit");
        }
        assert_eq!((title().as_str(), journaled()), ("UNPUSHED", 1), "team={team}");

        rig.sql("DROP TRIGGER \"UPDATE ON tasks\";");
        rig.queue.delete_metadata(&rig.position_key()).unwrap();
        assert_eq!(rig.pull().errors, Vec::<String>::new());
        assert_eq!((title().as_str(), journaled()), ("cloud", 1), "team={team}");
    }
}

/// cas-575b: a row without an origin was saved before its not-authored-here
/// marker, so a failed marker let a later edit be published as this project's.
#[tokio::test]
async fn a_row_without_an_origin_is_created_only_with_its_marker() {
    use crate::types::{Entry, Rule, Skill};
    const KINDS: [(&str, &str, &str); 3] =
        [("entry", "mem-901", "entries"), ("rule", "rule-901", "rules"), ("skill", "skill-901", "skills")];
    for team in [false, true] {
        let rig = PullRig::new(team, &()).await;
        let unowned = |row: serde_json::Value| {
            let mut row = PullRig::owned(row);
            row.as_object_mut().unwrap().remove("origin_project");
            row
        };
        rig.answer([serde_json::json!({
            "entries": [unowned(serde_json::to_value(Entry::new("mem-901".into(), "foreign".into())).unwrap())],
            "rules": [unowned(serde_json::to_value(Rule::new("rule-901".into(), "foreign".into())).unwrap())],
            "skills": [unowned(serde_json::to_value(Skill::new("skill-901".into(), "foreign".into())).unwrap())],
            "pulled_at": PULLED_AT,
        })]);
        let state = |kind: &str, id: &str, table: &str| {
            let rows: i64 = rusqlite::Connection::open(rig.root.join("cas.db")).unwrap()
                .query_row(&format!("SELECT COUNT(*) FROM {table} WHERE id = ?1"), [id], |row| row.get(0)).unwrap();
            (rows, rig.queue.is_unauthored_pull(kind, id).unwrap())
        };
        // A queued delete of the same id must outlive a create that fails.
        rig.queue.enqueue(crate::EntityType::Rule, "rule-901", crate::SyncOperation::Delete, None).unwrap();

        rig.fail("INSERT ON unauthored_pulled_rows");
        let result = rig.pull();
        for (kind, id, table) in KINDS {
            assert_named(&result, id);
            assert_eq!(state(kind, id, table), (0, false), "team={team} {id}");
        }
        // The second write fails: no marker is left on an id that has no row.
        rig.sql("DROP TRIGGER \"INSERT ON unauthored_pulled_rows\";");
        for (_, _, table) in KINDS { rig.fail(&format!("INSERT ON {table}")); }
        rig.queue.delete_metadata(&rig.position_key()).unwrap();
        let result = rig.pull();
        for (kind, id, table) in KINDS {
            assert_named(&result, id);
            assert_eq!(state(kind, id, table), (0, false), "team={team} {id}");
            rig.sql(&format!("DROP TRIGGER \"INSERT ON {table}\";"));
        }
        assert_eq!(rig.queue.list_all(10).unwrap().len(), 1, "team={team}");

        rig.queue.delete_metadata(&rig.position_key()).unwrap();
        assert_eq!(rig.pull().errors, Vec::<String>::new());
        for (kind, id, table) in KINDS {
            assert_eq!(state(kind, id, table), (1, true), "team={team} {id}");
        }
        assert_eq!(rig.queue.drop_queued_pushes_for_unauthored_pulls().unwrap(), 1);

        // Another pull creates the rows just after this one marks them, or takes
        // its marker back just before this one creates them. Either way they
        // end up marked.
        for (_, _, table) in KINDS { rig.sql(&format!("CREATE TABLE other_{table} AS SELECT * FROM {table};")); }
        let created_by_other = "CREATE TRIGGER other_pull AFTER INSERT ON unauthored_pulled_rows BEGIN
             INSERT INTO entries SELECT * FROM other_entries WHERE id = NEW.entity_id;
             INSERT INTO rules SELECT * FROM other_rules WHERE id = NEW.entity_id;
             INSERT INTO skills SELECT * FROM other_skills WHERE id = NEW.entity_id; END;".to_string();
        let taken_back_by_other = KINDS.map(|(_, _, table)| format!(
            "CREATE TRIGGER other_pull_{table} BEFORE INSERT ON {table} BEGIN
             DELETE FROM unauthored_pulled_rows WHERE entity_id = NEW.id; END;")).concat();
        for (order, other_pull) in [created_by_other, taken_back_by_other].into_iter().enumerate() {
            rig.sql("DELETE FROM entries; DELETE FROM rules; DELETE FROM skills;
                 DELETE FROM rule_versions; DELETE FROM skill_versions; DELETE FROM unauthored_pulled_rows;");
            rig.sql(&other_pull);
            rig.queue.delete_metadata(&rig.position_key()).unwrap();
            rig.pull();
            for (kind, id, table) in KINDS {
                assert_eq!(state(kind, id, table), (1, true), "team={team} order={order} {id}");
            }
            if order == 0 { rig.sql("DROP TRIGGER other_pull;"); }
        }

        // A pull that proves the rows are ours comes before the next push:
        // clearing a marker drops what was queued under it.
        for (kind, id) in [(crate::EntityType::Entry, "mem-901"), (crate::EntityType::Rule, "rule-901"),
            (crate::EntityType::Skill, "skill-901")] {
            rig.queue.enqueue(kind, id, crate::SyncOperation::Delete, None).unwrap();
        }
        rig.answer([serde_json::json!({
            "entries": [PullRig::owned(Entry::new("mem-901".into(), "ours".into()))],
            "rules": [PullRig::owned(Rule::new("rule-901".into(), "ours".into()))],
            "skills": [PullRig::owned(Skill::new("skill-901".into(), "ours".into()))],
            "pulled_at": PULLED_AT,
        })]);
        rig.queue.delete_metadata(&rig.position_key()).unwrap();
        assert_eq!(rig.pull().errors, Vec::<String>::new());
        for (kind, id, table) in KINDS {
            assert_eq!(state(kind, id, table), (1, false), "team={team} {id}");
        }
        assert_eq!(rig.queue.list_all(10).unwrap().len(), 0, "team={team}");
    }
}

/// cas-575b: a save whose push could not be queued succeeded with an empty
/// queue, and the next full pull replaced the edit without a journal row. The
/// push now commits with its row, so the save fails and changes nothing.
#[tokio::test]
async fn a_save_and_its_queued_push_commit_together() {
    use crate::store::{open_rule_store_local, open_skill_store_local, open_store_local};
    use crate::store::{RuleStore, SkillStore, Store, SyncingEntryStore, SyncingRuleStore, SyncingSkillStore};
    use crate::types::{Entry, Rule, Skill};
    type Write<'a> = (&'a str, Box<dyn Fn() -> cas_store::Result<()> + 'a>);
    for team in [false, true] {
        let rig = PullRig::new(team, &()).await;
        // Rows a pull writes go through the same stores and never queue.
        rig.answer([serde_json::json!({
            "entries": [PullRig::owned(Entry::new("mem-1".into(), "cloud".into())),
                PullRig::owned(Entry::new("mem-2".into(), "cloud".into()))],
            "rules": [PullRig::owned(Rule::new("rule-1".into(), "cloud".into()))],
            "skills": [PullRig::owned(Skill::new("skill-1".into(), "cloud".into()))],
            "pulled_at": PULLED_AT,
        })]);
        assert_eq!(rig.pull().errors, Vec::<String>::new());
        assert_eq!(rig.queue.list_all(20).unwrap().len(), 0, "team={team}");

        let entries = SyncingEntryStore::new(open_store_local(&rig.root).unwrap(), rig.queue.clone())
            .with_cloud_config(rig.cloud_config());
        let rules = SyncingRuleStore::with_cloud_queue(
            open_rule_store_local(&rig.root).unwrap(), rig.root.join("rules-out"), 1, rig.queue.clone(),
        ).with_cloud_config(rig.cloud_config());
        let skills = SyncingSkillStore::new(open_skill_store_local(&rig.root).unwrap(), rig.queue.clone())
            .with_cloud_config(rig.cloud_config());
        let mut entry = entries.get("mem-1").unwrap();
        entry.content = "LOCAL EDIT".into();
        entry.pending_extraction = true;
        let read_at = entries.recent_timestamp(&entries.get("mem-2").unwrap()).unwrap();
        let mut merged = entries.get("mem-2").unwrap();
        merged.content = "LOCAL EDIT".into();
        let mut rule = rules.get("rule-1").unwrap();
        rule.content = "LOCAL EDIT".into();
        let mut skill = skills.get("skill-1").unwrap();
        skill.description = "LOCAL EDIT".into();
        let writes: Vec<Write> = vec![
            ("mem-new", Box::new(|| entries.add(&Entry::new("mem-new".into(), "new".into())))),
            ("mem-1", Box::new(|| entries.update(&entry))),
            ("mem-2", Box::new(|| entries.update_if_unmodified(&merged, read_at).map(|saved| assert!(saved.is_some())))),
            ("mem-1", Box::new(|| entries.mark_extracted("mem-1"))),
            ("mem-1", Box::new(|| entries.mark_reviewed("mem-1"))),
            ("mem-1", Box::new(|| entries.archive("mem-1"))),
            ("mem-1", Box::new(|| entries.unarchive("mem-1"))),
            ("mem-1", Box::new(|| entries.delete("mem-1"))),
            ("rule-new", Box::new(|| rules.add(&Rule::new("rule-new".into(), "new".into())))),
            ("rule-1", Box::new(|| rules.update(&rule))),
            ("rule-1", Box::new(|| rules.delete("rule-1"))),
            ("rule-1", Box::new(|| rules.restore_version("rule-1", None, None, None))),
            ("skill-new", Box::new(|| skills.add(&Skill::new("skill-new".into(), "new".into())))),
            ("skill-1", Box::new(|| skills.update(&skill))),
            ("skill-1", Box::new(|| skills.delete("skill-1"))),
            ("skill-1", Box::new(|| skills.restore_version("skill-1", None, None, None))),
        ];
        let rows = || {
            let conn = rusqlite::Connection::open(rig.root.join("cas.db")).unwrap();
            ["entries", "rules", "skills", "rule_versions", "skill_versions"].map(|table| {
                let mut rows = conn.prepare(&format!("SELECT * FROM {table} ORDER BY id")).unwrap();
                let columns = rows.column_count();
                rows.query_map([], |row| (0..columns).map(|i| row.get::<_, rusqlite::types::Value>(i))
                    .collect::<rusqlite::Result<Vec<_>>>()).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap()
            })
        };
        for (step, (id, write)) in writes.into_iter().enumerate() {
            rig.queue.clear().unwrap();
            let before = rows();
            rig.fail("INSERT ON sync_queue");
            let error = write().unwrap_err();
            assert!(matches!(&error, cas_store::StoreError::PushNotQueued { entity_id, .. } if entity_id == id), "{error}");
            assert_eq!(rows(), before, "team={team} step={step} {id}");
            rig.sql("DROP TRIGGER \"INSERT ON sync_queue\";");

            write().unwrap();
            assert_ne!(rows(), before, "team={team} step={step} {id}");
            let queued = rig.queue.list_all(20).unwrap();
            assert_eq!(queued.iter().map(|row| row.entity_id.as_str()).collect::<Vec<_>>(), [id], "team={team} step={step}");
        }

        // A rule file that cannot be written is logged; the save and push stand.
        std::fs::write(rig.root.join("rules-out"), "not a folder").unwrap();
        let log = rig.root.join("warnings.log");
        let writer = std::sync::Mutex::new(std::fs::File::create(&log).unwrap());
        let mut proven = Rule::new("rule-proven".into(), "new".into());
        proven.status = crate::types::RuleStatus::Proven;
        proven.helpful_count = 1;
        tracing::subscriber::with_default(tracing_subscriber::fmt().with_writer(writer).finish(),
            || rules.add(&proven)).unwrap();
        assert!(std::fs::read_to_string(&log).unwrap().contains("rule-proven"), "team={team}");
        assert!(rig.queue.list_all(20).unwrap().iter().any(|row| row.entity_id == "rule-proven"));

        // An entry that stays local drops its queued push, or is not saved.
        merged.content = "EDITED AGAIN".into();
        entries.update(&merged).unwrap();
        merged.tags = vec!["user-prompt".into()];
        rig.fail("DELETE ON sync_queue");
        entries.update(&merged).unwrap_err();
        assert!(entries.get("mem-2").unwrap().tags.is_empty(), "team={team}");
        rig.sql("DROP TRIGGER \"DELETE ON sync_queue\";");
        entries.update(&merged).unwrap();
        assert!(rig.queue.list_all(20).unwrap().iter().all(|row| row.entity_id != "mem-2"), "team={team}");
    }
}

/// cas-a830: a task delete or a link write whose push could not be queued
/// succeeded with an empty queue, and the next full pull undid it. Each now
/// commits with its queued pushes, or fails and changes nothing.
#[tokio::test]
async fn a_task_delete_or_link_write_commits_with_its_queued_pushes() {
    use crate::store::TaskStore;
    use crate::types::{Dependency, DependencyType, Task};
    type Write<'a> = Box<dyn Fn() -> cas_store::Result<()> + 'a>;
    let link = |from: &str, to: &str, kind| Dependency::new(from.into(), to.into(), kind);
    for team in [false, true] {
        let rig = PullRig::new(team, &()).await;
        let pulled = |dep: Dependency| serde_json::json!({
            "from_id": dep.from_id, "to_id": dep.to_id, "dep_type": dep.dep_type.to_string(),
            "created_at": dep.created_at, "origin_project": PullRig::PROJECT,
        });
        // Rows a pull writes never queue.
        let cloud_tasks = ["a", "b", "c"].map(|id| PullRig::owned(Task::new(id.into(), "cloud".into())));
        rig.answer([serde_json::json!({
            "tasks": cloud_tasks,
            "task_dependencies": [pulled(link("a", "b", DependencyType::Blocks)), pulled(link("c", "a", DependencyType::Related))],
            "pulled_at": PULLED_AT,
        })]);
        assert_eq!(rig.pull().errors, Vec::<String>::new());
        assert_eq!(rig.tasks.list_dependencies(None).unwrap().len(), 2, "team={team}");
        assert_eq!(rig.queue.list_all(20).unwrap().len(), 0, "team={team}");

        let tasks = crate::store::SyncingTaskStore::new(rig.tasks.clone(), rig.queue.clone())
            .with_cloud_config(rig.cloud_config());
        // What each write queues; the push that cannot be queued is the last one.
        let writes: Vec<(&[&str], Write)> = vec![
            (&["upsert b:c:blocks"], Box::new(|| tasks.add_dependency(&link("b", "c", DependencyType::Blocks)))),
            (&["delete b:c:blocks", "upsert b:c:related"],
                Box::new(|| tasks.add_dependency(&link("b", "c", DependencyType::Related)))),
            (&["delete b:c:related"], Box::new(|| tasks.remove_dependency("b", "c"))),
            (&["delete c:a:related"], Box::new(|| tasks
                .remove_dependency_of_type("c", "a", DependencyType::Related).map(|removed| assert!(removed)))),
            (&["upsert d", "upsert d:a:blocks"], Box::new(|| tasks
                .create_atomic(&Task::new("d".into(), "new".into()), &["a".into()], None, None))),
            (&["delete a", "delete a:b:blocks", "delete d:a:blocks"], Box::new(|| tasks.delete("a"))),
            (&["delete b"], Box::new(|| tasks.delete("b"))),
        ];
        let rows = || {
            let conn = rusqlite::Connection::open(rig.root.join("cas.db")).unwrap();
            ["tasks", "dependencies", "sync_queue", "task_sync_intents"].map(|table| {
                let mut rows = conn.prepare(&format!("SELECT * FROM {table} ORDER BY 1, 2")).unwrap();
                let columns = rows.column_count();
                rows.query_map([], |row| (0..columns).map(|i| row.get::<_, rusqlite::types::Value>(i))
                    .collect::<rusqlite::Result<Vec<_>>>()).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap()
            })
        };
        let mut wrong = Vec::new();
        for (expected, write) in writes {
            rig.queue.clear().unwrap();
            let before = rows();
            let last = expected.last().unwrap().split_once(' ').unwrap().1;
            rig.sql(&format!("CREATE TRIGGER no_queue BEFORE INSERT ON sync_queue WHEN NEW.entity_id = '{last}'
                BEGIN SELECT RAISE(ABORT, 'injected'); END;"));
            let refused = write();
            rig.sql("DROP TRIGGER no_queue;");
            if !matches!(&refused, Err(cas_store::StoreError::PushNotQueued { entity_id, .. }) if entity_id == last) {
                wrong.push(format!("{expected:?} answered {refused:?}, queued {:?}",
                    rig.queue.list_all(20).unwrap().iter().map(|row| row.entity_id.clone()).collect::<Vec<_>>()));
                continue;
            }
            assert_eq!(rows(), before, "team={team} {expected:?}");

            write().unwrap();
            let mut queued: Vec<_> = rig.queue.list_all(20).unwrap().iter()
                .map(|row| format!("{} {}", row.operation.as_str(), row.entity_id)).collect();
            queued.sort();
            assert_eq!(queued, expected, "team={team}");
        }
        assert_eq!(wrong, Vec::<String>::new(), "team={team}");
        assert_eq!(rig.tasks.list_dependencies(None).unwrap().len(), 0, "team={team}");
    }
}
