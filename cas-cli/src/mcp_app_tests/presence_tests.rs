//! MCP tests from `crates/cas-mcp-server/src/daemon_tests/presence_tests.rs` that need the `cas` application.
//!
//! cas-f707: cloud presence driven through the embedded daemon, against a
//! stateful fake of the Cassy Cloud agent registry. The daemon's own entry
//! points run here (SessionStart, the heartbeat tick, `bind_heartbeat`), not
//! the library calls they make.

use cas_types::Task;
use std::path::{Path, PathBuf};
use crate::cloud::presence::{self, PresenceState};
use crate::cloud::{CloudConfig, PROJECT_SCOPE_KEY};
use crate::cloud::peers::{META_CANONICAL_ID, META_FACTORY_SESSION, META_FOCUS, META_SUPERSEDES};
use crate::mcp::daemon::{
    EmbeddedDaemon, EmbeddedDaemonConfig, PID_STARTTIME_KEY, PPID_STARTTIME_KEY,
    read_pid_starttime, register_session_start_agent, stamp_pid_fingerprint,
};
use crate::mcp::socket::{DaemonEvent, DaemonResponse};
use crate::mcp::tools::core::workflow_bindings::test_fixtures::FactoryTestHost;
use crate::store::{init_cas_dir, open_agent_store};
use crate::test_env_guard::TestEnvGuard;
use crate::types::{Agent, AgentRole, AgentStatus};
use chrono::Utc;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};
pub(super) use crate::mcp::test_fixtures::presence_tests::*;
const SESSION: &str = "cassy-f707-session";

#[derive(Default)]
struct Registry {
    /// Registrations still to refuse with 503.
    reject_registrations: u32,
    /// When true, `/shutdown` answers 503 so tests can exercise degraded Cloud cleanup.
    reject_shutdowns: bool,
    agents: HashMap<String, Value>,
    registrations: Vec<Value>,
    shutdowns: Vec<String>,
    list_queries: Vec<String>,
    heartbeats: Vec<(String, u16)>,
    /// The `metadata` body of every heartbeat, in order.
    heartbeat_metadata: Vec<Value>,
    /// cas-66c7: when set, every request with another bearer token is
    /// refused with 401, as production refuses an invalid API key.
    valid_token: Option<String>,
    /// Requests refused for their token.
    rejected_tokens: Vec<String>,
}

/// The `/api/agents` routes of Cassy Cloud as shipped (cloud PR #153), with
/// state: register upserts; heartbeat answers 404 for an agent it does not
/// know and merges a `{"metadata": {...}}` body; list returns what was
/// registered, filtered by `?project=`.
#[derive(Clone, Default)]
struct FakeCloud(Arc<Mutex<Registry>>);

impl FakeCloud {
    fn state(&self) -> std::sync::MutexGuard<'_, Registry> {
        self.0.lock().unwrap()
    }
}

impl Respond for FakeCloud {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let mut state = self.state();
        let path = request.url.path().to_string();
        let now = chrono::Utc::now().to_rfc3339();
        if let Some(valid) = state.valid_token.clone() {
            let sent = request
                .headers
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_string();
            if sent != format!("Bearer {valid}") {
                state.rejected_tokens.push(sent);
                return ResponseTemplate::new(401).set_body_string(r#"{"error":"Invalid API key"}"#);
            }
        }
        match (request.method.as_str(), path.as_str()) {
            ("POST", "/api/agents/register") => {
                let body: Value = serde_json::from_slice(&request.body).unwrap();
                state.registrations.push(body.clone());
                if state.reject_registrations > 0 {
                    state.reject_registrations -= 1;
                    return ResponseTemplate::new(503).set_body_string("registry unavailable");
                }
                let id = body["id"].as_str().unwrap().to_string();
                let agent = json!({
                    "id": id,
                    "name": body["name"],
                    "agent_type": body["agent_type"],
                    "status": "active",
                    "pid": body["pid"],
                    "session_id": null,
                    "machine_id": body["machine_id"],
                    "last_heartbeat": now,
                    "active_tasks": 0,
                    "metadata": body["metadata"],
                });
                state.agents.insert(id, agent.clone());
                ResponseTemplate::new(200).set_body_json(json!({"status": "success", "agent": agent}))
            }
            ("GET", "/api/agents") => {
                state
                    .list_queries
                    .push(request.url.query().unwrap_or_default().to_string());
                let project = request
                    .url
                    .query_pairs()
                    .find(|(key, _)| key == "project")
                    .map(|(_, value)| value.to_string());
                let agents: Vec<Value> = state
                    .agents
                    .values()
                    .filter(|agent| {
                        project.as_deref().is_none_or(|project| {
                            agent["metadata"][META_CANONICAL_ID].as_str() == Some(project)
                        })
                    })
                    .cloned()
                    .collect();
                ResponseTemplate::new(200).set_body_json(json!({"agents": agents}))
            }
            ("POST", shutdown) if shutdown.ends_with("/shutdown") => {
                let id = shutdown.trim_start_matches("/api/agents/").trim_end_matches("/shutdown");
                state.shutdowns.push(id.to_string());
                if state.reject_shutdowns {
                    return ResponseTemplate::new(503).set_body_string("shutdown unavailable");
                }
                state.agents.remove(id);
                ResponseTemplate::new(200).set_body_json(json!({"released_locks": 0}))
            }
            ("POST", heartbeat) if heartbeat.ends_with("/heartbeat") => {
                let id = heartbeat
                    .trim_start_matches("/api/agents/")
                    .trim_end_matches("/heartbeat")
                    .to_string();
                let patch = serde_json::from_slice::<Value>(&request.body)
                    .ok()
                    .and_then(|body| body.get("metadata").cloned());
                if let Some(patch) = &patch {
                    state.heartbeat_metadata.push(patch.clone());
                }
                match state.agents.get_mut(&id) {
                    Some(agent) => {
                        agent["last_heartbeat"] = json!(now);
                        if let Some(Value::Object(patch)) = patch {
                            for (key, value) in patch {
                                agent["metadata"][key] = value;
                            }
                        }
                        let agent = agent.clone();
                        state.heartbeats.push((id, 200));
                        ResponseTemplate::new(200).set_body_json(agent)
                    }
                    None => {
                        state.heartbeats.push((id, 404));
                        ResponseTemplate::new(404).set_body_string("agent not found")
                    }
                }
            }
            _ => ResponseTemplate::new(404),
        }
    }
}

struct Fixture {
    _env: TestEnvGuard,
    cas_root: PathBuf,
    /// Another clone observes cloud registration without treating this
    /// project's own locally registered supervisor as a peer (cas-559c).
    peer_root: PathBuf,
    cloud: FakeCloud,
    _server: MockServer,
}

/// A project logged in to the fake cloud, with a factory session pinned to
/// `focus`, and a daemon for it.
async fn fixture(focus: &str) -> (Fixture, EmbeddedDaemon) {
    let server = MockServer::start().await;
    let cloud = FakeCloud::default();
    Mock::given(any())
        .respond_with(cloud.clone())
        .mount(&server)
        .await;

    let mut env = TestEnvGuard::temp_home();
    let home = env.home().to_path_buf();
    env.set("CAS_USER_CLOUD_JSON", home.join("no-user-cloud.json"));
    env.set("CAS_FACTORY_SESSION", SESSION);
    let cas_root = init_cas_dir(&home).unwrap();
    crate::cloud::set_canonical_id_in_config_toml(&cas_root, REPO).unwrap();
    let mut config = CloudConfig::default();
    config.endpoint = server.uri();
    config.token = Some("synthetic-test-token".to_string());
    config.save_to_cas_dir(&cas_root).unwrap();
    let peer_root = init_cas_dir(&home.join("peer-clone")).unwrap();
    crate::cloud::set_canonical_id_in_config_toml(&peer_root, REPO).unwrap();
    config.save_to_cas_dir(&peer_root).unwrap();
    assert!(
        crate::store::open_agent_store(&peer_root)
            .unwrap()
            .list(None)
            .unwrap()
            .is_empty()
    );

    let metadata_path = cas_runtime::factory_session::metadata_path(SESSION);
    std::fs::create_dir_all(metadata_path.parent().unwrap()).unwrap();
    let mut metadata = FactoryTestHost::create_metadata(
        SESSION,
        std::process::id(),
        "sup-f707",
        &[],
        None,
        Some(home.to_str().unwrap()),
    );
    metadata.pinned_epic_id = Some(focus.to_string());
    std::fs::write(&metadata_path, serde_json::to_string_pretty(&metadata).unwrap()).unwrap();

    let daemon = EmbeddedDaemon::new(EmbeddedDaemonConfig {
        cas_root: cas_root.clone(),
        index_code: false,
        ..Default::default()
    });
    (
        Fixture {
            _env: env,
            cas_root,
            peer_root,
            cloud,
            _server: server,
        },
        daemon,
    )
}

/// The harness PID the daemon treats as its own (`is_our_agent`).
fn our_cc_pid() -> u32 {
    #[cfg(unix)]
    {
        std::os::unix::process::parent_id()
    }
    #[cfg(not(unix))]
    {
        std::process::id()
    }
}

/// The SessionStart hook's own write. The hook commits the start and then
/// notifies the socket, which never starts a supervisor itself.
fn hook_start(cas_root: &Path, session_id: &str, name: &str) -> Option<Agent> {
    let store = open_agent_store(cas_root).unwrap();
    register_session_start_agent(
        cas_root,
        store.as_ref(),
        session_id,
        Some(name),
        Some("supervisor"),
        our_cc_pid(),
        None,
    )
    .ok()
    .map(|(agent, _)| agent)
}

async fn session_start(daemon: &EmbeddedDaemon, session_id: &str, name: &str) {
    hook_start(daemon.cas_root(), session_id, name);
    daemon
        .handle_socket_event(DaemonEvent::SessionStart {
            session_id: session_id.to_string(),
            agent_name: Some(name.to_string()),
            agent_role: Some("supervisor".to_string()),
            cc_pid: our_cc_pid(),
            clone_path: None,
        })
        .await;
    daemon.await_cloud_presence().await;
}

/// One daemon heartbeat tick, waiting for its cloud presence upkeep.
async fn heartbeat_tick(daemon: &EmbeddedDaemon) {
    // Settle any earlier kick first, so this tick is not skipped.
    daemon.await_cloud_presence().await;
    daemon.send_agent_heartbeat().await;
    daemon.await_cloud_presence().await;
}

fn peer_ids(cas_root: &Path, viewer: &str) -> Vec<(String, Option<String>)> {
    match crate::cloud::peers::discover_peers(cas_root, Some(viewer)).unwrap() {
        crate::cloud::peers::PeerDiscovery::Found { peers, .. } => peers
            .into_iter()
            .map(|peer| (peer.agent_id, peer.focus))
            .collect(),
        other => panic!("expected peers, got {other:?}"),
    }
}

#[tokio::test]
async fn cas_f707_daemon_retries_a_rejected_registration_and_reregisters_after_a_heartbeat_404() {
    let (fx, daemon) = fixture("cas-571d").await;
    fx.cloud.state().reject_registrations = 1;
    let me = "sup-f707-alpha";

    // SessionStart: the cloud refuses the first registration.
    session_start(&daemon, me, "alpha-sup").await;
    let record = presence::load(&fx.cas_root, me).expect("presence recorded");
    assert_eq!(record.state, PresenceState::Failing);
    assert!(
        record.cause.as_deref().unwrap_or_default().contains("503"),
        "{record:?}"
    );
    let shown = crate::cloud::peers::peers_section(&fx.cas_root, Some(me));
    // The display wraps; the cause's words survive in order.
    let words = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(words(&shown).contains(&words(record.cause.as_deref().expect("failed cause"))), "{shown}");
    assert!(peer_ids(&fx.peer_root, "someone-else").is_empty());

    // The next heartbeat tick retries and the cloud accepts it.
    heartbeat_tick(&daemon).await;
    let record = presence::load(&fx.cas_root, me).unwrap();
    assert_eq!(record.state, PresenceState::Registered, "{record:?}");
    assert_eq!(record.focus.as_deref(), Some("cas-571d"));
    assert_eq!(fx.cloud.state().registrations.len(), 2);

    // A registered agent's tick is a plain heartbeat.
    heartbeat_tick(&daemon).await;
    assert_eq!(fx.cloud.state().registrations.len(), 2);
    assert_eq!(fx.cloud.state().heartbeats.last(), Some(&(me.to_string(), 200)));

    // The cloud loses the agent: the heartbeat gets 404 and the daemon
    // registers it again within the same tick.
    fx.cloud.state().agents.clear();
    heartbeat_tick(&daemon).await;
    assert_eq!(fx.cloud.state().heartbeats.last(), Some(&(me.to_string(), 404)));
    assert_eq!(fx.cloud.state().registrations.len(), 3);
    assert_eq!(
        presence::load(&fx.cas_root, me).unwrap().state,
        PresenceState::Registered
    );

    // Discoverable by a peer, with its focus; registered in peers.
    assert_eq!(
        peer_ids(&fx.peer_root, "someone-else"),
        vec![(me.to_string(), Some("cas-571d".to_string()))]
    );
    let shown = crate::cloud::peers::peers_section(&fx.cas_root, Some(me));
    assert!(shown.contains("cas-571d"), "{shown}");

    // Every registration and list call carries the project scope; every
    // heartbeat re-binds the project and carries the factory session.
    let state = fx.cloud.state();
    for registration in &state.registrations {
        assert_eq!(registration[PROJECT_SCOPE_KEY], json!(REPO), "{registration}");
        assert_eq!(registration["metadata"][META_CANONICAL_ID], json!(REPO));
        assert_eq!(registration["metadata"][META_FACTORY_SESSION], json!(SESSION));
    }
    assert!(!state.heartbeat_metadata.is_empty());
    for beat in &state.heartbeat_metadata {
        assert_eq!(beat[META_CANONICAL_ID], json!(REPO), "{beat}");
        assert_eq!(beat[META_FACTORY_SESSION], json!(SESSION), "{beat}");
        assert_eq!(beat[META_FOCUS], json!("cas-571d"), "{beat}");
        assert_eq!(
            beat[crate::cloud::peers::META_HOSTNAME],
            json!(crate::cloud::peers::machine_label()),
            "{beat}"
        );
    }
    assert!(
        state
            .list_queries
            .iter()
            .all(|query| query.contains("project=github.com%2Facme%2Fwidgets")),
        "{:?}",
        state.list_queries
    );
}

