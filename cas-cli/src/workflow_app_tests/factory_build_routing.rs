//! `factory_build_routing` through the `cas` application: live worker counts
//! read the application's factory sessions, and the routes staff workers
//! through its spawn specs and MCP handlers.

use crate::factory_build_routing::*;
use chrono::{Duration, Utc};
use std::path::Path;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const REPO: &str = "github.com/acme/widgets";

fn sonnet_high() -> Recipe {
    Recipe {
        cli: Some("claude".into()),
        model: Some("claude-sonnet-5-5".into()),
        effort: Some("high".into()),
        lane: None,
    }
}

fn peer(id: &str, slots: usize, load: f64, age: i64) -> serde_json::Value {
    peer_on_platform(id, slots, load, age, None)
}

fn peer_on_platform(id: &str, slots: usize, load: f64, age: i64, platform: Option<&str>) -> serde_json::Value {
    serde_json::json!({
        "id": id, "name": id, "agent_type": "primary", "status": "active",
        "last_heartbeat": (Utc::now() - Duration::seconds(age)).to_rfc3339(),
        "active_tasks": 0, "machine_id": format!("machine-{id}"),
        "user_id": "operator-owner",
        "metadata": {
            "role": "supervisor", "canonical_id": REPO,
            "factory_session": "peer-factory", "hostname": id,
            "build_capacity_v1": serde_json::json!({
                "observed_at": (Utc::now() - Duration::seconds(age)).to_rfc3339(),
                "free_slots": slots, "load_1m": load, "cpu_count": 8, "platform": platform,
                "live_workers": 0, "max_workers": 8,
                "cpu_psi_avg10": null, "memory_psi_avg10": null,
                "pulled_at": (Utc::now() - Duration::seconds(age)).to_rfc3339()
            }).to_string()
        }
    })
}

/// Cloud accepted the task an hour ago.
fn synced(root: &Path, id: &str) {
    let queue = crate::cloud::SyncQueue::open(root).unwrap();
    queue.init().unwrap();
    queue.record_revision(crate::cloud::EntityType::Task, id, 1).unwrap();
    rusqlite::Connection::open(root.join("cas.db")).unwrap().execute(
        "UPDATE sync_revisions SET updated_at=?2 WHERE entity_id=?1",
        rusqlite::params![id, (Utc::now() - Duration::hours(1)).to_rfc3339()],
    ).unwrap();
}

fn directory(mut peers: Vec<serde_json::Value>) -> serde_json::Value {
    peers.push(peer("local-sup", 0, 0.0, 0));
    serde_json::json!({"agents": peers})
}

async fn failed_route_fixture(server: &MockServer, project: &Path) -> (std::path::PathBuf, cas_types::Agent) {
    let root = crate::store::init_cas_dir(project).unwrap();
    crate::cloud::set_canonical_id_in_config_toml(&root, REPO).unwrap();
    crate::cloud::CloudConfig {
        endpoint: server.uri(), token: Some("test-token".into()), ..Default::default()
    }.save_to_cas_dir(&root).unwrap();
    let mut sender = cas_types::Agent::new("local-sup".into(), "local-sup".into());
    sender.role = cas_types::AgentRole::Supervisor;
    sender.factory_session = Some("local".into());
    crate::store::open_agent_store(&root).unwrap().register(&sender).unwrap();
    crate::store::open_task_store(&root).unwrap().add(&cas_types::Task::new(
        "cas-retry".into(), "Failed build route".into(),
    )).unwrap();
    synced(&root, "cas-retry");
    Mock::given(method("GET")).and(path("/api/agents"))
        .respond_with(ResponseTemplate::new(200).set_body_json(directory(vec![peer("best", 3, 4.0, 0)])))
        .mount(server).await;
    Mock::given(method("POST")).and(path("/api/peer-messages"))
        .respond_with(ResponseTemplate::new(503)).mount(server).await;
    (root, sender)
}

async fn retry_route(root: &Path, sender: &cas_types::Agent) -> Result<Option<String>, String> {
    let (root, sender) = (root.to_path_buf(), sender.clone());
    tokio::task::spawn_blocking(move || route(
        &root, &sender, "cas-retry", None, &Recipe::default(), &Default::default(),
        &crate::factory_build_guard::evaluate(8, Some(24.0), 5, 1, 5),
    )).await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn fresh_peer_at_worker_cap_is_not_routed_cas_a92f() {
    let server = MockServer::start().await;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_BUILD_GUARD", "off");
    let project = env.home().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let (root, mut sender) = failed_route_fixture(&server, &project).await;
    server.reset().await;
    let mut full = peer("best", 1, 17.64, 0);
    let capacity = full["metadata"][CAPACITY_META].as_str().unwrap();
    let mut capacity: serde_json::Value = serde_json::from_str(capacity).unwrap();
    capacity["live_workers"] = 8.into(); capacity["max_workers"] = 8.into();
    full["metadata"][CAPACITY_META] = capacity.to_string().into();
    Mock::given(method("GET")).and(path("/api/agents"))
        .respond_with(ResponseTemplate::new(200).set_body_json(directory(vec![full]))).mount(&server).await;
    Mock::given(method("POST")).and(path("/api/peer-messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id":"sent","status":"queued"}))).mount(&server).await;
    assert!(retry_route(&root, &sender).await.unwrap().is_none());
    assert_eq!(server.received_requests().await.unwrap().iter().filter(|r| r.method == "POST").count(), 0);

    // A machine limit of 20 and a project limit of 2.
    let user = env.home().join(".cas");
    std::fs::create_dir_all(&user).unwrap();
    std::fs::write(user.join("config.toml"), "[factory]\nmax_workers = 20\n").unwrap();
    let mut config = crate::config::Config::load(&root).unwrap();
    config.factory.get_or_insert_with(Default::default).max_workers = Some(2);
    config.save(&root).unwrap();

    // cas-2f10: an idle project publishes since when and the two workers its
    // project limit admits, not the machine's twenty; the episode holds
    // until one of its workers lives.
    publish_capacity(&root, &mut sender);
    let idle: serde_json::Value = serde_json::from_str(&sender.metadata[CAPACITY_META]).unwrap();
    publish_capacity(&root, &mut sender);
    let still: serde_json::Value = serde_json::from_str(&sender.metadata[CAPACITY_META]).unwrap();
    assert_eq!(idle["project_workers"], 0);
    assert_eq!(idle["worker_slots"], 2);
    assert!(idle["idle_since"].is_string(), "{idle}");
    assert_eq!(still["idle_since"], idle["idle_since"]);

    // Fresh local publication counts quiet live harnesses, excluding dead registry rows.
    let agents = crate::store::open_agent_store(&root).unwrap();
    let mut worker = cas_types::Agent::new("quiet-worker".into(), "quiet-worker".into());
    worker.role = cas_types::AgentRole::Worker;
    worker.last_heartbeat = Utc::now() - Duration::hours(1);
    worker.pid = Some(std::process::id()); agents.register(&worker).unwrap();
    worker.id = "dead-row".into(); worker.name = "dead-row".into(); worker.pid = None;
    agents.register(&worker).unwrap();
    worker.id = "foreign-row".into(); worker.name = "foreign-row".into();
    worker.pid = Some(std::process::id()); worker.machine_id = Some("other-machine".into());
    agents.register(&worker).unwrap();
    publish_capacity(&root, &mut sender);
    let sample: serde_json::Value = serde_json::from_str(&sender.metadata[CAPACITY_META]).unwrap();
    assert_eq!(sample["live_workers"], 1);
    assert_eq!(sample["project_workers"], 1);
    assert!(sample["idle_since"].is_null(), "{sample}");
    assert_eq!(sample["max_workers"], 20);
    assert_eq!(sample["free_slots"], 1);
    assert_eq!(sample["worker_slots"], 1);
    worker.id = "last-local-slot".into(); worker.name = "last-local-slot".into();
    worker.machine_id = Some(cas_types::Agent::get_or_generate_machine_id());
    agents.register(&worker).unwrap();
    publish_capacity(&root, &mut sender);
    let sample: serde_json::Value = serde_json::from_str(&sender.metadata[CAPACITY_META]).unwrap();
    assert_eq!(sample["free_slots"], 0);
    assert_eq!(sample["project_workers"], 2);
    assert_eq!(sample["worker_slots"], 0, "two workers fill the project's limit of 2");
}