#[tokio::test]
async fn cas_f707_eager_registration_path_pushes_to_the_cloud() {
    let (mut fx, daemon) = fixture("cas-571d").await;
    fx._env.set("CAS_AGENT_ROLE", "supervisor");
    let mut config = crate::config::Config::load(&fx.cas_root).unwrap();
    config.set("factory.slot_id", "second-supervisor").unwrap();
    config.save(&fx.cas_root).unwrap();
    let me = "sup-f707-eager";
    // The eager MCP registration writes the row, then hands the id to the
    // daemon (mcp/server register_agent_with_hints → bind_heartbeat).
    let store = crate::store::open_agent_store(&fx.cas_root).unwrap();
    let mut agent = Agent::new(me.to_string(), "eager-sup".to_string());
    agent.role = AgentRole::Supervisor;
    agent.pid = Some(our_cc_pid());
    stamp_pid_fingerprint(&mut agent, our_cc_pid());
    agent.machine_id = Some(Agent::get_or_generate_machine_id());
    agent.cc_session_id = Some("after-clear".into());
    store.register(&agent).unwrap();

    let daemon = Arc::new(daemon);
    daemon.bind_heartbeat(store.get(me).unwrap());
    daemon.await_cloud_presence().await;

    assert_eq!(fx.cloud.state().registrations.len(), 1);
    assert_eq!(fx.cloud.state().registrations[0]["factory_id"], "second-supervisor");
    assert_eq!(
        presence::load(&fx.cas_root, me).unwrap().state,
        PresenceState::Registered
    );
    assert_eq!(
        peer_ids(&fx.peer_root, "someone-else"),
        vec![(me.to_string(), Some("cas-571d".to_string()))]
    );

    #[cfg(unix)]
    {
        use crate::hooks::handlers::cleanup_agent_leases_for_end;
        use cas_mcp_server::server::release_front_session;
        use crate::supervisor_continuity::record_harness_end;

        let exit_reason = "exit";
        let exit = Some(exit_reason);
        crate::store::open_event_store(&fx.cas_root).unwrap();
        agent.machine_id = Some("previous-hostname".into());
        store.update(&agent).unwrap();
        let original = store.get(me).unwrap();
        release_front_session(&fx.cas_root, me, our_cc_pid(), original.pid_starttime).unwrap();
        cleanup_agent_leases_for_end(&fx.cas_root, me, exit).unwrap();
        cleanup_agent_leases_for_end(&fx.cas_root, "after-clear", Some("clear")).unwrap();
        assert!(store.get(me).is_err());
        let core = crate::mcp::CasCore::with_daemon(fx.cas_root.clone(), None, None);
        fx._env.set("CAS_FACTORY_SESSION", "other-pane");
        assert!(core.register_agent(me.into(), agent.name.clone(), None).is_err());
        fx._env.set("CAS_FACTORY_SESSION", SESSION);
        core.register_agent(me.into(), agent.name, None).unwrap();
        // The old front may still be draining. Its transport exit has
        // no authority over the new backend.
        let resumed = store.get(me).unwrap();
        release_front_session(&fx.cas_root, me, our_cc_pid(), original.pid_starttime).unwrap();
        assert!(store.shutdown_registration(&original, None).unwrap().is_none());
        store.unregister_registration(&original).unwrap();
        assert_eq!(store.get(me).unwrap().registered_at, resumed.registered_at);
        assert_eq!(resumed.cc_session_id.as_deref(), Some("after-clear"));
        assert!(!crate::cloud::shutdown::is_ended(&fx.cas_root, &resumed).unwrap());
        // A push carries the registration it was asked for: the replaced
        // one is refused even though its ID names a live successor.
        assert_eq!(presence::push_agent(&fx.cas_root, &original).unwrap().state, PresenceState::Failing);
        assert_eq!(presence::push_agent(&fx.cas_root, &resumed).unwrap().state, PresenceState::Registered);

        let registry = cas_store::SqliteAgentStore::open(&fx.cas_root).unwrap();
        let mut unrelated = original.clone();
        unrelated.registered_at -= chrono::Duration::seconds(1);
        assert!(record_harness_end(&fx.cas_root, "after-clear", Some(&unrelated), exit).unwrap().is_none());
        assert!(registry.current_supervisor_registration(&resumed).unwrap());
        let mut foreign = original.clone();
        foreign.pid = Some(std::process::id());
        assert!(record_harness_end(&fx.cas_root, "after-clear", Some(&foreign), exit).unwrap().is_none());
        assert!(registry.current_supervisor_registration(&resumed).unwrap());

        // The hook read the original registration before transport teardown.
        // Its terminal exit applies to the same transcript after recovery.
        let registrations = fx.cloud.state().registrations.len();
        crate::hooks::handlers::cleanup_observed_agent_leases(
            &fx.cas_root, "after-clear", exit, store.as_ref(), Some(original),
        ).unwrap();
        let (_, end) = registry.last_supervisor_end(me).unwrap().unwrap();
        assert_eq!(end.registered_at, resumed.registered_at.to_rfc3339());
        assert_eq!(end.reason, exit_reason);
        assert!(matches!(store.get(me), Err(cas_store::StoreError::NotFound(_))));
        assert!(crate::cloud::shutdown::is_ended(&fx.cas_root, &resumed).unwrap());
        assert!(core.register_agent(me.into(), resumed.name.clone(), None).is_err());
        let coordinator = presence::project_coordinator(&fx.cas_root).unwrap();
        crate::cloud::shutdown::drain(&fx.cas_root, &coordinator, Utc::now()).unwrap();
        assert_eq!(
            presence::register_now(&coordinator, &fx.cas_root, &resumed, Utc::now()).state,
            PresenceState::Failing,
        );
        assert_eq!(fx.cloud.state().registrations.len(), registrations);
        assert!(peer_ids(&fx.peer_root, "someone-else").is_empty());

        let start = read_pid_starttime(our_cc_pid()).unwrap();
        for (id, status, stamp) in [
            ("stale", AgentStatus::Stale, Some(start)),
            ("unstamped", AgentStatus::Active, None),
            ("recycled", AgentStatus::Active, Some(start + 1)),
            ("already-ended", AgentStatus::Active, Some(start)),
            ("transport-first", AgentStatus::Active, Some(start)),
            ("exit-first", AgentStatus::Active, Some(start)),
            ("deleted-before-lookup", AgentStatus::Active, Some(start)),
            ("deleted-after-lookup", AgentStatus::Active, Some(start)),
            ("plain-unregister", AgentStatus::Active, Some(start)),
        ] {
            let mut prior = resumed.clone();
            prior.id = id.into();
            prior.name = id.into();
            let session = if id == "deleted-before-lookup" { "rebound" } else { id };
            prior.cc_session_id = Some(session.into());
            prior.status = status;
            prior.metadata.remove(PPID_STARTTIME_KEY);
            if let Some(stamp) = stamp {
                prior.metadata.insert(PPID_STARTTIME_KEY.into(), stamp.to_string());
            }
            store.register(&prior).unwrap();
            match id {
                "transport-first" => {
                    registry.record_session_end(id, Some("front_transport_closed")).unwrap();
                    prior.name = "renamed-after-close".into();
                    store.update(&prior).unwrap();
                    cleanup_agent_leases_for_end(&fx.cas_root, id, exit).unwrap();
                }
                "deleted-after-lookup" => {
                    let observed = store.get(id).unwrap();
                    release_front_session(&fx.cas_root, id, prior.pid.unwrap(), prior.pid_starttime).unwrap();
                    assert!(record_harness_end(&fx.cas_root, id, Some(&observed), exit).unwrap().is_none());
                }
                "plain-unregister" => {
                    store.unregister(id).unwrap();
                    cleanup_agent_leases_for_end(&fx.cas_root, id, exit).unwrap();
                }
                "deleted-before-lookup" | "recycled" => {
                    release_front_session(&fx.cas_root, id, prior.pid.unwrap(), prior.pid_starttime).unwrap();
                    cleanup_agent_leases_for_end(&fx.cas_root, session, exit).unwrap();
                }
                _ => {
                    match id {
                        "already-ended" => registry.record_session_end(id, None).unwrap(),
                        "exit-first" => registry.record_session_end(id, exit).unwrap(),
                        _ => {}
                    }
                    release_front_session(&fx.cas_root, id, prior.pid.unwrap(), prior.pid_starttime).unwrap();
                }
            }
            let (_, end) = registry.last_supervisor_end(id).unwrap().unwrap();
            if id == "recycled" {
                assert!(cas_store::SupervisorLaneSnapshot::is_transport_reason(&end.reason));
            } else if matches!(id, "transport-first" | "exit-first" | "deleted-before-lookup"
                | "deleted-after-lookup" | "plain-unregister")
            {
                assert_eq!(end.reason, exit_reason, "{id}");
                assert_eq!(end.name, id, "preserve the first snapshot");
            }
            assert!(store.get(id).is_err());
            let reconnect = crate::mcp::CasCore::with_daemon(fx.cas_root.clone(), None, None);
            assert!(reconnect.register_agent(id.into(), prior.name, None).is_err(), "{id}");
            assert!(store.get(id).is_err());
            assert!(!fx.cloud.state().agents.contains_key(id));
        }
        // SessionEnd observed the first backend. A new backend under the
        // same harness retains the epoch and owns the leases at capture.
        let id = "backend-swap";
        let mut backend = resumed.clone();
        backend.id = id.into();
        backend.name = id.into();
        backend.cc_session_id = Some(id.into());
        backend.metadata.insert(PPID_STARTTIME_KEY.into(), start.to_string());
        backend.metadata.remove("recovered_session_end");
        store.register(&backend).unwrap();
        let observed = store.get(id).unwrap();
        let tasks = crate::store::open_task_store(&fx.cas_root).unwrap();
        let task = "cas-swap";
        tasks.add(&Task::new(task.into(), "Leased during swap".into())).unwrap();
        store.try_claim(task, id, 600, None).unwrap();
        store.try_claim_worktree("swap", id, 600).unwrap();
        store.add_working_epic(id, "cas-owner").unwrap();
        let mut epic = Task::new("cas-owner".into(), "Owner".into());
        epic.task_type = cas_types::TaskType::Epic;
        epic.epic_verification_owner = Some(id.into());
        tasks.add(&epic).unwrap();
        backend.pid = Some(i32::MAX as u32);
        backend.pid_starttime = Some(42);
        store.register(&backend).unwrap();
        assert_eq!(store.get(id).unwrap().registered_at, observed.registered_at);
        let mut other = observed.clone();
        other.ppid = Some(std::process::id());
        assert!(record_harness_end(&fx.cas_root, id, Some(&other), exit).unwrap().is_none());
        crate::supervisor_notices::orphan_epics(&fx.cas_root, &observed).unwrap();
        assert!(registry.current_supervisor_registration(&backend).unwrap());
        assert_eq!(tasks.get(&epic.id).unwrap().epic_verification_owner.as_deref(), Some(id));
        assert!(store.get_lease(task).unwrap().is_some());
        assert!(store.get_worktree_lease("swap").unwrap().is_some());
        let released = crate::hooks::handlers::cleanup_observed_agent_leases(
            &fx.cas_root, id, exit, store.as_ref(), Some(observed),
        ).unwrap();
        assert_eq!(released, [task]);
        assert!(store.get_lease(task).unwrap().is_none());
        assert!(store.get_worktree_lease("swap").unwrap().is_none());
        assert!(store.get_working_epics(id).unwrap().is_empty());
        assert!(tasks.get(&epic.id).unwrap().epic_verification_owner.is_none());
        assert!(store.get(id).is_err());
        assert_eq!(registry.last_supervisor_end(id).unwrap().unwrap().1.pid, backend.pid);

        // Commit the competing writer after authentication, just before
        // the real registration call. Both paths must lose without side effects.
        for cached in [false, true] {
            for race in ["exit", "successor", "same-id", "reconnect"] {
                use cas_mcp_server::server::BEFORE_MCP_WRITE;
                use crate::mcp::CasCore;

                let id = format!("race-{race}-{cached}");
                let mut old = resumed.clone();
                old.id.clone_from(&id);
                old.name.clone_from(&id);
                old.cc_session_id = Some(format!("clear-{id}"));
                old.metadata.insert(PPID_STARTTIME_KEY.into(), start.to_string());
                store.register(&old).unwrap();
                release_front_session(&fx.cas_root, &id, old.pid.unwrap(), old.pid_starttime).unwrap();
                let root = fx.cas_root.clone();
                let successor = if race == "same-id" { id.clone() } else { format!("new-{id}") };
                let next = successor.clone();
                let worker = format!("worker-{id}");
                let child = worker.clone();
                BEFORE_MCP_WRITE.set(Some(Box::new(move || {
                    let store = open_agent_store(&root).unwrap();
                    match race {
                        "exit" => {
                            let session = old.cc_session_id.as_deref().unwrap();
                            record_harness_end(&root, session, Some(&old), Some("exit")).unwrap();
                        }
                        "same-id" | "successor" => {
                            let mut owner = Agent::new(next, old.name);
                            owner.role = AgentRole::Supervisor;
                            owner.machine_id = old.machine_id;
                            owner.factory_session = Some(child.clone());
                            store.register(&owner).unwrap();
                            let mut member = Agent::new(child.clone(), child.clone());
                            member.role = AgentRole::Worker;
                            member.factory_session = Some(child);
                            store.register(&member).unwrap();
                        }
                        _ => {}
                    }
                })));
                let core = CasCore::with_daemon(fx.cas_root.clone(), None, None);
                let result = if cached {
                    core.ensure_agent_active(&id)
                } else {
                    core.register_agent(id.clone(), id.clone(), None).map(|_| ())
                };
                assert!(BEFORE_MCP_WRITE.take().is_none(), "registration must reach the write");
                if race == "reconnect" {
                    result.unwrap();
                    let current = store.get(&id).unwrap();
                    assert_eq!(current.cc_session_id, Some(format!("clear-{id}")));
                    assert_eq!(presence::push_agent(&fx.cas_root, &current).unwrap().state, PresenceState::Registered);
                    assert!(record_harness_end(&fx.cas_root, &format!("clear-{id}"), None, exit).unwrap().is_some());
                    assert!(!registry.current_supervisor_registration(&current).unwrap());
                    continue;
                }
                assert!(result.is_err(), "{id}");
                if race != "same-id" {
                    assert!(store.get(&id).is_err());
                }
                if race != "exit" {
                    let owner = store.get(&successor).unwrap();
                    assert!(owner.is_alive());
                    assert_eq!(owner.factory_session.as_ref(), Some(&worker));
                    assert_eq!(store.get(&worker).unwrap().factory_session, Some(worker));
                    assert!(!registry.session_end_recorded(&successor).unwrap());
                }
                assert!(!fx.cloud.state().agents.contains_key(&id));
            }
        }
        // One harness can lose its transport more than once. An exit that
        // observed the first epoch still ends the transcript, whether it
        // lands after the second reconnect or before it.
        for reconnected in [true, false] {
            let id = if reconnected { "reconnected-twice" } else { "lost-twice" };
            let mut prior = resumed.clone();
            prior.id = id.into();
            prior.name = id.into();
            prior.cc_session_id = Some(id.into());
            prior.metadata.insert(PPID_STARTTIME_KEY.into(), start.to_string());
            prior.metadata.remove("recovered_session_end");
            store.register(&prior).unwrap();
            let observed = store.get(id).unwrap();
            let reconnect = || {
                crate::mcp::CasCore::with_daemon(fx.cas_root.clone(), None, None)
                    .register_agent(id.into(), id.into(), None)
            };
            for round in 0..2 {
                // The test runner is not a recognised harness: stamp it as one.
                let mut row = store.get(id).unwrap();
                row.metadata.insert(PPID_STARTTIME_KEY.into(), start.to_string());
                store.update(&row).unwrap();
                release_front_session(&fx.cas_root, id, row.pid.unwrap(), row.pid_starttime).unwrap();
                assert!(store.get(id).is_err());
                if reconnected || round == 0 {
                    reconnect().unwrap();
                }
            }
            let mut other = observed.clone();
            other.ppid = Some(std::process::id());
            assert!(record_harness_end(&fx.cas_root, id, Some(&other), exit).unwrap().is_none());
            if reconnected {
                let current = store.get(id).unwrap();
                assert!(current.registered_at > observed.registered_at);
                assert!(registry.current_supervisor_registration(&current).unwrap());
                assert!(record_harness_end(&fx.cas_root, id, Some(&observed), exit).unwrap().is_some());
                assert!(!registry.current_supervisor_registration(&current).unwrap());
            } else {
                let (_, end) = registry.last_supervisor_end(id).unwrap().unwrap();
                assert!(cas_store::SupervisorLaneSnapshot::is_transport_reason(&end.reason));
                assert!(record_harness_end(&fx.cas_root, id, Some(&observed), exit).unwrap().is_none());
                assert_eq!(registry.last_supervisor_end(id).unwrap().unwrap().1.reason, exit_reason);
                assert!(reconnect().is_err());
            }
        }
        // A real SessionStart can reuse the exact transcript. It breaks
        // the link to the retired epoch, even after an automatic reconnect.
        let id = "explicit-resume";
        let mut prior = resumed.clone();
        prior.id = id.into();
        prior.name = id.into();
        prior.cc_session_id = Some(id.into());
        prior.metadata.insert(PPID_STARTTIME_KEY.into(), start.to_string());
        store.register(&prior).unwrap();
        release_front_session(&fx.cas_root, id, prior.pid.unwrap(), prior.pid_starttime).unwrap();
        let core = crate::mcp::CasCore::with_daemon(fx.cas_root.clone(), None, None);
        core.register_agent(id.into(), id.into(), None).unwrap();
        let recovered = store.get(id).unwrap();
        assert!(recovered.metadata.contains_key("recovered_session_end"));
        session_start(&daemon, id, id).await;
        assert!(record_harness_end(&fx.cas_root, id, Some(&prior), exit).unwrap().is_none());
        // Nor may an end still in flight for the recovered epoch.
        assert!(store.get(id).unwrap().registered_at > recovered.registered_at);
        assert!(record_harness_end(&fx.cas_root, id, Some(&recovered), exit).unwrap().is_none());
        assert!(registry.current_supervisor_registration(&store.get(id).unwrap()).unwrap());
        assert!(fx.cloud.state().agents.contains_key(id));

        session_start(&daemon, "stale", "stale").await;
        assert!(fx.cloud.state().agents.contains_key("stale"));
    }
}

#[tokio::test]
async fn cas_f707_focus_epic_refreshes_the_registered_focus() {
    let (fx, daemon) = fixture("cas-old-epic").await;
    let me = "sup-f707-focus";
    session_start(&daemon, me, "focus-sup").await;
    assert_eq!(
        presence::load(&fx.cas_root, me).unwrap().focus.as_deref(),
        Some("cas-old-epic")
    );

    let tasks = crate::store::open_task_store(&fx.cas_root).unwrap();
    let mut epic = Task::new("cas-new-epic".to_string(), "new epic".to_string());
    epic.task_type = cas_types::TaskType::Epic;
    tasks.add(&epic).unwrap();
    cas_mcp_server::host::host().focus_epic(&fx.cas_root, SESSION, Some("cas-new-epic"), None).unwrap();

    // focus_epic's own push (the MCP handler's path) ...
    let owner = crate::store::open_agent_store(&fx.cas_root).unwrap().get(me).unwrap();
    let pushed = presence::push_agent(&fx.cas_root, &owner).unwrap();
    assert_eq!(pushed.focus.as_deref(), Some("cas-new-epic"));
    // ... and the daemon heartbeat, which catches a focus change made
    // elsewhere (the Commander hub): pin back and tick.
    cas_mcp_server::host::host().focus_epic(&fx.cas_root, SESSION, None, None).unwrap();
    heartbeat_tick(&daemon).await;
    let record = presence::load(&fx.cas_root, me).unwrap();
    assert_eq!(record.state, PresenceState::Registered);
    assert_eq!(record.focus, None, "a cleared focus is pushed too");

    let registry = cas_store::SqliteAgentStore::open(&fx.cas_root).unwrap();
    registry.record_session_end(me, Some("exit")).unwrap();
    assert_eq!(presence::push_agent(&fx.cas_root, &owner).unwrap().state, PresenceState::Failing);

    let state = fx.cloud.state();
    let focuses: Vec<Option<String>> = state
        .registrations
        .iter()
        .map(|body| body["metadata"]["focus"].as_str().map(str::to_string))
        .collect();
    assert_eq!(
        focuses,
        vec![Some("cas-old-epic".to_string()), Some("cas-new-epic".to_string())]
    );
    // The heartbeat carried the cleared focus; the cloud merged it.
    assert_eq!(state.heartbeat_metadata.last().unwrap()[META_FOCUS], json!(""));
    drop(state);
    assert_eq!(peer_ids(&fx.peer_root, "someone-else"), vec![(me.to_string(), None)]);
}

/// The real factory sequence (daring-eagle-74's repro at c25f0e3db): `cas
/// serve` registers the supervisor eagerly from CAS_SESSION_ID and hands the
/// id to its daemon, then the harness's SessionStart arrives for the same
/// session. Exactly one cloud registration must result, carrying the project
/// and factory session; a later heartbeat 404 registers again.
#[tokio::test]
async fn cas_f707_eager_supervisor_then_session_start_registers_once() {
    let (mut fx, daemon) = fixture("cas-571d").await;
    fx._env.set("CAS_AGENT_ROLE", "supervisor");
    let me = "sup-f707-factory";
    let daemon = Arc::new(daemon);
    let core = crate::mcp::CasCore::with_daemon(
        fx.cas_root.clone(),
        None,
        Some(Arc::clone(&daemon)),
    );

    // mcp/server/runtime.rs eager registration: the row, then bind_heartbeat.
    core.register_agent(me.to_string(), "zen-viper-42".to_string(), None)
        .unwrap();
    assert_eq!(daemon.heartbeat_id().as_deref(), Some(me));
    daemon.await_cloud_presence().await;
    let agent = crate::store::open_agent_store(&fx.cas_root)
        .unwrap()
        .get(me)
        .unwrap();
    assert_eq!(agent.role, AgentRole::Supervisor);

    // The harness's SessionStart for the same session.
    session_start(&daemon, me, "zen-viper-42").await;
    daemon.await_cloud_presence().await;

    {
        let state = fx.cloud.state();
        assert_eq!(state.registrations.len(), 1, "{:?}", state.registrations);
        let body = &state.registrations[0];
        assert_eq!(body["id"], json!(me));
        assert_eq!(body[PROJECT_SCOPE_KEY], json!(REPO));
        assert_eq!(body["metadata"][META_CANONICAL_ID], json!(REPO));
        assert_eq!(body["metadata"][META_FACTORY_SESSION], json!(SESSION));
        assert_eq!(body["metadata"]["role"], json!("supervisor"));
    }
    assert_eq!(
        peer_ids(&fx.peer_root, "someone-else"),
        vec![(me.to_string(), Some("cas-571d".to_string()))]
    );

    // The cloud loses it: the next heartbeat's 404 registers it again.
    fx.cloud.state().agents.clear();
    heartbeat_tick(&daemon).await;
    assert_eq!(fx.cloud.state().heartbeats.last(), Some(&(me.to_string(), 404)));
    assert_eq!(fx.cloud.state().registrations.len(), 2);
    assert_eq!(peer_ids(&fx.peer_root, "someone-else").len(), 1);

    let agents = open_agent_store(&fx.cas_root).unwrap();
    let queued = agents.get(me).unwrap();
    let registered = presence::load(&fx.cas_root, me).unwrap();
    let coordinator = presence::project_coordinator(&fx.cas_root).unwrap();
    Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path(format!("/api/agents/{me}/heartbeat")))
        .respond_with(move |_: &Request| {
            agents.mark_stale(me).unwrap();
            ResponseTemplate::new(404).set_body_string("agent not found")
        })
        .with_priority(1)
        .expect(1)
        .mount(&fx._server)
        .await;
    for _ in 0..2 {
        assert_eq!(
            presence::tick(&coordinator, &fx.cas_root, &queued, Utc::now()),
            presence::TickAction::Waiting
        );
    }
    assert_eq!(fx.cloud.state().registrations.len(), 2);
    assert_eq!(presence::load(&fx.cas_root, me).unwrap(), registered);
}