/// cas-2f10: Dec 16 the crown holder filled 8/8 workers while its own peer on
/// prowl sat at 0 workers for 149 minutes, and nothing told it. It hears once
/// per idle episode, only while work this project can staff waits, and default
/// status keeps the split hint however many stale peers follow it.
#[tokio::test(flavor = "multi_thread")]
async fn crown_holder_hears_once_per_idle_peer_episode_cas_2f10() {
    use rmcp::handler::server::wrapper::Parameters;

    let server = MockServer::start().await;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.remove("CAS_FACTORY_SESSION");
    let (root, _sender) = failed_route_fixture(&server, env.home()).await;
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git")
            .args(["-c", "user.name=T", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"])
            .args(args).current_dir(env.home()).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "delivered"]);
    let now = Utc::now();
    crate::cloud::crown::record(&root, REPO, &crate::cloud::crown::Holder {
        agent_id: "local-sup".into(), name: "local-sup".into(), machine: "soundwave".into(),
        renewed_at: now, expires_at: now + Duration::minutes(10), epoch: 1, renewal_count: 0,
    }, now).unwrap();
    let idle_peer = |id: &str, workers: usize, idle_mins: i64| {
        let mut peer = peer(id, 2, 0.5, 0);
        let mut capacity: serde_json::Value =
            serde_json::from_str(peer["metadata"][CAPACITY_META].as_str().unwrap()).unwrap();
        capacity["live_workers"] = workers.into();
        capacity["project_workers"] = workers.into();
        capacity["worker_slots"] = (8 - workers).into();
        capacity["idle_since"] = (Utc::now() - Duration::minutes(idle_mins)).to_rfc3339().into();
        peer["metadata"][CAPACITY_META] = capacity.to_string().into();
        peer
    };
    let directory_with = |idle_mins: i64| {
        let mut peers = vec![idle_peer("prowl", 0, idle_mins), idle_peer("fresh", 0, 2), idle_peer("busy", 3, 0)];
        peers.extend((0..20).map(|n| peer(&format!("stale-{n}"), 0, 0.0, 3600)));
        directory(peers)
    };
    let serve = |body: serde_json::Value| {
        Mock::given(method("GET")).and(path("/api/agents")).respond_with(ResponseTemplate::new(200).set_body_json(body))
    };
    server.reset().await;
    serve(directory_with(149)).mount(&server).await;
    let notify = |root: std::path::PathBuf| {
        tokio::task::spawn_blocking(move || crate::cloud::peers::notify_idle_peer_capacity(&root, "local-sup", || {
            crate::mcp::tools::core::task::has_staffable_ready_work(&root)
        }))
    };
    let notices = |root: &Path| -> Vec<String> {
        crate::store::open_supervisor_queue_store(root).unwrap().list_pending("local-sup").unwrap()
            .into_iter().map(|notice| notice.payload).filter(|payload| payload.contains("peer_capacity_idle")).collect()
    };

    // Ready work no worker here can start spends no notice: already on main,
    // another project's, held on a blocker, or under a backlog epic.
    let tasks = crate::store::open_task_store(&root).unwrap();
    let mut delivered = tasks.get("cas-retry").unwrap();
    delivered.deliverables.commit_hash = Some(git(&["rev-parse", "HEAD"]));
    tasks.update(&delivered).unwrap();
    let add = |id: &str, edit: &dyn Fn(&mut cas_types::Task)| {
        let mut task = cas_types::Task::new(id.into(), id.into());
        edit(&mut task);
        tasks.add(&task).unwrap();
    };
    add("cas-foreign", &|task| task.origin_project = Some("github.com/acme/other".into()));
    add("cas-held", &|task| task.notes = "[2026-12-16 09:00] 🚫 BLOCKER Needs the operator's call".into());
    add("cas-backlog", &|task| {
        task.task_type = cas_types::TaskType::Epic;
        task.labels = vec!["backlog".into()];
    });
    add("cas-parked", &|_| {});
    tasks.add_dependency(&cas_types::Dependency::new(
        "cas-parked".into(), "cas-backlog".into(), cas_types::DependencyType::ParentChild,
    )).unwrap();
    notify(root.clone()).await.unwrap();
    assert_eq!(notices(&root), Vec::<String>::new());

    // Real work in the same episode: the idle peer is named once, however often the crown renews.
    tasks.add(&cas_types::Task::new("cas-next".into(), "Next ready task".into())).unwrap();
    notify(root.clone()).await.unwrap();
    notify(root.clone()).await.unwrap();
    let told = notices(&root);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("prowl@prowl has had no workers for 2h"), "{told:?}");

    // A new idle episode is told again.
    server.reset().await;
    serve(directory_with(30)).mount(&server).await;
    notify(root.clone()).await.unwrap();
    assert_eq!(notices(&root).len(), 2);

    // Default status cuts the twenty stale peers but keeps the split hint.
    let service = crate::mcp::tools::service::CasService::new(crate::mcp::CasCore::with_daemon(root.clone(), None, None), None);
    let status = service.factory(Parameters(serde_json::from_value(serde_json::json!({"action": "worker_status"})).unwrap()))
        .await.unwrap();
    let text = status.content.iter().filter_map(|block| block.as_text().map(|text| text.text.as_str())).collect::<Vec<_>>().join("\n");
    assert!(text.contains("...\nFull: factory action=worker_status full=true"), "{text}");
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(flat.contains("Idle peer capacity: prowl@prowl has no workers and 8 free slots"), "{text}");
    assert!(flat.contains("epic_split id=<epic> target=prowl@prowl"), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn recovered_local_slot_cancels_unsent_route_cas_a92f() {
    let server = MockServer::start().await;
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, sender) = failed_route_fixture(&server, env.home()).await;
    let agents = crate::store::open_agent_store(&root).unwrap();
    for index in 0..8 {
        let mut worker = cas_types::Agent::new(format!("worker-{index}"), format!("worker-{index}"));
        worker.role = cas_types::AgentRole::Worker;
        agents.register(&worker).unwrap();
    }
    assert_eq!(live_worker_count(&root).unwrap(), 8);
    assert!(retry_route(&root, &sender).await.is_err());
    let mut freed = agents.get("worker-7").unwrap();
    freed.status = cas_types::AgentStatus::Shutdown;
    agents.update(&freed).unwrap();
    assert_eq!(live_worker_count(&root).unwrap(), 7);
    let routed_root = root.clone();
    let result = tokio::task::spawn_blocking(move || route(
        &routed_root, &sender, "cas-retry", None, &Recipe::default(), &Default::default(),
        &crate::factory_build_guard::evaluate(8, Some(1.0), 0, 1, 5),
    )).await.unwrap().unwrap();
    assert!(result.is_none());
    let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    let state: String = conn.query_row("SELECT state FROM peer_message_outbox", [], |r| r.get(0)).unwrap();
    assert_eq!(state, "abandoned");
    assert_eq!(server.received_requests().await.unwrap().iter().filter(|r| r.method == "POST").count(), 1);
}