#[tokio::test]
async fn cas_f707_a_failing_registration_waits_out_its_backoff() {
    let (fx, daemon) = fixture("cas-571d").await;
    fx.cloud.state().reject_registrations = 2;
    let me = "sup-f707-backoff";
    session_start(&daemon, me, "backoff-sup").await;
    // Failure 1 is retried on the next tick; failure 2 starts a 30 s wait.
    heartbeat_tick(&daemon).await;
    let record = presence::load(&fx.cas_root, me).unwrap();
    assert_eq!((record.state, record.failures), (PresenceState::Failing, 2));
    heartbeat_tick(&daemon).await;
    assert_eq!(
        fx.cloud.state().registrations.len(),
        2,
        "no attempt before the backoff runs out"
    );
    let shown = crate::cloud::peers::peers_section(&fx.cas_root, Some(me));
    assert!(shown.contains(&record.failures.to_string()), "{shown}");
    assert!(record.next_retry_at.is_some_and(|next| next > chrono::Utc::now()));
}

/// An explicit `cloud.auto_sync = false` keeps the project's agents out of
/// the registry, says so, and calls discovery one-way; turning it back on
/// (the default) registers again.
#[tokio::test]
async fn cas_f707_auto_sync_false_opts_out_of_presence_and_says_so() {
    let (fx, _) = fixture("cas-571d").await;
    let set_auto_sync = |value: &str| {
        let mut config = crate::config::Config::load(&fx.cas_root).unwrap();
        config.set("cloud.auto_sync", value).unwrap();
        config.save(&fx.cas_root).unwrap();
    };
    set_auto_sync("false");
    // The daemon as `cas serve` builds it for this project.
    let daemon = EmbeddedDaemon::new(EmbeddedDaemonConfig {
        cas_root: fx.cas_root.clone(),
        index_code: false,
        cloud_sync_enabled: false,
        ..Default::default()
    });
    let me = "sup-f707-optout";
    session_start(&daemon, me, "private-sup").await;
    heartbeat_tick(&daemon).await;
    let owner = crate::types::Agent::new(me.into(), "private-sup".into());
    assert!(presence::push_agent(&fx.cas_root, &owner).is_none());
    {
        let state = fx.cloud.state();
        assert!(state.registrations.is_empty(), "{:?}", state.registrations);
        assert!(state.heartbeats.is_empty(), "{:?}", state.heartbeats);
    }
    // Back on: the default path registers.
    set_auto_sync("true");
    let daemon = EmbeddedDaemon::new(EmbeddedDaemonConfig {
        cas_root: fx.cas_root.clone(),
        index_code: false,
        ..Default::default()
    });
    session_start(&daemon, me, "private-sup").await;
    assert_eq!(fx.cloud.state().registrations.len(), 1);
    assert_eq!(presence::load(&fx.cas_root, me).unwrap().state, PresenceState::Registered);
}

/// A factory started before `cas login` registers on the first heartbeat
/// after the token appears, without a restart.
#[tokio::test]
async fn cas_66c7_a_late_login_registers_without_a_restart() {
    let (fx, _) = fixture("cas-571d").await;
    write_token(&fx.cas_root, None);
    let daemon = daemon_for(&fx.cas_root);
    let me = "sup-66c7-late";
    session_start(&daemon, me, "late-sup").await;
    heartbeat_tick(&daemon).await;
    assert!(fx.cloud.state().registrations.is_empty(), "logged out: nothing sent");

    write_token(&fx.cas_root, Some("synthetic-test-token"));
    heartbeat_tick(&daemon).await;
    assert_eq!(fx.cloud.state().registrations.len(), 1, "registered within one tick");
    assert_eq!(
        presence::load(&fx.cas_root, me).unwrap().state,
        PresenceState::Registered
    );
    assert_eq!(
        peer_ids(&fx.peer_root, "someone-else"),
        vec![(me.to_string(), Some("cas-571d".to_string()))]
    );
}

/// A factory started with an invalid token re-registers once the token is
/// fixed (or rotated), without a restart, and stops using the old one.
#[tokio::test]
async fn cas_66c7_a_fixed_or_rotated_token_reregisters_without_a_restart() {
    let (fx, _) = fixture("cas-571d").await;
    fx.cloud.state().valid_token = Some("rotated-token".to_string());
    write_token(&fx.cas_root, Some("stale-token"));
    let daemon = daemon_for(&fx.cas_root);
    let me = "sup-66c7-rotated";
    session_start(&daemon, me, "rotated-sup").await;
    let record = presence::load(&fx.cas_root, me).unwrap();
    assert_eq!(record.state, PresenceState::Failing);
    assert!(record.cause.unwrap_or_default().contains("401"));

    write_token(&fx.cas_root, Some("rotated-token"));
    let rejected_before = fx.cloud.state().rejected_tokens.len();
    heartbeat_tick(&daemon).await;
    let record = presence::load(&fx.cas_root, me).unwrap();
    assert_eq!(record.state, PresenceState::Registered, "{record:?}");
    let state = fx.cloud.state();
    assert_eq!(
        state.rejected_tokens.len(),
        rejected_before,
        "no request after the fix used the stale token"
    );
    assert_eq!(state.agents.len(), 1);
}

#[tokio::test]
async fn cas_4ac8_session_end_is_local_and_next_start_drains_after_restart() {
    use wiremock::matchers::{method, path};
    let (fx, daemon) = fixture("cas-571d").await;
    session_start(&daemon, "ending-4ac8", "ending").await;
    daemon.await_cloud_presence().await;
    Mock::given(method("POST"))
        .and(path("/api/agents/ending-4ac8/shutdown"))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "1"))
        .up_to_n_times(1)
        .with_priority(1)
        .expect(1)
        .mount(&fx._server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/agents/ending-4ac8/shutdown"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"released_locks":0})))
        .with_priority(2)
        .expect(1)
        .mount(&fx._server)
        .await;
    let root = fx.cas_root.clone();
    let start = std::time::Instant::now();
    tokio::task::spawn_blocking(move || {
        crate::hooks::handlers::handle_session_end(
            &cas_core::hooks::HookInput {
                session_id: "ending-4ac8".into(),
                ..Default::default()
            },
            Some(&root),
        )
    })
    .await
    .unwrap()
    .unwrap();
    assert!(
        start.elapsed() < std::time::Duration::from_secs(1),
        "SessionEnd waited for Cloud"
    );
    assert!(
        fx._server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|request| !request.url.path().ends_with("/shutdown"))
    );
    assert!(!crate::cloud::shutdown::health(&fx.cas_root, chrono::Utc::now()).is_empty());
    drop(daemon);
    // A fresh daemon/session must recover the file without the ended local row.
    let restarted = EmbeddedDaemon::new(EmbeddedDaemonConfig {
        cas_root: fx.cas_root.clone(),
        index_code: false,
        ..Default::default()
    });
    session_start(&restarted, "successor-4ac8", "successor").await;
    restarted.await_cloud_presence().await;
    assert!(crate::cloud::shutdown::health(&fx.cas_root, chrono::Utc::now()).is_empty());
    assert_eq!(
        fx._server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|request| request.url.path().ends_with("/shutdown"))
            .count(),
        2
    );
}

#[tokio::test]
async fn cas_4ac8_heartbeat_without_owned_agent_drains_without_resurrection() {
    use wiremock::matchers::{method, path};
    let (fx, daemon) = fixture("cas-571d").await;
    session_start(&daemon, "ending-heartbeat", "ending").await;
    daemon.await_cloud_presence().await;
    Mock::given(method("POST"))
        .and(path("/api/agents/ending-heartbeat/shutdown"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"released_locks":0})))
        .with_priority(1)
        .expect(1)
        .mount(&fx._server)
        .await;
    let root = fx.cas_root.clone();
    tokio::task::spawn_blocking(move || {
        crate::hooks::handlers::handle_session_end(
            &cas_core::hooks::HookInput {
                session_id: "ending-heartbeat".into(),
                ..Default::default()
            },
            Some(&root),
        )
    })
    .await
    .unwrap()
    .unwrap();
    daemon
        .handle_socket_event(DaemonEvent::SessionEnd {
            session_id: "ending-heartbeat".into(),
            cc_pid: Some(our_cc_pid()),
        })
        .await;
    assert!(daemon.heartbeat_id().is_none());
    heartbeat_tick(&daemon).await;
    heartbeat_tick(&daemon).await;
    assert!(daemon.heartbeat_id().is_none());
    assert!(
        crate::store::open_agent_store(&fx.cas_root)
            .unwrap()
            .get("ending-heartbeat")
            .is_err()
    );
    assert!(crate::cloud::shutdown::health(&fx.cas_root, chrono::Utc::now()).is_empty());
    let requests = fx._server.received_requests().await.unwrap();
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.url.path().ends_with("/shutdown"))
            .count(),
        1
    );
    assert_eq!(
        fx.cloud
            .state()
            .registrations
            .iter()
            .filter(|body| body["id"] == "ending-heartbeat")
            .count(),
        1
    );
}

#[tokio::test]
async fn cas_4ac8_session_end_does_not_wait_for_slow_cloud() {
    use wiremock::matchers::{method, path};
    let (fx, daemon) = fixture("cas-571d").await;
    session_start(&daemon, "ending-slow", "ending").await;
    daemon.await_cloud_presence().await;
    Mock::given(method("POST"))
        .and(path("/api/agents/ending-slow/shutdown"))
        .respond_with(ResponseTemplate::new(200).set_delay(std::time::Duration::from_secs(10)))
        .with_priority(1)
        .expect(0)
        .mount(&fx._server)
        .await;
    let root = fx.cas_root.clone();
    let started = std::time::Instant::now();
    tokio::task::spawn_blocking(move || {
        crate::hooks::handlers::handle_session_end(
            &cas_core::hooks::HookInput {
                session_id: "ending-slow".into(),
                ..Default::default()
            },
            Some(&root),
        )
    })
    .await
    .unwrap()
    .unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(1));
    assert!(!crate::cloud::shutdown::health(&fx.cas_root, chrono::Utc::now()).is_empty());
}

#[tokio::test]
async fn cas_4ac8_session_start_replies_before_slow_cleanup() {
    use wiremock::matchers::{method, path};
    let (fx, daemon) = fixture("cas-571d").await;
    session_start(&daemon, "ending-fast-reply", "ending").await;
    daemon.await_cloud_presence().await;
    Mock::given(method("POST"))
        .and(path("/api/agents/ending-fast-reply/shutdown"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"released_locks": 0}))
            .set_delay(std::time::Duration::from_secs(1)))
        .with_priority(1).expect(1).mount(&fx._server).await;
    let root = fx.cas_root.clone();
    tokio::task::spawn_blocking(move || crate::hooks::handlers::handle_session_end(
        &cas_core::hooks::HookInput {session_id: "ending-fast-reply".into(), ..Default::default()}, Some(&root)))
        .await.unwrap().unwrap();
    hook_start(&fx.cas_root, "successor-fast-reply", "successor");
    let started = std::time::Instant::now();
    // Use the real handler without the fixture helper's eventual-cloud wait.
    daemon.handle_socket_event(DaemonEvent::SessionStart {
        session_id: "successor-fast-reply".into(), agent_name: Some("successor".into()),
        agent_role: Some("supervisor".into()), cc_pid: our_cc_pid(), clone_path: None,
    }).await;
    assert!(started.elapsed() < std::time::Duration::from_millis(500), "reply waited {:?}", started.elapsed());
    daemon.await_cloud_presence().await;
    assert_eq!(fx.cloud.state().registrations.len(), 2);
}

#[tokio::test]
async fn cas_4ac8_same_session_resume_can_end_again() {
    use wiremock::matchers::{method, path};
    let (fx, daemon) = fixture("cas-571d").await;
    let id = "same-session-4ac8";
    Mock::given(method("POST"))
        .and(path(format!("/api/agents/{id}/shutdown")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"released_locks": 0})))
        .with_priority(1).expect(2).mount(&fx._server).await;
    session_start(&daemon, id, "resuming").await;
    let original = crate::store::open_agent_store(&fx.cas_root).unwrap().get(id).unwrap();
    for incarnation in 0..2 {
        if incarnation == 1 {
            let resumed = daemon_for(&fx.cas_root);
            session_start(&resumed, id, "resuming").await;
            let row = crate::store::open_agent_store(&fx.cas_root).unwrap().get(id).unwrap();
            assert!(row.registered_at > original.registered_at);
            assert!(!crate::cloud::shutdown::is_ended(&fx.cas_root, &row).unwrap());
            assert_eq!(fx.cloud.state().registrations.len(), 2);
        }
        let root = fx.cas_root.clone();
        tokio::task::spawn_blocking(move || crate::hooks::handlers::handle_session_end(
            &cas_core::hooks::HookInput {
                session_id: id.into(),
                reason: Some("exit".into()),
                ..Default::default()
            }, Some(&root))).await.unwrap().unwrap();
        let core = crate::mcp::CasCore::with_daemon(fx.cas_root.clone(), None, None);
        assert!(core.register_agent(id.into(), original.name.clone(), None).is_err());
        assert!(core.ensure_agent_active(id).is_err());
        assert!(open_agent_store(&fx.cas_root).unwrap().get(id).is_err());
        let root = fx.cas_root.clone();
        let endpoint = fx._server.uri();
        tokio::task::spawn_blocking(move || {
            let coordinator = crate::cloud::CloudCoordinator::new(CloudConfig {
                endpoint, token: Some("synthetic-test-token".into()), ..Default::default()
            }).unwrap();
            crate::cloud::shutdown::drain(&root, &coordinator, chrono::Utc::now()).unwrap();
        }).await.unwrap();
        let requests = fx._server.received_requests().await.unwrap();
        assert_eq!(requests.iter().filter(|r| r.url.path().ends_with("/shutdown")).count(), incarnation + 1);
    }
}

#[tokio::test]
async fn cas_4ac8_round3_clear_auto_reinsert_stays_ended() {
    use wiremock::matchers::{method, path};
    let (fx, daemon) = fixture("cas-571d").await;
    let daemon = Arc::new(daemon);
    let id = "clear-auto-reinsert";
    session_start(&daemon, id, "clearing").await;
    Mock::given(method("POST")).and(path(format!("/api/agents/{id}/shutdown")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"released_locks": 0})))
        .with_priority(1).expect(1).mount(&fx._server).await;
    let root = fx.cas_root.clone();
    tokio::task::spawn_blocking(move || crate::hooks::handlers::handle_session_end(
        &cas_core::hooks::HookInput {session_id: id.into(), ..Default::default()}, Some(&root)))
        .await.unwrap().unwrap();
    let core = crate::mcp::CasCore::with_daemon(fx.cas_root.clone(), None, Some(daemon.clone()));
    assert!(core.register_agent(id.into(), "clearing".into(), None).is_err());
    core.ensure_agent_active(id).unwrap();
    daemon.await_cloud_presence().await;
    let row = crate::store::open_agent_store(&fx.cas_root).unwrap().get(id).unwrap();
    assert!(row.cc_session_id.is_none());
    assert_eq!(row.status, AgentStatus::Shutdown);
    assert!(cas_store::SqliteAgentStore::open(&fx.cas_root).unwrap().session_end_recorded(id).unwrap());
    assert!(crate::cloud::shutdown::is_ended(&fx.cas_root, &row).unwrap());
    assert_eq!(fx.cloud.state().registrations.len(), 1, "automatic reinsertion must not register with Cloud");
}

#[tokio::test]
async fn cas_4ac8_round3_failed_unregister_real_start_is_new_incarnation() {
    let (fx, daemon) = fixture("cas-571d").await;
    let id = "failed-delete-resume";
    session_start(&daemon, id, "resuming").await;
    let agents = crate::store::open_agent_store(&fx.cas_root).unwrap();
    let registry = cas_store::SqliteAgentStore::open(&fx.cas_root).unwrap();
    registry.record_session_end(id, Some("exit")).unwrap();
    assert!(registry.session_end_recorded(id).unwrap());
    let before = agents.get(id).unwrap().last_heartbeat;
    heartbeat_tick(&daemon).await;
    assert!(daemon.heartbeat_id().is_none());
    let unowned = daemon_for(&fx.cas_root);
    heartbeat_tick(&unowned).await;
    assert!(unowned.heartbeat_id().is_none());
    assert_eq!(agents.get(id).unwrap().last_heartbeat, before);
    let resumed = daemon_for(&fx.cas_root);
    session_start(&resumed, id, "resuming").await;
    assert!(!registry.session_end_recorded(id).unwrap());
    let old = agents.get(id).unwrap();
    let db = rusqlite::Connection::open(fx.cas_root.join("cas.db")).unwrap();
    db.execute_batch("CREATE TRIGGER fail_agent_delete BEFORE DELETE ON agents BEGIN SELECT RAISE(FAIL, 'injected delete failure'); END;").unwrap();
    let root = fx.cas_root.clone();
    tokio::task::spawn_blocking(move || crate::hooks::handlers::handle_session_end(
        &cas_core::hooks::HookInput {session_id: id.into(), ..Default::default()}, Some(&root)))
        .await.unwrap().unwrap();
    assert!(agents.get(id).is_ok(), "fixture must retain the failed-delete row");
    let root = fx.cas_root.clone();
    let result = tokio::task::spawn_blocking(move || crate::hooks::handlers::cleanup_agent_leases(&root, id)).await.unwrap();
    assert!(result.is_none(), "unregister failure must be reported, not returned as successful cleanup");
    let core = crate::mcp::CasCore::with_daemon(fx.cas_root.clone(), None, None);
    assert!(core.register_agent(id.into(), "resuming".into(), None).is_err());
    assert_eq!(agents.get(id).unwrap().registered_at, old.registered_at);
    let resumed = daemon_for(&fx.cas_root);
    session_start(&resumed, id, "resuming").await;
    let current = agents.get(id).unwrap();
    assert!(current.registered_at > old.registered_at, "real SessionStart must refresh the retained shutdown row");
    assert!(!crate::cloud::shutdown::is_ended(&fx.cas_root, &current).unwrap());
}

#[tokio::test]
async fn cas_4ac8_round3_session_start_burst_keeps_pending_registrations() {
    use wiremock::matchers::{method, path};
    let (fx, daemon) = fixture("cas-571d").await;
    let cloud = fx.cloud.clone();
    Mock::given(method("POST")).and(path("/api/agents/register"))
        .respond_with(move |request: &Request| cloud.respond(request).set_delay(std::time::Duration::from_millis(300)))
        .up_to_n_times(1).with_priority(1).mount(&fx._server).await;
    for id in ["burst-one", "burst-two", "burst-three"] {
        hook_start(&fx.cas_root, id, id);
        daemon.handle_socket_event(DaemonEvent::SessionStart {
            session_id: id.into(), agent_name: Some(id.into()), agent_role: Some("supervisor".into()),
            cc_pid: our_cc_pid(), clone_path: None,
        }).await;
    }
    daemon.await_cloud_presence().await;
    let state = fx.cloud.state();
    assert_eq!(state.registrations.len(), 3);
    for id in ["burst-one", "burst-two", "burst-three"] {
        assert!(state.agents.contains_key(id), "lost pending SessionStart for {id}");
    }
}

#[tokio::test]
async fn cas_4ac8_round3_resume_resets_failing_backoff() {
    let (fx, daemon) = fixture("cas-571d").await;
    let id = "resume-backoff";
    fx.cloud.state().reject_registrations = 2;
    session_start(&daemon, id, "failing").await;
    heartbeat_tick(&daemon).await;
    let record = presence::load(&fx.cas_root, id).unwrap();
    assert!(record.next_retry_at.unwrap() > chrono::Utc::now());
    let root = fx.cas_root.clone();
    tokio::task::spawn_blocking(move || crate::hooks::handlers::handle_session_end(
        &cas_core::hooks::HookInput {session_id: id.into(), ..Default::default()}, Some(&root)))
        .await.unwrap().unwrap();
    let resumed = daemon_for(&fx.cas_root);
    session_start(&resumed, id, "resuming").await;
    assert_eq!(presence::load(&fx.cas_root, id).unwrap().state, PresenceState::Registered);
}

#[tokio::test]
async fn cas_4ac8_round3_heartbeat_kicks_once_with_and_without_owned_agent() {
    let (fx, daemon) = fixture("cas-571d").await;
    let before = daemon.presence_kick_count.load(Ordering::Relaxed);
    heartbeat_tick(&daemon).await;
    assert_eq!(daemon.presence_kick_count.load(Ordering::Relaxed) - before, 1);
    session_start(&daemon, "one-kick", "supervisor").await;
    let before = daemon.presence_kick_count.load(Ordering::Relaxed);
    let requests = fx.cloud.state().heartbeats.len();
    heartbeat_tick(&daemon).await;
    assert_eq!(daemon.presence_kick_count.load(Ordering::Relaxed) - before, 1);
    assert_eq!(fx.cloud.state().heartbeats.len() - requests, 1);
}

#[tokio::test]
async fn cas_4ac8_round4_panicked_presence_pass_does_not_disable_later_kick() {
    let (fx, daemon) = fixture("cas-571d").await;
    // A real failed blocking pass leaves the same pending/handle state as an
    // unexpected panic in store/presence work. The next public heartbeat recovers.
    *daemon.presence_pending.lock().unwrap() = Some(Default::default());
    let failed = tokio::task::spawn_blocking(|| panic!("injected presence pass panic"));
    while !failed.is_finished() { tokio::task::yield_now().await; }
    *daemon.presence_task.lock().await = Some(failed);
    let id = "panic-recovery";
    let agent = crate::types::Agent::new(id.into(), id.into());
    let store = open_agent_store(&fx.cas_root).unwrap();
    store.register(&agent).unwrap();
    daemon.kick_cloud_presence(Some(Arc::new(store.get(id).unwrap()))).await;
    tokio::time::timeout(std::time::Duration::from_secs(2), daemon.await_cloud_presence()).await
        .expect("a panicked pass must not leave presence permanently pending");
    assert!(fx.cloud.state().agents.contains_key(id));
}

#[tokio::test]
async fn cas_4ac8_round4_unicode_id_presence_completes() {
    let (fx, daemon) = fixture("cas-571d").await;
    let id = "ééé中-agent";
    let agent = crate::types::Agent::new(id.into(), id.into());
    let store = open_agent_store(&fx.cas_root).unwrap();
    store.register(&agent).unwrap();
    daemon.kick_cloud_presence(Some(Arc::new(store.get(id).unwrap()))).await;
    tokio::time::timeout(std::time::Duration::from_secs(2), daemon.await_cloud_presence()).await
        .expect("Unicode id must not panic in presence logging");
    assert!(fx.cloud.state().agents.contains_key(id));
}

#[tokio::test]
async fn cas_4ac8_round4_resume_after_failed_shutdown_or_revive() {
    let (fx, daemon) = fixture("cas-571d").await;
    for failure in ["shutdown-fails", "revived", "auto-active"] {
        let id = format!("resume-{failure}");
        let initial = daemon_for(&fx.cas_root);
        session_start(&initial, &id, &id).await;
        let agents = crate::store::open_agent_store(&fx.cas_root).unwrap();
        let old = agents.get(&id).unwrap();
        let db = rusqlite::Connection::open(fx.cas_root.join("cas.db")).unwrap();
        db.execute_batch("CREATE TRIGGER fail_delete BEFORE DELETE ON agents BEGIN SELECT RAISE(FAIL, 'injected delete failure'); END;").unwrap();
        if failure == "shutdown-fails" {
            db.execute_batch("CREATE TRIGGER fail_shutdown BEFORE UPDATE OF status ON agents WHEN NEW.status = 'shutdown' BEGIN SELECT RAISE(FAIL, 'injected shutdown failure'); END;").unwrap();
        }
        let root = fx.cas_root.clone();
        let ended = id.clone();
        tokio::task::spawn_blocking(move || crate::hooks::handlers::cleanup_agent_leases(&root, &ended)).await.unwrap();
        if failure == "shutdown-fails" { db.execute_batch("DROP TRIGGER fail_shutdown;").unwrap(); }
        if failure == "revived" { agents.revive(&id).unwrap(); }
        if failure == "auto-active" {
            let mut automatic = crate::types::Agent::new(id.clone(), id.clone());
            automatic.cc_session_id = None;
            agents.register(&automatic).unwrap();
        }
        db.execute_batch("DROP TRIGGER fail_delete;").unwrap();
        assert_eq!(agents.get(&id).unwrap().status, crate::types::AgentStatus::Active);
        assert!(crate::cloud::shutdown::is_ended(&fx.cas_root, &agents.get(&id).unwrap()).unwrap());
        let resumed = daemon_for(&fx.cas_root);
        session_start(&resumed, &id, &id).await;
        let current = agents.get(&id).unwrap();
        assert!(current.registered_at > old.registered_at, "{failure}: resume must advance the intent-owned incarnation");
        assert!(!crate::cloud::shutdown::is_ended(&fx.cas_root, &current).unwrap(), "{failure}");
    }
    drop(daemon);
}