#[test]
fn workers_parked_awaiting_merge_free_their_slot_until_the_task_bounces_cas_d4c8() {
    use cas_types::TaskStatus::{AwaitingMerge, InProgress, Open};
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let project = env.home().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let root = crate::store::init_cas_dir(&project).unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    let tasks = crate::store::open_task_store(&root).unwrap();
    let assign = |id: &str, owner: &str, status: cas_types::TaskStatus| {
        let mut task = cas_types::Task::new(id.into(), id.into());
        (task.assignee, task.status) = (Some(owner.into()), status);
        tasks.add(&task).unwrap();
    };
    for (name, work) in [("parked", vec![AwaitingMerge]), ("queued", vec![AwaitingMerge, Open])] {
        let mut worker = cas_types::Agent::new(name.into(), name.into());
        worker.role = cas_types::AgentRole::Worker;
        agents.register(&worker).unwrap();
        for (index, status) in work.into_iter().enumerate() { assign(&format!("{name}-{index}"), name, status); }
    }
    let mut config = crate::config::Config::load(&root).unwrap();
    config.user_max_workers = Some(2);

    // Cap 2, one worker holding real work: the parked one frees its slot.
    let live = live_workers(&root).unwrap();
    assert_eq!((live.total(), live.parked), (1, 1));
    assert!(live.refusal(&config, 1).is_none());

    // The parked task bounces: its worker counts again and the next spawn is refused.
    let mut bounced = tasks.get("parked-0").unwrap();
    bounced.status = InProgress;
    tasks.update(&bounced).unwrap();
    let live = live_workers(&root).unwrap();
    assert_eq!((live.total(), live.parked), (2, 0));
    assert!(live.refusal(&config, 1).is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn delivered_task_route_is_reused_without_peer_lookup_or_send_cas_a92f() {
    let server = MockServer::start().await;
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, sender) = failed_route_fixture(&server, env.home()).await;
    server.reset().await;
    Mock::given(method("GET")).and(path("/api/agents"))
        .respond_with(ResponseTemplate::new(200).set_body_json(directory(vec![peer("best", 1, 4.0, 0)]))).mount(&server).await;
    Mock::given(method("POST")).and(path("/api/peer-messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id":"delivered-task-route","status":"queued"}))).mount(&server).await;
    assert!(retry_route(&root, &sender).await.unwrap().is_some());
    server.reset().await; // Directory is unavailable after the original ask was accepted.
    assert!(retry_route(&root, &sender).await.unwrap().is_some());
    assert!(server.received_requests().await.unwrap().iter().all(|request| request.method == "GET"));
    server.reset().await;
    let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    let count: i64 = conn.query_row("SELECT COUNT(*) FROM peer_message_outbox", [], |r| r.get(0)).unwrap();
    assert_eq!(count, 1);
    // A missing task note cannot create another route.
    let tasks = crate::store::open_task_store(&root).unwrap();
    let mut task = tasks.get("cas-retry").unwrap();
    task.notes.clear(); tasks.update(&task).unwrap();
    // A send holding its transport lease also cannot be recalled into a local duplicate.
    conn.execute("UPDATE peer_message_outbox SET cloud_id=NULL,state='retrying',last_error=NULL,next_attempt_at=?1", [Utc::now().timestamp() + 120]).unwrap();
    assert!(retry_route(&root, &sender).await.unwrap().is_some());
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn stale_unstaffed_delivery_is_replaced_without_rededuping_cas_8731() {
    let server = MockServer::start().await;
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, sender) = failed_route_fixture(&server, env.home()).await;
    server.reset().await;
    Mock::given(method("GET")).and(path("/api/agents"))
        .respond_with(ResponseTemplate::new(200).set_body_json(directory(vec![peer("best", 1, 4.0, 0)])))
        .mount(&server).await;
    Mock::given(method("POST")).and(path("/api/peer-messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id":"original-42950a15","status":"queued"})))
        .mount(&server).await;
    assert!(retry_route(&root, &sender).await.unwrap().is_some());
    let original = server.received_requests().await.unwrap().into_iter()
        .find(|request| request.method == "POST").unwrap();
    let original: crate::cloud::peer_mailbox::PeerSend = serde_json::from_slice(&original.body).unwrap();

    let age = Duration::hours(17).num_seconds();
    let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    conn.execute("UPDATE peer_message_outbox SET created_at=?1", [Utc::now().timestamp() - age]).unwrap();
    let tasks = crate::store::open_task_store(&root).unwrap();
    let mut task = tasks.get("cas-retry").unwrap();
    task.assignee = Some("staffed-worker".into());
    tasks.update(&task).unwrap();
    let reused = retry_route(&root, &sender).await.unwrap().unwrap();
    assert!(reused.contains("original-42950a15"), "{reused}");
    assert!(reused.split(|character: char| !character.is_ascii_digit())
        .filter_map(|value| value.parse::<i64>().ok()).any(|value| (age..age + 60).contains(&value)), "{reused}");
    assert_eq!(server.received_requests().await.unwrap().iter().filter(|request| request.method == "POST").count(), 1);

    task.assignee = None;
    tasks.update(&task).unwrap();
    server.reset().await;
    Mock::given(method("GET")).and(path("/api/agents"))
        .respond_with(ResponseTemplate::new(200).set_body_json(directory(vec![peer("best", 1, 4.0, 0)])))
        .mount(&server).await;
    Mock::given(method("POST")).and(path("/api/peer-messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id":"replacement-ask","status":"queued"})))
        .mount(&server).await;
    assert!(retry_route(&root, &sender).await.unwrap().is_some());
    assert!(retry_route(&root, &sender).await.unwrap().unwrap().contains("replacement-ask"));
    let posts: Vec<_> = server.received_requests().await.unwrap().into_iter()
        .filter(|request| request.method == "POST").collect();
    assert_eq!(posts.len(), 1);
    let replacement: crate::cloud::peer_mailbox::PeerSend = serde_json::from_slice(&posts[0].body).unwrap();
    assert_eq!(replacement.recipient_agent_id, original.recipient_agent_id);
    assert_ne!(replacement.dedupe_key, original.dedupe_key);
    let previous: String = conn.query_row("SELECT state FROM peer_message_outbox WHERE cloud_id='original-42950a15'", [], |row| row.get(0)).unwrap();
    assert_eq!(previous, "abandoned");
}

async fn accept_route(
    server: &MockServer, root: &Path, sender: &cas_types::Agent, id: &str, recipe: Recipe,
) -> crate::cloud::peer_mailbox::PeerSend {
    server.reset().await;
    Mock::given(method("GET")).and(path("/api/agents"))
        .respond_with(ResponseTemplate::new(200).set_body_json(directory(vec![peer("best", 1, 4.0, 0)])))
        .mount(server).await;
    Mock::given(method("POST")).and(path("/api/peer-messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id": id, "status": "queued"})))
        .mount(server).await;
    let (route_root, route_sender) = (root.to_path_buf(), sender.clone());
    assert!(tokio::task::spawn_blocking(move || route(
        &route_root, &route_sender, "cas-retry", None, &recipe, &Default::default(),
        &crate::factory_build_guard::evaluate(8, Some(24.0), 5, 1, 5),
    )).await.unwrap().unwrap().is_some());
    let post = server.received_requests().await.unwrap().into_iter()
        .find(|request| request.method == "POST").unwrap();
    serde_json::from_slice(&post.body).unwrap()
}

fn spawn_session(root: &Path, task: &str) -> Option<String> {
    use rusqlite::OptionalExtension;
    rusqlite::Connection::open(root.join("cas.db")).unwrap()
        .query_row("SELECT factory_session FROM spawn_queue WHERE task_id=?1", [task], |row| row.get(0))
        .optional().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn daemon_reroutes_then_staffs_an_unstaffed_route_at_its_lifetime() {
    let server = MockServer::start().await;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_BUILD_GUARD", "off");
    let (root, sender) = failed_route_fixture(&server, env.home()).await;
    let original = accept_route(&server, &root, &sender, "original-42950a15", Recipe::default()).await;
    let agents = crate::store::open_agent_store(&root).unwrap();
    for index in 0..8 {
        let mut worker = cas_types::Agent::new(format!("worker-{index}"), format!("worker-{index}"));
        worker.role = cas_types::AgentRole::Worker;
        agents.register(&worker).unwrap();
    }
    let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    let age = |conn: &rusqlite::Connection| conn.execute("UPDATE peer_message_outbox SET created_at=?1 WHERE state='sent'",
        [Utc::now().timestamp() - Duration::hours(17).num_seconds()]).unwrap();
    age(&conn);
    let tick = |root: std::path::PathBuf| tokio::task::spawn_blocking(move || {
        crate::cloud::peer_mailbox::PeerMailboxRuntime::start(&root, "local").unwrap().tick_blocking();
    });

    // Local capacity is full: the daemon retires the ask and re-routes it.
    server.reset().await;
    Mock::given(method("GET")).and(path("/api/agents"))
        .respond_with(ResponseTemplate::new(200).set_body_json(directory(vec![peer("best", 1, 4.0, 0)])))
        .mount(&server).await;
    Mock::given(method("POST")).and(path("/api/peer-messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id": "replacement-ask", "status": "queued"})))
        .mount(&server).await;
    tick(root.clone()).await.unwrap();
    let state: String = conn.query_row("SELECT state FROM peer_message_outbox WHERE cloud_id='original-42950a15'", [], |row| row.get(0)).unwrap();
    assert_eq!(state, "abandoned");
    let posts: Vec<_> = server.received_requests().await.unwrap().into_iter()
        .filter(|request| request.method == "POST" && request.url.path() == "/api/peer-messages").collect();
    assert_eq!(posts.len(), 1);
    let replacement: crate::cloud::peer_mailbox::PeerSend = serde_json::from_slice(&posts[0].body).unwrap();
    assert_eq!(replacement.recipient_agent_id, original.recipient_agent_id);
    assert_eq!(spawn_session(&root, "cas-retry"), None);

    // A slot frees up: the next expired ask is staffed locally instead.
    for index in 0..8 {
        let mut worker = agents.get(&format!("worker-{index}")).unwrap();
        worker.status = cas_types::AgentStatus::Shutdown;
        agents.update(&worker).unwrap();
    }
    age(&conn);
    tick(root.clone()).await.unwrap();
    let state: String = conn.query_row("SELECT state FROM peer_message_outbox WHERE cloud_id='replacement-ask'", [], |row| row.get(0)).unwrap();
    assert_eq!(state, "abandoned");
    assert_eq!(spawn_session(&root, "cas-retry").as_deref(), Some("local"));
}