#[tokio::test]
async fn cas_4ac8_round4_delete_failure_preserves_interruption_note() {
    let (fx, daemon) = fixture("cas-571d").await;
    let id = "interrupted-delete";
    session_start(&daemon, id, id).await;
    let tasks = crate::store::open_task_store(&fx.cas_root).unwrap();
    let mut task = Task::new("cas-interrupted".into(), "Work interrupted by SessionEnd".into());
    task.status = crate::types::TaskStatus::InProgress;
    tasks.add(&task).unwrap();
    let agents = crate::store::open_agent_store(&fx.cas_root).unwrap();
    agents.try_claim(&task.id, id, 300, None).unwrap();
    assert!(!agents.list_agent_leases(id).unwrap().is_empty());
    let db = rusqlite::Connection::open(fx.cas_root.join("cas.db")).unwrap();
    db.execute_batch("CREATE TRIGGER fail_delete BEFORE DELETE ON agents BEGIN SELECT RAISE(FAIL, 'injected delete failure'); END;").unwrap();
    let root = fx.cas_root.clone();
    let result = tokio::task::spawn_blocking(move || crate::hooks::handlers::cleanup_agent_leases(&root, id)).await.unwrap();
    assert!(result.is_none());
    assert!(agents.list_agent_leases(id).unwrap().is_empty());
    assert!(!tasks.get(&task.id).unwrap().notes.is_empty(), "released work keeps its interruption note even if row deletion fails");
}

#[tokio::test]
async fn cas_4ac8_round4_unicode_session_start_and_heartbeat_complete() {
    let (fx, daemon) = fixture("cas-571d").await;
    let id = "ééé中-session";
    session_start(&daemon, id, "unicode-session").await;
    heartbeat_tick(&daemon).await;
    assert!(fx.cloud.state().agents.contains_key(id));
    assert_eq!(fx.cloud.state().heartbeats.len(), 1);
}

/// A surviving MCP core is still bound to the pre-clear session. Its identity
/// recovery must not replace the daemon's newer hook-announced heartbeat owner.
#[tokio::test]
async fn cas_9735_old_core_after_clear_keeps_new_session_heartbeat() {
    for (retained, pending) in [(false, false), (true, false), (false, true), (true, true)] {
        let (mut fx, daemon) = fixture("cas-9735").await;
        fx._env.set("CAS_AGENT_ROLE", "supervisor");
        let daemon = Arc::new(daemon);
        let old_id = "pre-clear-session";
        let new_id = "post-clear-session";
        session_start(&daemon, old_id, "supervisor").await;
        let cloud = fx.cloud.clone();
        let attempts = std::sync::atomic::AtomicUsize::new(0);
        Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path(format!(
                "/api/agents/{old_id}/shutdown"
            )))
            .respond_with(move |_: &Request| {
                if pending && attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    return ResponseTemplate::new(503);
                }
                cloud.state().agents.remove(old_id);
                ResponseTemplate::new(200).set_body_json(json!({"released_locks":0}))
            })
            .with_priority(1)
            .expect(if pending { 2 } else { 1 })
            .mount(&fx._server)
            .await;
        let store = crate::store::open_agent_store(&fx.cas_root).unwrap();
        let core = crate::mcp::CasCore::with_daemon(
            fx.cas_root.clone(),
            None,
            Some(Arc::clone(&daemon)),
        );
        core.bind_agent_identity(
            old_id.into(),
            crate::mcp::AgentIdentitySource::ServerInternal,
        )
        .unwrap();
        let service = crate::mcp::tools::CasService::new(
            core,
            #[cfg(feature = "mcp-proxy")]
            None,
        );
        daemon
            .handle_socket_event(DaemonEvent::SessionEnd {
                session_id: old_id.into(),
                cc_pid: Some(our_cc_pid()),
            })
            .await;
        let db = rusqlite::Connection::open(fx.cas_root.join("cas.db")).unwrap();
        if retained {
            db.execute_batch("CREATE TRIGGER fail_old_delete BEFORE DELETE ON agents WHEN OLD.id='pre-clear-session' BEGIN SELECT RAISE(FAIL, 'retained cleanup fixture'); END;").unwrap();
        }
        let root = fx.cas_root.clone();
        let cleaned = tokio::task::spawn_blocking(move || {
            crate::hooks::handlers::cleanup_agent_leases(&root, old_id)
        })
        .await
        .unwrap();
        if retained {
            assert!(cleaned.is_none());
            db.execute_batch("DROP TRIGGER fail_old_delete").unwrap();
        } else {
            assert!(cleaned.is_some());
            assert!(store.get(old_id).is_err());
        }
        session_start(&daemon, new_id, "supervisor").await;
        daemon.await_cloud_presence().await;
        assert_eq!(daemon.heartbeat_id().as_deref(), Some(new_id));
        let result = service
            .coordination(rmcp::handler::server::wrapper::Parameters(
                serde_json::from_value::<cas_mcp::types::CoordinationRequest>(
                    json!({"action":"whoami"}),
                )
                .unwrap(),
            ))
            .await;
        assert!(result.is_ok(), "retained={retained}: {result:?}");
        // The single-thread runtime schedules the recovery task before this
        // barrier; then settle its real HTTP presence work before observing.
        tokio::spawn(async {}).await.unwrap();
        daemon.await_cloud_presence().await;
        assert_eq!(
            daemon.heartbeat_id().as_deref(),
            Some(new_id),
            "old-core recovery stole heartbeat ownership (retained={retained})"
        );
        let recovered = store.get(old_id).unwrap();
        let mut shutdown = crate::cloud::shutdown::Snapshot::load(&fx.cas_root);
        shutdown.refresh_after_lease(&fx.cas_root);
        assert!(
            shutdown
                .is_ended(&fx.cas_root, &recovered, chrono::Utc::now())
                .unwrap(),
            "automatic recovery must not remove S's fence"
        );
        if pending {
            assert!(fx.cloud.state().agents.contains_key(old_id), "failed cleanup must remain pending until after old-core activity");
            let root = fx.cas_root.clone();
            tokio::task::spawn_blocking(move || {
                let coordinator = crate::cloud::presence::project_coordinator(&root).unwrap();
                // Exercise the real retry after its injected clock passes the
                // backoff, without sleeping or editing the durable intent.
                crate::cloud::shutdown::drain(&root, &coordinator, chrono::Utc::now() + chrono::Duration::seconds(31)).unwrap();
            }).await.unwrap();
        }
        let old_heartbeat = store.get(old_id).unwrap().last_heartbeat;
        let before = store.get(new_id).unwrap().last_heartbeat;
        tokio::time::timeout(std::time::Duration::from_secs(2), heartbeat_tick(&daemon))
            .await
            .unwrap();
        assert!(store.get(new_id).unwrap().last_heartbeat > before);
        assert_eq!(store.get(old_id).unwrap().last_heartbeat, old_heartbeat, "daemon must not keep S locally alive");
        assert_eq!(daemon.heartbeat_id().as_deref(), Some(new_id));
        assert_eq!(
            fx.cloud
                .state()
                .heartbeats
                .last()
                .map(|(id, _)| id.as_str()),
            Some(new_id)
        );
        assert!(
            !fx.cloud.state().agents.contains_key(old_id),
            "S's cleanup must complete"
        );
        assert_eq!(
            fx.cloud
                .state()
                .registrations
                .iter()
                .filter(|row| row["id"] == old_id)
                .count(),
            1,
            "old core must not resurrect S in Cloud"
        );
        fx._server.verify().await; // All expected cleanup attempts completed.
        assert!(
            crate::cloud::shutdown::is_ended(&fx.cas_root, &store.get(old_id).unwrap()).unwrap()
        );
    }
}

#[tokio::test]
async fn cas_9735_unowned_daemon_adopts_live_pid_registration() {
    let (fx, daemon) = fixture("cas-9735").await;
    let store = crate::store::open_agent_store(&fx.cas_root).unwrap();
    let mut agent = Agent::new("pid-owned-session".into(), "pid-owned-supervisor".into());
    agent.role = AgentRole::Supervisor;
    agent.pid = Some(our_cc_pid());
    agent.cc_session_id = Some(agent.id.clone());
    agent.last_heartbeat -= chrono::Duration::minutes(1);
    stamp_pid_fingerprint(&mut agent, our_cc_pid());
    agent.factory_session = Some(SESSION.into());
    store.register(&agent).unwrap();
    let mut recycled = agent.clone();
    recycled.pid_starttime = Some(agent.pid_starttime.unwrap_or(0) + 1);
    let mut foreign = agent.clone();
    foreign.factory_session = Some("other-pane".into());
    let mut unstamped = agent.clone();
    unstamped.pid_starttime = None;
    unstamped.metadata.remove(PID_STARTTIME_KEY);
    for invalid in [recycled, foreign, unstamped] {
        store.update(&invalid).unwrap();
        heartbeat_tick(&daemon).await;
        assert!(daemon.heartbeat_id().is_none());
        assert!(!daemon.pid_sessions.read().await.contains_key(&our_cc_pid()));
        assert!(fx.cloud.state().registrations.is_empty());
    }
    store.update(&agent).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), heartbeat_tick(&daemon))
        .await
        .unwrap();
    assert_eq!(
        daemon.heartbeat_id().as_deref(),
        Some(agent.id.as_str())
    );
    assert!(store.get(&agent.id).unwrap().last_heartbeat > agent.last_heartbeat);
    assert!(fx.cloud.state().agents.contains_key(&agent.id));
    assert!(
        matches!(daemon.handle_socket_event(DaemonEvent::GetSession { cc_pid: our_cc_pid() }).await,
        DaemonResponse::Session { session_id } if session_id == agent.id)
    );

    // Hold a presence pass open so the old registration is demonstrably
    // pending before a same-ID successor takes over.
    let owner = daemon.heartbeat_owner().unwrap();
    let (finish, waiting) = tokio::sync::oneshot::channel();
    *daemon.presence_pending.lock().unwrap() = Some(Default::default());
    *daemon.presence_task.lock().await = Some(tokio::spawn(async move { waiting.await.unwrap() }));
    daemon.kick_cloud_presence(Some(owner.clone())).await;
    assert_eq!(daemon.presence_pending.lock().unwrap().as_ref().unwrap().len(), 1);
    let beats = fx.cloud.state().heartbeats.len();
    let mut successor = store.get(&agent.id).unwrap();
    successor.factory_session = Some("successor-factory".into());
    store.register(&successor).unwrap();
    store.try_claim_worktree("successor", &agent.id, 600).unwrap();
    let before = store.get(&agent.id).unwrap();
    assert_eq!(before.registered_at, owner.registered_at);
    assert!(!store.heartbeat_registration(&owner).unwrap());
    assert!(!store.mark_stale_registration(&owner).unwrap());
    assert!(!store.restamp_worker(&owner, std::process::id(), 42).unwrap());
    assert!(crate::cloud::peer_claims::renew_agent_claims_if_due(&fx.cas_root, &owner).is_none());
    finish.send(()).unwrap();
    let pass = daemon.presence_task.lock().await.take().unwrap();
    pass.await.unwrap();
    daemon.send_agent_heartbeat().await;
    daemon.await_cloud_presence().await;
    assert!(daemon.heartbeat_id().is_none());
    let after = store.get(&agent.id).unwrap();
    assert!(after.is_alive());
    assert_eq!(after.last_heartbeat, before.last_heartbeat);
    assert_eq!(after.pid, before.pid);
    assert_eq!(store.get_worktree_lease("successor").unwrap().unwrap().renewal_count, 0);
    assert_eq!(fx.cloud.state().heartbeats.len(), beats);
    assert_eq!(fx.cloud.state().registrations.len(), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn replacement_backend_keeps_unstamped_supervisor_online_cas_7a27() {
    use crate::bounded_process::Command;
    use crate::cloud::peers::{PeerDiscovery, discover_peers};
    use crate::mcp::CasCore;

    let Ok(previous) = std::env::var("CASSY_TEST_OLD_BACKEND") else {
        let mut old = Command::new("sh")
            .args(["-c", "read line || exit 0"])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let ran = tempfile::NamedTempFile::new().unwrap();
        let module = module_path!().split_once("::").unwrap().1;
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("{module}::replacement_backend_keeps_unstamped_supervisor_online_cas_7a27"),
                "--nocapture",
            ])
            .env("CASSY_TEST_OLD_BACKEND", old.id().to_string())
            .env("CASSY_TEST_RECOVERY_RAN", ran.path())
            .output();
        old.wait().unwrap();
        let output = output.unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(std::fs::read_to_string(ran.path()).unwrap(), "replacement-supervisor");
        return;
    };
    let front = std::os::unix::process::parent_id();
    let harness = crate::agent_id::get_parent_of_pid(front).unwrap();
    crate::agent_id::bind_mcp_front_harness(harness).unwrap();
    let (mut fx, daemon) = fixture("cas-7a27").await;
    let daemon = Arc::new(daemon);
    let id = "replacement-supervisor";
    fx._env.set("CAS_SESSION_ID", id);
    fx._env.set("CAS_AGENT_ROLE", "supervisor");
    let store = open_agent_store(&fx.cas_root).unwrap();
    let mut prior = Agent::new(id.into(), "supervisor".into());
    prior.role = AgentRole::Supervisor;
    prior.machine_id = Some(Agent::get_or_generate_machine_id());
    prior.factory_session = Some(SESSION.into());
    let pid = previous.parse().unwrap();
    prior.pid = Some(pid);
    stamp_pid_fingerprint(&mut prior, pid);
    prior.ppid = Some(harness);
    prior.cc_session_id = Some(id.into());
    prior.last_heartbeat -= chrono::Duration::seconds(41);
    store.register(&prior).unwrap();
    daemon.kick_cloud_presence(Some(Arc::new(store.get(id).unwrap()))).await;
    daemon.await_cloud_presence().await;
    fx.cloud.state().agents.get_mut(id).unwrap()["last_heartbeat"] =
        json!(Utc::now() - chrono::Duration::seconds(7064));
    let live_ids = || {
        let PeerDiscovery::Found { peers, .. } = discover_peers(&fx.peer_root, None).unwrap()
        else {
            panic!("missing peer list")
        };
        peers
            .into_iter()
            .filter(|peer| peer.live)
            .map(|peer| peer.agent_id)
            .collect::<Vec<_>>()
    };
    assert!(live_ids().is_empty());
    let core = CasCore::with_daemon(fx.cas_root.clone(), None, Some(daemon.clone()));
    for (status, session, machine) in [
        (AgentStatus::Stale, SESSION, prior.machine_id.clone()),
        (AgentStatus::Shutdown, SESSION, prior.machine_id.clone()),
        (AgentStatus::Active, "foreign", prior.machine_id.clone()),
        (AgentStatus::Active, SESSION, Some("foreign-machine".into())),
    ] {
        let mut ineligible = prior.clone();
        ineligible.machine_id = machine;
        ineligible.status = status;
        ineligible.factory_session = Some(session.into());
        for owner in [pid, i32::MAX as u32] {
            ineligible.pid = Some(owner);
            store.update(&ineligible).unwrap();
            assert!(core.register_agent(id.into(), prior.name.clone(), None).is_err());
            assert_eq!(store.get(id).unwrap().pid, Some(owner));
        }
    }
    store.update(&prior).unwrap();
    let claims = [("cloud_focus_epic", "cas-7a27"), ("cloud_source_claims", "[\"gh-7a27\"]")];
    for (key, value) in claims {
        assert!(store.patch_metadata(&store.get(id).unwrap(), key, Some(value)).unwrap().is_some());
    }
    let owner = core
        .register_agent(id.into(), prior.name.clone(), None)
        .unwrap();
    assert_eq!(daemon.heartbeat_id().as_deref(), Some(owner.as_str()));
    // Checked on the replaced row, then cleared so the beats below renew nothing.
    for (key, value) in claims {
        let replaced = store.get(id).unwrap();
        assert_eq!(replaced.metadata.get(key).map(String::as_str), Some(value));
        assert!(store.patch_metadata(&replaced, key, None).unwrap().is_some());
    }
    let before = store.get(id).unwrap();
    heartbeat_tick(&daemon).await;
    assert!(store.get(id).unwrap().last_heartbeat > before.last_heartbeat);
    assert_eq!(store.get(id).unwrap().pid, Some(std::process::id()));
    assert_eq!(fx.cloud.state().heartbeats.last(), Some(&(id.into(), 200)));
    assert_eq!(live_ids(), [id]);
    let coordinator = presence::project_coordinator(&fx.cas_root).unwrap();
    assert_eq!(
        presence::tick(&coordinator, &fx.cas_root, &prior, Utc::now()),
        presence::TickAction::Waiting
    );

    let mut exited = prior.clone();
    exited.pid = Some(i32::MAX as u32);
    let local = CasCore::with_daemon(fx.cas_root.clone(), None, None);
    let start = read_pid_starttime(harness).unwrap();
    for (parent, stamp) in [(front, None), (harness, None), (harness, Some(start + 1))] {
        exited.ppid = Some(parent);
        if let Some(stamp) = stamp {
            exited.metadata.insert(PPID_STARTTIME_KEY.into(), stamp.to_string());
        }
        store.update(&exited).unwrap();
        assert!(local.register_agent(id.into(), prior.name.clone(), None).is_err());
        assert_eq!(store.get(id).unwrap().pid, exited.pid);
    }
    exited.metadata.insert(PPID_STARTTIME_KEY.into(), start.to_string());
    store.update(&exited).unwrap();
    local.register_agent(id.into(), prior.name.clone(), None).unwrap();
    assert_eq!(store.get(id).unwrap().pid, Some(std::process::id()));

    store.update(&prior).unwrap();
    let registry = cas_store::SqliteAgentStore::open(&fx.cas_root).unwrap();
    let root = fx.cas_root.clone();
    cas_mcp_server::server::BEFORE_MCP_WRITE.set(Some(Box::new(move || {
        cas_store::SqliteAgentStore::open(&root).unwrap()
            .record_session_end(id, Some("exit")).unwrap();
    })));
    assert!(!crate::cloud::shutdown::is_ended(&fx.cas_root, &prior).unwrap());
    let replacement = CasCore::with_daemon(fx.cas_root.clone(), None, Some(daemon.clone()));
    assert!(replacement.register_agent(id.into(), prior.name.clone(), None).is_err());
    assert!(registry.session_end_recorded(id).unwrap());
    assert_eq!(store.get(id).unwrap().pid, prior.pid);
    fx.cloud.state().agents.clear();
    heartbeat_tick(&daemon).await;
    assert!(live_ids().is_empty());
    std::fs::write(std::env::var("CASSY_TEST_RECOVERY_RAN").unwrap(), id).unwrap();
}

#[tokio::test]
async fn cas_9735_clear_context_keeps_durable_worker_heartbeat_and_lease() {
    for cli in ["claude", "codex"] {
        let (mut fx, daemon) = fixture("cas-9735").await;
        fx._env.set("CAS_AGENT_ROLE", "worker");
        fx._env.set("CAS_FACTORY_WORKER_CLI", cli);
        let old_id = "durable-worker-session";
        let new_session = "new-worker-transcript";
        for session in [old_id, new_session] {
            if session == new_session {
                let store = crate::store::open_agent_store(&fx.cas_root).unwrap();
                let mut worker = store.get(old_id).unwrap();
                worker.cc_session_id = Some(new_session.into());
                store.update(&worker).unwrap();
                assert!(
                    crate::hooks::handlers::cleanup_agent_leases(&fx.cas_root, old_id)
                        .unwrap()
                        .is_empty()
                );
                daemon
                    .handle_socket_event(DaemonEvent::SessionEnd {
                        session_id: old_id.into(),
                        cc_pid: Some(our_cc_pid()),
                    })
                    .await;
            }
            daemon
                .handle_socket_event(DaemonEvent::SessionStart {
                    session_id: session.into(),
                    agent_name: Some("durable-worker".into()),
                    agent_role: Some("worker".into()),
                    cc_pid: our_cc_pid(),
                    clone_path: None,
                })
                .await;
            daemon.await_cloud_presence().await;
            if session == old_id {
                crate::store::open_task_store(&fx.cas_root)
                    .unwrap()
                    .add(&Task::new(
                        "cas-reset-lease".into(),
                        "Worker reset lease".into(),
                    ))
                    .unwrap();
                crate::store::open_agent_store(&fx.cas_root)
                    .unwrap()
                    .try_claim("cas-reset-lease", old_id, 600, None)
                    .unwrap();
            }
        }
        let store = crate::store::open_agent_store(&fx.cas_root).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), heartbeat_tick(&daemon))
            .await
            .unwrap();
        assert_eq!(daemon.heartbeat_id().as_deref(), Some(old_id));
        assert_eq!(store.list(None).unwrap().len(), 1);
        assert_eq!(
            store.get(old_id).unwrap().cc_session_id.as_deref(),
            Some(new_session)
        );
        assert_eq!(
            store
                .get_lease("cas-reset-lease")
                .unwrap()
                .unwrap()
                .agent_id,
            old_id
        );
        assert!(
            !crate::cloud::shutdown::is_ended(&fx.cas_root, &store.get(old_id).unwrap()).unwrap()
        );
        assert!(fx.cloud.state().agents.contains_key(old_id));
    }
}

#[tokio::test]
async fn cas_9735_startup_pid_adoption_replaces_mcp_bootstrap_owner() {
    let (fx, daemon) = fixture("cas-9735").await;
    let daemon = Arc::new(daemon);
    let store = crate::store::open_agent_store(&fx.cas_root).unwrap();
    let mut cached = Agent::new("cached-mcp-session".into(), "cached-mcp".into());
    cached.pid = Some(std::process::id());
    stamp_pid_fingerprint(&mut cached, std::process::id());
    cached.role = AgentRole::Supervisor;
    store.register(&cached).unwrap();
    daemon.bind_heartbeat(store.get(&cached.id).unwrap());
    daemon.await_cloud_presence().await;
    let mut current = Agent::new("current-pid-session".into(), "current-harness".into());
    current.pid = Some(our_cc_pid());
    stamp_pid_fingerprint(&mut current, our_cc_pid());
    current.role = AgentRole::Supervisor;
    store.register(&current).unwrap();
    let running = tokio::spawn(Arc::clone(&daemon).run());
    let adopted = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            if daemon.pid_sessions.read().await.get(&our_cc_pid()) == Some(&current.id) {
                break;
            }
            tokio::task::yield_now().await;
        }
    }).await;
    daemon.shutdown();
    tokio::time::timeout(std::time::Duration::from_secs(3), running).await.unwrap().unwrap().unwrap();
    daemon.await_cloud_presence().await;
    assert!(adopted.is_ok(), "real daemon startup must adopt the harness PID");
    assert_eq!(daemon.heartbeat_id().as_deref(), Some(current.id.as_str()));
    assert!(fx.cloud.state().agents.contains_key(&current.id));
}