#[tokio::test(flavor = "multi_thread")]
async fn accepted_route_releases_local_dispatch_when_peer_departs() {
    for (peers, in_flight, retained, assignee) in [
        (vec![], false, false, None),
        (vec![peer("best", 1, 4.0, 1372)], false, false, None),
        (vec![peer("best", 0, 4.0, 0)], false, true, None),
        (vec![], true, true, None),
        (vec![], false, false, Some("clever-eagle-88")),
    ] {
        let server = MockServer::start().await;
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let (root, sender) = failed_route_fixture(&server, env.home()).await;
        server.reset().await;
        Mock::given(method("GET")).and(path("/api/agents"))
            .respond_with(ResponseTemplate::new(200).set_body_json(directory(vec![peer("best", 1, 4.0, 0)]))).mount(&server).await;
        Mock::given(method("POST")).and(path("/api/peer-messages"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id":"accepted-route","status":"queued"}))).mount(&server).await;
        assert!(retry_route(&root, &sender).await.unwrap().is_some());
        if in_flight {
            let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
            conn.execute("UPDATE peer_message_outbox SET cloud_id=NULL,state='retrying',last_error=NULL,next_attempt_at=?1", [Utc::now().timestamp() + 120]).unwrap();
        }
        if let Some(assignee) = assignee {
            let tasks = crate::store::open_task_store(&root).unwrap();
            let mut task = tasks.get("cas-retry").unwrap();
            task.assignee = Some(assignee.into());
            tasks.update(&task).unwrap();
        }
        server.reset().await;
        Mock::given(method("GET")).and(path("/api/agents"))
            .respond_with(ResponseTemplate::new(200).set_body_json(directory(peers))).mount(&server).await;
        assert_eq!(retry_route(&root, &sender).await.unwrap().is_some(), retained);
        assert_eq!(retry_route(&root, &sender).await.unwrap().is_some(), retained);
        assert_eq!(server.received_requests().await.unwrap().iter().filter(|r| r.method == "POST").count(), 0);
    }
}

/// cas-db5c: a parked task whose accepted route points at a receiver last seen days ago.
/// The spawn must refuse naming that receiver and its age, not echo the old route as live.
#[tokio::test(flavor = "multi_thread")]
async fn spawn_on_parked_task_refuses_a_route_whose_receiver_is_gone_cas_db5c() {
    let server = MockServer::start().await;
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (root, sender) = failed_route_fixture(&server, env.home()).await;
    server.reset().await;
    let receiver = peer("best", 1, 4.0, 0);
    let candidate = format!("{}@{}", receiver["name"].as_str().unwrap(), receiver["metadata"]["hostname"].as_str().unwrap());
    Mock::given(method("GET")).and(path("/api/agents"))
        .respond_with(ResponseTemplate::new(200).set_body_json(directory(vec![receiver]))).mount(&server).await;
    Mock::given(method("POST")).and(path("/api/peer-messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id":"accepted-route","status":"queued"}))).mount(&server).await;
    assert!(retry_route(&root, &sender).await.unwrap().is_some());

    let tasks = crate::store::open_task_store(&root).unwrap();
    let mut task = tasks.get("cas-retry").unwrap();
    let observed = (Utc::now() - Duration::seconds(453_531)).to_rfc3339();
    task.notes = task.notes.lines().map(|line| match line.strip_prefix(ROUTE_MARKER) {
        Some(plan) => {
            let mut plan: serde_json::Value = serde_json::from_str(plan).unwrap();
            plan["observed_at"] = observed.clone().into();
            format!("{ROUTE_MARKER}{plan}")
        }
        None => line.to_string(),
    }).collect::<Vec<_>>().join("\n");
    task.status = cas_types::TaskStatus::AwaitingMerge;
    task.assignee = Some("clever-eagle-88".into());
    tasks.update(&task).unwrap();

    server.reset().await;
    Mock::given(method("GET")).and(path("/api/agents"))
        .respond_with(ResponseTemplate::new(200).set_body_json(directory(vec![]))).mount(&server).await;
    let refusal = retry_route(&root, &sender).await.expect_err("no live receiver must refuse");
    assert!(refusal.contains(&candidate), "{refusal}");
    let age = refusal.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse::<i64>().ok()).max().unwrap();
    assert!((453_531..453_531 + 60).contains(&age), "{refusal}");

    // The refusal changes nothing: the route stays owned and nothing is resent.
    let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    let state: String = conn.query_row("SELECT state FROM peer_message_outbox", [], |r| r.get(0)).unwrap();
    assert_ne!(state, "abandoned");
    let task = tasks.get("cas-retry").unwrap();
    assert!(task.notes.lines().any(|line| line.starts_with(ROUTE_MARKER)));
    assert_eq!(server.received_requests().await.unwrap().iter().filter(|r| r.method == "POST").count(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn cas_656d_persistent_send_failure_expires_and_restores_local_fallback() {
    let server = MockServer::start().await;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_USER_CLOUD_JSON", env.home().join("no-cloud.json"));
    let (root, sender) = failed_route_fixture(&server, env.home()).await;
    let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    for attempt in 1..=3 {
        conn.execute("UPDATE peer_message_outbox SET next_attempt_at=0", []).unwrap();
        let result = retry_route(&root, &sender).await;
        if attempt < 3 {
            assert!(result.is_err(), "transient failure {attempt}: {result:?}");
        } else {
            assert!(matches!(result, Ok(None)), "persistent send failure must release local admission: {result:?}");
        }
    }
    let task = crate::store::open_task_store(&root).unwrap().get("cas-retry").unwrap();
    assert!(task.notes.contains("BUILD_ROUTE_EXPIRED:") && task.notes.contains("cause=send_failed"), "{}", task.notes);
    let status = crate::cloud::peer_mailbox::outbox_status_text(&root, "peer-outbox:1").unwrap().unwrap();
    assert!(status.contains("abandoned") && status.contains("attempts: 3"), "{status}");
    assert!(retry_route(&root, &sender).await.unwrap().is_none(), "expired routes must not replay");
}

#[tokio::test(flavor = "multi_thread")]
async fn cas_656d_mailbox_cancels_obsolete_routes_before_the_retry_is_due() {
    let server = MockServer::start().await;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_USER_CLOUD_JSON", env.home().join("no-cloud.json"));
    for case in ["revalidation-error", "due-revalidation-error", "disabled", "assigned", "batch", "interrupted-cancel", "platform-pinned", "live", "departed", "unavailable"] {
        server.reset().await;
        let project = env.home().join(case);
        std::fs::create_dir_all(&project).unwrap();
        let (root, sender) = failed_route_fixture(&server, &project).await;
        assert!(retry_route(&root, &sender).await.is_err());
        let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        conn.execute("UPDATE peer_message_outbox SET next_attempt_at=?1", [Utc::now().timestamp() + 3600]).unwrap();
        match case {
            "disabled" => {
                let mut config = crate::config::Config::load(&root).unwrap();
                config.set("factory.auto_route_builds", "false").unwrap();
                config.save(&root).unwrap();
            }
            "assigned" | "interrupted-cancel" => {
                let tasks = crate::store::open_task_store(&root).unwrap();
                let mut task = tasks.get("cas-retry").unwrap();
                task.assignee = Some("local-worker".into());
                tasks.update(&task).unwrap();
                if case == "interrupted-cancel" {
                    crate::cloud::peer_mailbox::cancel_build_route(&root, &sender.id, &format!("build-route:{REPO}:cas-retry"), None).unwrap();
                }
            }
            "platform-pinned" => {
                let tasks = crate::store::open_task_store(&root).unwrap();
                let mut task = tasks.get("cas-retry").unwrap();
                task.title = format!("macOS: {}", task.title);
                tasks.update(&task).unwrap();
            }
            "live" => {}
            "departed" => {
                Mock::given(method("GET")).and(path("/api/agents"))
                    .respond_with(ResponseTemplate::new(200).set_body_json(directory(vec![peer("best", 3, 4.0, 400)])))
                    .with_priority(1).mount(&server).await;
            }
            "unavailable" => {
                Mock::given(method("GET")).and(path("/api/agents"))
                    .respond_with(ResponseTemplate::new(500)).with_priority(1).mount(&server).await;
                let tasks = crate::store::open_task_store(&root).unwrap();
                let mut task = tasks.get("cas-retry").unwrap();
                let plan: serde_json::Value = task.notes.lines()
                    .find_map(|line| serde_json::from_str(line.strip_prefix(ROUTE_MARKER)?).ok()).unwrap();
                let observed = plan["observed_at"].as_str().unwrap().to_string();
                task.notes = task.notes.replace(&observed, &(Utc::now() - Duration::seconds(400)).to_rfc3339());
                tasks.update(&task).unwrap();
            }
            "revalidation-error" | "due-revalidation-error" => {
                let send_root = root.clone();
                assert!(tokio::task::spawn_blocking(move || crate::cloud::peer_mailbox::send_raw(
                    &send_root, "local-sup", "best", "ordinary peer retry", None, None, "best@best",
                )).await.unwrap().is_err());
                conn.execute("UPDATE peer_message_outbox SET next_attempt_at=0 WHERE id=2", []).unwrap();
                // Keep the route JSON valid/selectable, but make its typed
                // payload unreadable; the unrelated send behind it is due.
                conn.execute("UPDATE peer_message_outbox SET payload=json_remove(payload,'$.project_id') WHERE id=1", []).unwrap();
                if case == "due-revalidation-error" {
                    conn.execute("UPDATE peer_message_outbox SET next_attempt_at=0 WHERE id=1", []).unwrap();
                }
                server.reset().await;
                Mock::given(method("POST")).and(path("/api/peer-messages"))
                    .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id":"ordinary-sent", "status":"queued"})))
                    .mount(&server).await;
            }
            _ => {
                crate::store::open_spawn_queue_store(&root).unwrap().enqueue_spawn_with_task_queue(
                    1, &[], true, None, Some("local"), None, None, None, &["cas-retry".into()],
                ).unwrap();
            }
        }
        let runtime = crate::cloud::peer_mailbox::PeerMailboxRuntime::start(&root, "local").unwrap();
        tokio::task::spawn_blocking(move || runtime.tick_blocking()).await.unwrap();
        let status = crate::cloud::peer_mailbox::outbox_status_text(&root, "peer-outbox:1").unwrap().unwrap();
        if case.ends_with("revalidation-error") {
            let ordinary = crate::cloud::peer_mailbox::outbox_status_text(&root, "peer-outbox:2").unwrap().unwrap();
            assert!(ordinary.contains(": sent"), "one bad route must not block ordinary peer retries: {ordinary}");
            assert!(status.contains("retrying") && status.contains("attempts: 1"), "bad route must remain pending: {status}");
            assert_eq!(server.received_requests().await.unwrap().iter().filter(|r| r.method == "POST" && r.url.path() == "/api/peer-messages").count(), 1);
            continue;
        }
        let notes = crate::store::open_task_store(&root).unwrap().get("cas-retry").unwrap().notes;
        if case == "live" {
            assert!(status.contains("retrying") && !notes.contains(EXPIRED_MARKER), "a live receiver keeps the ask: {status}");
            continue;
        }
        assert!(status.contains("abandoned"), "{case}: cancel eagerly without another spawn or due retry: {status}");
        assert!(notes.contains(EXPIRED_MARKER), "{case}");
        if case == "interrupted-cancel" { assert!(notes.contains("cause=staffed_locally"), "{notes}"); }
        if matches!(case, "departed" | "unavailable") { assert!(notes.contains("cause=peer departed"), "{case}: {notes}"); }
        assert_eq!(server.received_requests().await.unwrap().iter().filter(|r| r.method == "POST" && r.url.path() == "/api/peer-messages").count(), 1, "{case}: no obsolete retry may send");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cas_d1fe_routes_admission_overflow_once_and_preserves_local_fallbacks() {
    let server = MockServer::start().await;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_USER_CLOUD_JSON", env.home().join("no-cloud.json"));
    let root = crate::store::init_cas_dir(env.home()).unwrap();
    crate::cloud::set_canonical_id_in_config_toml(&root, REPO).unwrap();
    let cloud = crate::cloud::CloudConfig {
        endpoint: server.uri(),
        token: Some("synthetic-test-token".into()),
        ..Default::default()
    };
    cloud.save_to_cas_dir(&root).unwrap();
    let mut sender = cas_types::Agent::new("local-sup".into(), "local-sup".into());
    sender.role = cas_types::AgentRole::Supervisor;
    sender.factory_session = Some("local-factory".into());
    sender.metadata.insert("hostname".into(), "local".into());
    crate::store::open_agent_store(&root)
        .unwrap()
        .register(&sender)
        .unwrap();
    let tasks = crate::store::open_task_store(&root).unwrap();
    let sample_only = |age| {
        let mut row = peer("best", 3, 4.0, age);
        row["last_heartbeat"] = Utc::now().to_rfc3339().into();
        row
    };
    let mut teammate = peer("best", 3, 4.0, 0);
    teammate["user_id"] = "other-owner".into();
    let mut unknown_owner = peer("best", 3, 4.0, 0);
    unknown_owner.as_object_mut().unwrap().remove("user_id");
    // The peer's newest pull predates Cloud's acceptance of the task.
    let mut behind = peer("lagging", 3, 4.0, 0);
    let mut capacity: serde_json::Value =
        serde_json::from_str(behind["metadata"][CAPACITY_META].as_str().unwrap()).unwrap();
    capacity["pulled_at"] = (Utc::now() - Duration::hours(2)).to_rfc3339().into();
    behind["metadata"][CAPACITY_META] = capacity.to_string().into();
    // cas-23a6: the routed task's notes alone exceed Cloud's body cap.
    let long_notes = "qa impact row\n".repeat(5_000);
    for (case, peers, off, note, expect_route) in [
        (
            "fresh",
            vec![
                peer("few", 1, 1.0, 0),
                peer("busy", 3, 8.0, 0),
                peer("best", 3, 4.0, 0),
            ],
            false,
            long_notes.as_str(),
            true,
        ),
        ("absent", vec![], false, "", false),
        ("pinned-here", vec![], false, "", false),
        ("stale", vec![peer("best", 3, 4.0, 91)], false, "", false),
        // cas-25ad: Dec 16 8:12 AM, a peer gone 1,131 s is no receiver to wait for.
        ("departed", vec![peer("best", 3, 4.0, 1131)], false, "", false),
        ("future", vec![peer("best", 3, 4.0, -30)], false, "", false),
        ("old-sample", vec![sample_only(91)], false, "", false),
        ("future-sample", vec![sample_only(-30)], false, "", false),
        ("saturated", vec![peer("best", 0, 4.0, 0)], false, "", false),
        (
            "saturated-and-stale",
            vec![peer("busy", 0, 4.0, 0), peer("best", 3, 4.0, 91)],
            false,
            "",
            false,
        ),
        ("healthy", vec![peer("best", 3, 4.0, 0)], false, "", false),
        ("off", vec![peer("best", 3, 4.0, 0)], true, "", false),
        ("teammate", vec![teammate], false, "", false),
        ("unknown-owner", vec![unknown_owner], false, "", false),
        ("behind", vec![behind], false, "", false),
        ("unpushed", vec![peer("caught-up", 3, 4.0, 0)], false, "", false),
        (
            "pingpong",
            vec![peer("best", 3, 4.0, 0)],
            false,
            "build-route:github.com/acme/widgets:cas-pingpong from another-machine",
            false,
        ),
    ] {
        server.reset().await;
        Mock::given(method("GET"))
            .and(path("/api/agents"))
            .respond_with(ResponseTemplate::new(200).set_body_json(directory(peers)))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/peer-messages"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"id": format!("message-{case}"), "status": "queued"}),
            ))
            .mount(&server)
            .await;
        let mut task = cas_types::Task::new(format!("cas-{case}"), "Compile change".into());
        task.description = "Full task description".into();
        task.notes = note.into();
        if case == "pinned-here" {
            task.title = format!("{}: compile change", std::env::consts::OS);
        }
        tasks.add(&task).unwrap();
        if case != "unpushed" { synced(&root, &task.id); }
        let config: crate::config::Config =
            toml::from_str(&format!("[factory]\nauto_route_builds = {}\n", !off)).unwrap();
        let config = config.factory();
        let guard = if case == "healthy" {
            crate::factory_build_guard::evaluate(8, Some(1.0), 0, 1, 5)
        } else {
            crate::factory_build_guard::evaluate(8, Some(24.0), 5, 1, 5)
        };
        let (root_copy, sender_copy, id) = (root.clone(), sender.clone(), task.id.clone());
        let outcome = tokio::task::spawn_blocking(move || {
            route(
                &root_copy,
                &sender_copy,
                &id,
                Some("Supervisor full brief"),
                &sonnet_high(),
                &config,
                &guard,
            )
        })
        .await
        .unwrap();
        let expect_stale_refusal =
            matches!(case, "stale" | "old-sample" | "saturated-and-stale");
        assert_eq!(outcome.is_err(), expect_stale_refusal, "{case}: {outcome:?}");
        if let Err(refusal) = &outcome {
            let candidate = format!("{0}@{0}", "best");
            assert!(refusal.contains(&candidate), "{refusal}");
            let age = refusal.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse::<i64>().ok()).max().unwrap();
            assert!((91..91 + 60).contains(&age), "{refusal}");
        }
        let outcome = outcome.unwrap_or(None);
        assert_eq!(outcome.is_some(), expect_route, "{case}: {outcome:?}");
        if let Some(receipt) = outcome {
            assert!(
                receipt.contains("best")
                    && receipt.contains("3 free slots")
                    && receipt.contains("0.50"),
                "{receipt}"
            );
            let updated = tasks.get(&task.id).unwrap();
            assert!(updated.assignee.is_none());
            assert!(updated.notes.contains("build-route:") && updated.notes.contains("best"));
            let noted = updated.notes.lines().find_map(|line| {
                serde_json::from_str::<RoutePlan>(line.strip_prefix(ROUTE_MARKER)?).ok()
            }).unwrap();
            assert_eq!(noted.recipe, sonnet_high(), "{case}: BUILD_ROUTE note carries the recipe");
            let (root_copy, sender_copy, id) = (root.clone(), sender.clone(), task.id.clone());
            tokio::task::spawn_blocking(move || {
                route(
                    &root_copy,
                    &sender_copy,
                    &id,
                    None,
                    &Recipe::default(),
                    &Default::default(),
                    &crate::factory_build_guard::evaluate(8, Some(24.0), 5, 1, 5),
                )
            })
            .await
            .unwrap()
            .unwrap();
        }
        let sends = server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|r| r.method == "POST" && r.url.path() == "/api/peer-messages")
            .collect::<Vec<_>>();
        assert_eq!(
            sends.len(),
            usize::from(expect_route),
            "{case}: no duplicate route"
        );
        if expect_route {
            let body: serde_json::Value = serde_json::from_slice(&sends[0].body).unwrap();
            assert_eq!(body["recipient_agent_id"], "best");
            let text = body["body"].as_str().unwrap();
            assert!(text.chars().count() <= crate::cloud::peer_mailbox::CLOUD_BODY_MAX_CHARS);
            assert!(text.contains(&task.id));
            assert!(
                body["body"]
                    .as_str()
                    .unwrap()
                    .contains("Full task description")
            );
            assert!(
                body["body"]
                    .as_str()
                    .unwrap()
                    .contains("Supervisor full brief")
            );
            assert!(body["body"].as_str().unwrap().contains("ask"));
            for value in ["claude", "claude-sonnet-5-5", "high"] {
                assert!(text.contains(value), "{case}: route brief carries {value}");
            }
            assert_eq!(
                body["dedupe_key"],
                format!("build-route:{REPO}:{}", task.id)
            );
        } else {
            assert_eq!(tasks.get(&task.id).unwrap().notes, note);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cas_d1fe_expired_and_disabled_routes_release_local_admission() {
    let server = MockServer::start().await;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_USER_CLOUD_JSON", env.home().join("no-cloud.json"));
    for case in [
        "absent",
        "stale-sample",
        "old-route",
        "disabled",
    ] {
        server.reset().await;
        let project = env.home().join(case);
        std::fs::create_dir_all(&project).unwrap();
        let root = crate::store::init_cas_dir(&project).unwrap();
        crate::cloud::set_canonical_id_in_config_toml(&root, REPO).unwrap();
        crate::cloud::CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".into()),
            ..Default::default()
        }
        .save_to_cas_dir(&root)
        .unwrap();
        let mut sender = cas_types::Agent::new("local-sup".into(), "local-sup".into());
        sender.role = cas_types::AgentRole::Supervisor;
        sender.factory_session = Some("local".into());
        crate::store::open_agent_store(&root)
            .unwrap()
            .register(&sender)
            .unwrap();
        Mock::given(method("GET"))
            .and(path("/api/agents"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(directory(vec![peer("best", 3, 4.0, 0)])),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/peer-messages"))
            .respond_with(
                ResponseTemplate::new(503)
                    .set_body_json(serde_json::json!({"id": "sent", "status": "queued"})),
            )
            .mount(&server)
            .await;
        let tasks = crate::store::open_task_store(&root).unwrap();
        tasks
            .add(&cas_types::Task::new(
                "cas-release".into(),
                "Release expired route".into(),
            ))
            .unwrap();
        synced(&root, "cas-release");
        let invoke = |root: std::path::PathBuf, sender: cas_types::Agent, off: bool| {
            tokio::task::spawn_blocking(move || {
                let config = crate::config::FactoryConfig {
                    auto_route_builds: !off,
                    ..Default::default()
                };
                route(
                    &root,
                    &sender,
                    "cas-release",
                    None,
                    &Recipe::default(),
                    &config,
                    &crate::factory_build_guard::evaluate(8, Some(24.0), 5, 1, 5),
                )
            })
        };
        let initial = invoke(root.clone(), sender.clone(), false).await.unwrap();
        assert!(initial.is_err());
        if case == "old-route" {
            let mut task = tasks.get("cas-release").unwrap();
            task.notes = task
                .notes
                .lines()
                .map(|line| {
                    if let Some(json) = line.strip_prefix(ROUTE_MARKER) {
                        let mut value: serde_json::Value = serde_json::from_str(json).unwrap();
                        value["created_at"] =
                            (Utc::now() - Duration::minutes(16)).to_rfc3339().into();
                        format!("{ROUTE_MARKER}{value}")
                    } else {
                        line.to_string()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            tasks.update(&task).unwrap();
        }
        server.reset().await;
        let mut remote = peer("best", 3, 4.0, if case == "stale-sample" { 91 } else { 0 });
        remote["last_heartbeat"] = Utc::now().to_rfc3339().into();
        let peers = if case == "absent" {
            vec![]
        } else {
            vec![remote]
        };
        Mock::given(method("GET"))
            .and(path("/api/agents"))
            .respond_with(ResponseTemplate::new(200).set_body_json(directory(peers)))
            .mount(&server)
            .await;
        let result = invoke(root.clone(), sender, case.ends_with("disabled"))
            .await
            .unwrap()
            .unwrap();
        assert!(
            result.is_none(),
            "{case}: route must release instead of replay: {result:?}"
        );
        let updated = tasks.get("cas-release").unwrap();
        assert!(updated.notes.lines().any(|line| line.starts_with(EXPIRED_MARKER)), "{case}");
        assert!(updated.assignee.is_none());
        let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        let state: String = conn.query_row("SELECT state FROM peer_message_outbox", [], |row| row.get(0)).unwrap();
        assert_eq!(state, "abandoned", "{case}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cas_d1fe_bursts_route_to_each_peer_at_most_once_per_window() {
    let server = MockServer::start().await;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_USER_CLOUD_JSON", env.home().join("no-cloud.json"));
    let root = crate::store::init_cas_dir(env.home()).unwrap();
    crate::cloud::set_canonical_id_in_config_toml(&root, REPO).unwrap();
    crate::cloud::CloudConfig {
        endpoint: server.uri(),
        token: Some("test-token".into()),
        ..Default::default()
    }
    .save_to_cas_dir(&root)
    .unwrap();
    let mut sender = cas_types::Agent::new("local-sup".into(), "local-sup".into());
    sender.role = cas_types::AgentRole::Supervisor;
    sender.factory_session = Some("local".into());
    crate::store::open_agent_store(&root)
        .unwrap()
        .register(&sender)
        .unwrap();
    Mock::given(method("GET"))
        .and(path("/api/agents"))
        .respond_with(ResponseTemplate::new(200).set_body_json(directory(vec![
            peer("best", 3, 4.0, 0),
            peer("other", 2, 1.0, 0),
        ])))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/peer-messages"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"id": "sent", "status": "queued"})),
        )
        .mount(&server)
        .await;
    for (id, recipient) in [
        ("cas-first", Some("best@best")),
        ("cas-second", Some("other@other")),
        ("cas-third", None),
    ] {
        crate::store::open_task_store(&root)
            .unwrap()
            .add(&cas_types::Task::new(id.into(), "Burst task".into()))
            .unwrap();
        synced(&root, id);
        let (root, sender) = (root.clone(), sender.clone());
        let result = tokio::task::spawn_blocking(move || {
            route(
                &root,
                &sender,
                id,
                None,
                &Recipe::default(),
                &Default::default(),
                &crate::factory_build_guard::evaluate(8, Some(24.0), 5, 1, 5),
            )
        })
        .await
        .unwrap()
        .unwrap();
        match recipient {
            Some(recipient) => assert!(
                result
                    .as_deref()
                    .is_some_and(|text| text.contains(recipient)),
                "{id}: {result:?}"
            ),
            None => assert!(result.is_none(), "{id}: {result:?}"),
        }
    }
    // A caller that passed selection before another spawn committed must
    // still lose at the durable outbox's atomic cooldown check.
    let sent = server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .find(|request| request.method == "POST" && request.url.path() == "/api/peer-messages")
        .unwrap();
    let mut raced: crate::cloud::peer_mailbox::PeerSend =
        serde_json::from_slice(&sent.body).unwrap();
    raced.dedupe_key = format!("build-route:{REPO}:cas-raced");
    let error = tokio::task::spawn_blocking(move || {
        crate::cloud::peer_mailbox::send_build_route(&root, raced, "best@best")
    })
    .await
    .unwrap()
    .unwrap_err();
    assert!(
        matches!(
            error,
            crate::cloud::peer_mailbox::PeerSendError::BuildRouteCooldown(_)
        ),
        "{error}"
    );
}

// Keep the subprocess test's name and access to the routing fixtures.
include!("../../tests/factory_build_routing/cross_layer.rs");