/// The daemon that owns a shared socket hears every harness's SessionStart.
/// Another harness's supervisor keeps the registration its own hook committed.
#[tokio::test]
async fn shared_socket_start_keeps_another_harness_registration_cas_7a27() {
    struct Harness(std::process::Child);
    impl Drop for Harness {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let (fx, daemon) = fixture("cas-7a27").await;
    let harness = Harness(
        crate::bounded_process::Command::new("sh")
            .args(["-c", "read line"])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let pid = harness.0.id();
    assert_ne!(pid, our_cc_pid());
    let store = crate::store::open_agent_store(&fx.cas_root).unwrap();
    let mut hook = Agent::new("other-harness-session".into(), "other-harness-supervisor".into());
    hook.role = AgentRole::Supervisor;
    hook.pid = Some(pid);
    hook.cc_session_id = Some(hook.id.clone());
    hook.factory_session = Some("other-factory".into());
    hook.metadata.insert("supervisor_cli".into(), "codex".into());
    hook.last_heartbeat -= chrono::Duration::seconds(60);
    stamp_pid_fingerprint(&mut hook, pid);
    store.register(&hook).unwrap();
    let committed = store.get(&hook.id).unwrap();

    for (session, name) in [
        (hook.id.as_str(), "other-harness-supervisor"),
        // No hook committed this one, and this daemon does not write it.
        ("uncommitted-session", "uncommitted-supervisor"),
    ] {
        daemon
            .handle_socket_event(DaemonEvent::SessionStart {
                session_id: session.into(),
                agent_name: Some(name.into()),
                agent_role: Some("supervisor".into()),
                cc_pid: pid,
                clone_path: None,
            })
            .await;
        daemon.await_cloud_presence().await;
        // The refused start leaves the PID on the registration it had.
        assert!(
            matches!(daemon.handle_socket_event(DaemonEvent::GetSession { cc_pid: pid }).await,
            DaemonResponse::Session { session_id } if session_id == hook.id),
            "{session}"
        );
    }

    let after = store.get(&hook.id).unwrap();
    assert!(cas_store::same_registration(&committed, &after));
    assert_eq!(after.factory_session.as_deref(), Some("other-factory"));
    assert_eq!(after.metadata.get("supervisor_cli").map(String::as_str), Some("codex"));
    assert!(store.get("uncommitted-session").is_err());
    assert!(daemon.heartbeat_id().is_none());
    assert!(after.last_heartbeat > committed.last_heartbeat, "a live harness is refreshed");

    // The recorded PID now names another process. A start naming it neither
    // refreshes that supervisor nor publishes it.
    let mut recycled = after.clone();
    recycled.pid_starttime = recycled.pid_starttime.map(|start| start + 1);
    store.update(&recycled).unwrap();
    let recycled = store.get(&hook.id).unwrap();
    assert_ne!(recycled.pid_starttime, after.pid_starttime);
    fx.cloud.state().agents.clear();
    daemon.pid_sessions.write().await.remove(&pid);
    daemon
        .handle_socket_event(DaemonEvent::SessionStart {
            session_id: hook.id.clone(),
            agent_name: Some(hook.name.clone()),
            agent_role: Some("supervisor".into()),
            cc_pid: pid,
            clone_path: None,
        })
        .await;
    daemon.await_cloud_presence().await;
    assert_eq!(store.get(&hook.id).unwrap().last_heartbeat, recycled.last_heartbeat);
    assert!(!fx.cloud.state().agents.contains_key(&hook.id));
    assert!(matches!(
        daemon.handle_socket_event(DaemonEvent::GetSession { cc_pid: pid }).await,
        DaemonResponse::NoSession
    ));

    // Publication asks the same of the process. A recycled PID is not
    // published, a live harness returns through the 404 retry, and one that
    // exits during the heartbeat is not registered again, reaped or not.
    let coordinator = presence::project_coordinator(&fx.cas_root).unwrap();
    assert_eq!(
        presence::register_now(&coordinator, &fx.cas_root, &recycled, Utc::now()).state,
        PresenceState::Failing
    );
    assert!(!fx.cloud.state().agents.contains_key(&hook.id));
    store.update(&after).unwrap();
    let live = store.get(&hook.id).unwrap();
    assert_eq!(
        presence::tick(&coordinator, &fx.cas_root, &live, Utc::now()),
        presence::TickAction::Reregistered
    );
    assert!(fx.cloud.state().agents.contains_key(&hook.id));
    let published = fx.cloud.state().registrations.len();
    let harness = Arc::new(Mutex::new(harness));
    let exiting = harness.clone();
    Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path(format!("/api/agents/{}/heartbeat", hook.id)))
        .respond_with(move |_: &Request| {
            let mut harness = exiting.lock().unwrap();
            let _ = harness.0.kill();
            #[cfg(target_os = "linux")]
            for _ in 0..200 {
                if crate::mcp::daemon::pid_is_zombie(harness.0.id()) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            #[cfg(not(target_os = "linux"))]
            let _ = harness.0.wait();
            ResponseTemplate::new(404).set_body_string("agent not found")
        })
        .with_priority(1)
        .mount(&fx._server)
        .await;
    assert_eq!(
        presence::tick(&coordinator, &fx.cas_root, &live, Utc::now()),
        presence::TickAction::Waiting
    );
    assert_eq!(
        presence::register_now(&coordinator, &fx.cas_root, &live, Utc::now()).state,
        PresenceState::Failing
    );
    assert_eq!(fx.cloud.state().registrations.len(), published);
    #[cfg(target_os = "linux")]
    assert!(crate::mcp::daemon::pid_is_zombie(pid));
    let _ = harness.lock().unwrap().0.wait();
}

/// A SessionEnd for an earlier transcript can arrive after a replacement
/// backend registered under the same harness. The registration that is still
/// current stays bound; an end the hook recorded releases it.
#[cfg(unix)]
#[tokio::test]
async fn late_session_end_keeps_the_current_supervisor_bound_cas_7a27() {
    let (fx, daemon) = fixture("cas-7a27").await;
    let store = open_agent_store(&fx.cas_root).unwrap();
    let id = "rebound-supervisor";
    // The row a replacement backend commits: its own PID under the harness.
    let mut agent = Agent::new(id.into(), "supervisor".into());
    agent.role = AgentRole::Supervisor;
    agent.factory_session = Some(SESSION.into());
    agent.cc_session_id = Some("later-transcript".into());
    agent.pid = Some(std::process::id());
    stamp_pid_fingerprint(&mut agent, std::process::id());
    agent.ppid = Some(our_cc_pid());
    agent.metadata.insert(
        PPID_STARTTIME_KEY.into(),
        read_pid_starttime(our_cc_pid()).unwrap().to_string(),
    );
    store.register(&agent).unwrap();
    // No start reached this daemon: its heartbeat adopts the row by its own PID.
    heartbeat_tick(&daemon).await;
    assert_eq!(daemon.heartbeat_id().as_deref(), Some(id));
    assert!(fx.cloud.state().agents.contains_key(id));

    for ended in [false, true] {
        if ended {
            cas_store::SqliteAgentStore::open(&fx.cas_root)
                .unwrap()
                .record_session_end(id, Some("exit"))
                .unwrap();
        }
        daemon
            .handle_socket_event(DaemonEvent::SessionEnd {
                session_id: id.into(),
                cc_pid: Some(our_cc_pid()),
            })
            .await;
        let mapped = matches!(
            daemon.handle_socket_event(DaemonEvent::GetSession { cc_pid: our_cc_pid() }).await,
            DaemonResponse::Session { session_id } if session_id == id
        );
        assert_eq!((daemon.heartbeat_id().is_some(), mapped), (!ended, !ended));
        let beats = fx.cloud.state().heartbeats.len();
        heartbeat_tick(&daemon).await;
        assert_eq!(fx.cloud.state().heartbeats.len() > beats, !ended);
    }

    // The socket also serves another harness's supervisor. This daemon is not
    // its process, and its mapping outlives a late end all the same.
    let mut harness = crate::bounded_process::Command::new("sh")
        .args(["-c", "read line"])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let sibling_pid = harness.id();
    let sibling = "sibling-supervisor";
    let mut row = Agent::new(sibling.into(), "sibling".into());
    row.role = AgentRole::Supervisor;
    row.cc_session_id = Some(sibling.into());
    row.pid = Some(sibling_pid);
    stamp_pid_fingerprint(&mut row, sibling_pid);
    store.register(&row).unwrap();
    daemon.pid_sessions.write().await.insert(sibling_pid, sibling.into());
    let mut mapped = Vec::new();
    for ended in [false, true] {
        if ended {
            cas_store::SqliteAgentStore::open(&fx.cas_root)
                .unwrap()
                .record_session_end(sibling, Some("exit"))
                .unwrap();
        }
        daemon
            .handle_socket_event(DaemonEvent::SessionEnd {
                session_id: sibling.into(),
                cc_pid: Some(sibling_pid),
            })
            .await;
        mapped.push(matches!(
            daemon.handle_socket_event(DaemonEvent::GetSession { cc_pid: sibling_pid }).await,
            DaemonResponse::Session { session_id } if session_id == sibling
        ));
    }
    let _ = harness.kill();
    let _ = harness.wait();
    assert_ne!(sibling_pid, our_cc_pid());
    assert_eq!(mapped, [true, false]);
}

/// The hook commits a start before it notifies the socket. A notification
/// handled after that session's terminal end is not a second start.
#[tokio::test]
async fn start_notice_after_a_terminal_end_starts_nothing_cas_7a27() {
    let (fx, daemon) = fixture("cas-7a27").await;
    let agents = crate::store::open_agent_store(&fx.cas_root).unwrap();
    let registry = cas_store::SqliteAgentStore::open(&fx.cas_root).unwrap();
    for id in ["late-notice-deleted", "late-notice-retained"] {
        let committed = hook_start(&fx.cas_root, id, id).unwrap();
        if id == "late-notice-retained" {
            // A failed delete leaves the ended row active.
            registry.record_session_end(id, Some("exit")).unwrap();
        } else {
            let root = fx.cas_root.clone();
            tokio::task::spawn_blocking(move || crate::hooks::handlers::handle_session_end(
                &crate::hooks::HookInput {
                    session_id: id.into(),
                    reason: Some("exit".into()),
                    ..Default::default()
                }, Some(&root))).await.unwrap().unwrap();
            assert!(agents.get(id).is_err());
            assert!(registry.last_supervisor_end(id).unwrap().is_some());
        }
        // A stamped supervisor's own start named no role.
        for role in [Some("supervisor"), None] {
            daemon
                .handle_socket_event(DaemonEvent::SessionStart {
                    session_id: id.into(),
                    agent_name: Some(id.into()),
                    agent_role: role.map(Into::into),
                    cc_pid: our_cc_pid(),
                    clone_path: None,
                })
                .await;
            daemon.await_cloud_presence().await;
            assert!(daemon.heartbeat_id().is_none(), "{id} {role:?}");
            assert!(!fx.cloud.state().agents.contains_key(id), "{id} {role:?}");
            assert!(
                matches!(
                    daemon.handle_socket_event(DaemonEvent::GetSession { cc_pid: our_cc_pid() }).await,
                    DaemonResponse::NoSession
                ),
                "{id} {role:?}"
            );
            match agents.get(id) {
                Ok(row) => {
                    assert_eq!(id, "late-notice-retained", "{role:?}");
                    assert_eq!(row.registered_at, committed.registered_at);
                    assert!(registry.session_end_recorded(id).unwrap());
                }
                Err(_) => assert_eq!(id, "late-notice-deleted", "{role:?}"),
            }
        }
    }

    // A start the harness makes after that end is a new incarnation.
    let id = "late-notice-deleted";
    let resumed = daemon_for(&fx.cas_root);
    session_start(&resumed, id, id).await;
    assert_eq!(resumed.heartbeat_id().as_deref(), Some(id));
    assert!(fx.cloud.state().agents.contains_key(id));

    // An ended session's late notice does not take the live session's PID.
    resumed
        .handle_socket_event(DaemonEvent::SessionStart {
            session_id: "late-notice-retained".into(),
            agent_name: Some("late-notice-retained".into()),
            agent_role: Some("supervisor".into()),
            cc_pid: our_cc_pid(),
            clone_path: None,
        })
        .await;
    assert!(
        matches!(resumed.handle_socket_event(DaemonEvent::GetSession { cc_pid: our_cc_pid() }).await,
        DaemonResponse::Session { session_id } if session_id == id)
    );
}

#[tokio::test]
async fn cas_6383_supervisor_reregistration_retires_prior_cloud_presence_and_supersedes_during_503() {
    let (fx, daemon) = fixture("cas-b391").await;
    let store = open_agent_store(&fx.cas_root).unwrap();
    let old_id = "codex-warm-cardinal-96-old";
    let mid_id = "codex-warm-cardinal-96-mid";
    let new_id = "codex-warm-cardinal-96-new";

    // 1. Initial supervisor registers locally and in Cloud.
    session_start(&daemon, old_id, "warm-cardinal-96").await;
    assert_eq!(peer_ids(&fx.peer_root, "someone-else"), vec![(old_id.into(), Some("cas-b391".into()))]);

    // 2. Simulate dead-PID local stale scan (daemon.rs marks stale locally
    //    while Cloud still shows active), then re-register under `mid_id` in
    //    the same verified factory session with a new harness process.
    let mut stale_old = store.get(old_id).unwrap();
    stale_old.status = AgentStatus::Stale;
    stale_old.pid = Some(i32::MAX as u32);
    store.update(&stale_old).unwrap();
    session_start(&daemon, mid_id, "warm-cardinal-96").await;
    assert_eq!(store.get(old_id).unwrap().status, AgentStatus::Shutdown);
    assert!(fx.cloud.state().shutdowns.iter().any(|id| id == old_id));
    assert!(!fx.cloud.state().agents.contains_key(old_id));
    assert_eq!(peer_ids(&fx.peer_root, "someone-else"), vec![(mid_id.into(), Some("cas-b391".into()))]);

    // 3. Simulate a force-killed pane (mid_id's process exits while still
    //    Active locally) and re-register under `new_id` while Cloud `/shutdown`
    //    fails with 503: both rows stay active in Cloud, yet `META_SUPERSEDES`
    //    collapses discovery to `new_id` and `name@machine` resolves unambiguously.
    let mut dead_mid = store.get(mid_id).unwrap();
    dead_mid.pid = Some(i32::MAX as u32);
    store.update(&dead_mid).unwrap();
    fx.cloud.state().reject_shutdowns = true;
    session_start(&daemon, new_id, "warm-cardinal-96").await;
    assert_eq!(store.get(mid_id).unwrap().status, AgentStatus::Shutdown);
    {
        let state = fx.cloud.state();
        assert!(state.agents.contains_key(mid_id), "503 left mid_id active in Cloud");
        assert!(state.agents.contains_key(new_id));
        let supersedes = state.agents[new_id]["metadata"][META_SUPERSEDES]
            .as_str()
            .unwrap_or_default();
        assert!(supersedes.contains(mid_id), "expected {mid_id} in {supersedes}");
    }
    let peers = match crate::cloud::peers::discover_peers(&fx.peer_root, Some("someone-else")).unwrap() {
        crate::cloud::peers::PeerDiscovery::Found { peers, .. } => peers,
        other => panic!("expected peers, got {other:?}"),
    };
    assert_eq!(
        peers.iter().map(|peer| peer.agent_id.as_str()).collect::<Vec<_>>(),
        [new_id]
    );
    let target = format!("warm-cardinal-96@{}", crate::cloud::peers::machine_label_for(&fx.cas_root));
    assert_eq!(
        crate::cloud::peer_mailbox::resolve_peer_target(&peers, &target)
            .unwrap()
            .unwrap()
            .agent_id,
        new_id
    );

    // 4. Once Cloud `/shutdown` recovers, drain retires `mid_id` in Cloud too.
    fx.cloud.state().reject_shutdowns = false;
    let coordinator = presence::project_coordinator(&fx.cas_root).unwrap();
    crate::cloud::shutdown::drain(
        &fx.cas_root,
        &coordinator,
        Utc::now() + chrono::Duration::seconds(60),
    )
    .unwrap();
    assert!(!fx.cloud.state().agents.contains_key(mid_id));
    assert_eq!(peer_ids(&fx.peer_root, "someone-else"), vec![(new_id.into(), Some("cas-b391".into()))]);
}
