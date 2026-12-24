use crate::agent_store::SqliteAgentStore;
use crate::{AgentStore, SqliteTaskStore, TaskStore};
use crate::{DeliveryStage, PromptQueueStore, SqlitePromptQueueStore};
use cas_types::{Agent, AgentRole, AgentStatus, AgentType, ClaimResult};
use chrono::{Duration, Utc};
use rusqlite::params;
use tempfile::TempDir;

fn create_test_store(env: &mut crate::test_env_guard::TestEnvGuard) -> (TempDir, SqliteAgentStore) {
    let temp = TempDir::new().unwrap();
    env.set("CAS_ROOT", temp.path());
    let store = SqliteAgentStore::open(temp.path()).unwrap();
    store.init().unwrap();
    (temp, store)
}

#[test]
fn test_agent_crud() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);

    // Register agent
    let agent = Agent::new("agent-test".to_string(), "Test Agent".to_string());
    store.register(&agent).unwrap();

    // Get agent
    let retrieved = store.get("agent-test").unwrap();
    assert_eq!(retrieved.name, "Test Agent");
    assert_eq!(retrieved.status, AgentStatus::Active);

    // Update agent
    let mut updated = retrieved;
    updated.name = "Updated Agent".to_string();
    store.update(&updated).unwrap();

    let retrieved = store.get("agent-test").unwrap();
    assert_eq!(retrieved.name, "Updated Agent");

    // List agents
    let agents = store.list(None).unwrap();
    assert_eq!(agents.len(), 1);

    // Unregister
    store.unregister("agent-test").unwrap();
    store.unregister("agent-test").unwrap();
    assert!(store.get("agent-test").is_err());
}

// --- cas-b157: typed pid_starttime field round-trips through INSERT/UPDATE/SELECT

#[test]
fn test_agent_pid_starttime_round_trips_through_register_and_update() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);

    // Register with pid_starttime set — INSERT path.
    let mut agent = Agent::new("agent-pidrs".to_string(), "pid-rs".to_string());
    agent.pid = Some(1234);
    agent.pid_starttime = Some(1_616_103);
    store.register(&agent).unwrap();

    let retrieved = store.get("agent-pidrs").unwrap();
    assert_eq!(
        retrieved.pid_starttime,
        Some(1_616_103),
        "INSERT must persist pid_starttime and SELECT must read it back"
    );

    // Update path — different value.
    let mut updated = retrieved;
    updated.pid_starttime = Some(2_000_000);
    store.update(&updated).unwrap();

    let re_retrieved = store.get("agent-pidrs").unwrap();
    assert_eq!(
        re_retrieved.pid_starttime,
        Some(2_000_000),
        "UPDATE must overwrite pid_starttime"
    );
}

#[test]
fn test_agent_factory_session_round_trips_through_register_and_update() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);

    let mut agent = Agent::new("agent-factory".to_string(), "factory worker".to_string());
    agent.factory_session = Some("factory-session-a".to_string());
    store.register(&agent).unwrap();

    let retrieved = store.get("agent-factory").unwrap();
    assert_eq!(
        retrieved.factory_session.as_deref(),
        Some("factory-session-a"),
        "INSERT must persist factory_session and SELECT must read it back"
    );

    let mut updated = retrieved;
    updated.factory_session = Some("factory-session-b".to_string());
    store.update(&updated).unwrap();

    let re_retrieved = store.get("agent-factory").unwrap();
    assert_eq!(
        re_retrieved.factory_session.as_deref(),
        Some("factory-session-b"),
        "UPDATE must overwrite factory_session"
    );
}

/// A writer that read a row may change it only while that registration
/// stands: not after a backend swap, and not to revive an ended session.
#[test]
fn later_writers_land_only_on_the_registration_they_read_cas_7a27() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);
    store.register(&Agent::new("writer".to_string(), "writer".to_string())).unwrap();
    let read = store.get("writer").unwrap();
    let mut next = read.clone();
    next.metadata.insert("note".into(), "kept".into());
    store.update_if_current(&read, &next).unwrap();
    assert_eq!(store.patch_metadata(&read, "focus", Some("cas-1")).unwrap(), Some(None));

    let mut swapped = store.get("writer").unwrap();
    swapped.pid = Some(swapped.pid.unwrap_or(1) + 1);
    store.update(&swapped).unwrap();
    let mut late = read.clone();
    late.metadata.insert("note".into(), "rolled back".into());
    assert!(store.update_if_current(&read, &late).is_err());
    assert_eq!(store.patch_metadata(&read, "focus", Some("cas-2")).unwrap(), None);
    let current = store.get("writer").unwrap();
    assert_eq!(current.pid, swapped.pid);
    assert_eq!(current.metadata.get("note").map(String::as_str), Some("kept"));
    assert_eq!(current.metadata.get("focus").map(String::as_str), Some("cas-1"));

    let mut ended = current.clone();
    ended.status = AgentStatus::Shutdown;
    store.update(&ended).unwrap();
    assert!(store.update_if_current(&current, &current).is_err());
    assert_eq!(store.patch_metadata(&current, "focus", None).unwrap(), None);
    assert_eq!(store.get("writer").unwrap().status, AgentStatus::Shutdown);
}

/// An explicit start that drops a transport recovery's marker takes a new
/// epoch in that write, even on a clock tie. A reconnect that carries the
/// marker keeps the epoch.
#[test]
fn dropping_a_recovery_marker_advances_the_epoch_in_the_same_write_cas_7a27() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);
    let mut recovered = Agent::new("resumed".to_string(), "resumed".to_string());
    recovered.role = AgentRole::Supervisor;
    recovered.cc_session_id = Some("transcript".to_string());
    recovered.metadata.insert("recovered_session_end".into(), "end-1".into());
    store.register(&recovered).unwrap();
    let epoch = store.get("resumed").unwrap().registered_at;
    store.register(&recovered).unwrap();
    assert_eq!(store.get("resumed").unwrap().registered_at, epoch);

    let mut explicit = store.get("resumed").unwrap();
    explicit.metadata.remove("recovered_session_end");
    store.register(&explicit).unwrap();
    let resumed = store.get("resumed").unwrap();
    assert!(resumed.registered_at > epoch, "the recovered epoch survived an explicit start");
    assert!(!resumed.metadata.contains_key("recovered_session_end"));
}

/// A new epoch is spelled the way every reader spells it, so a start whose
/// epoch lands on a whole second still matches its own row. A shut down row
/// takes a later epoch on a clock tie as well.
#[test]
fn an_epoch_moved_onto_a_whole_second_still_matches_its_supervisor_cas_7a27() {
    for at in ["2026-12-16T01:36:41.999+00:00", "2026-12-16T01:36:41.998500+00:00"] {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let (_temp, store) = create_test_store(&mut env);
        let mut recovered = Agent::new("resumed".to_string(), "resumed".to_string());
        recovered.role = AgentRole::Supervisor;
        recovered.cc_session_id = Some("transcript".to_string());
        recovered.registered_at =
            chrono::DateTime::parse_from_rfc3339(at).unwrap().with_timezone(&Utc);
        recovered.metadata.insert("recovered_session_end".into(), "end-1".into());
        store.register(&recovered).unwrap();

        let mut explicit = store.get("resumed").unwrap();
        explicit.metadata.remove("recovered_session_end");
        store.register(&explicit).unwrap();
        let resumed = store.get("resumed").unwrap();
        assert_eq!(resumed.registered_at, recovered.registered_at + Duration::milliseconds(1), "{at}");
        assert!(store.current_supervisor_registration(&resumed).unwrap(), "{at}");
        assert!(store.heartbeat_registration(&resumed).unwrap(), "{at}");

        let mut ended = resumed.clone();
        ended.status = AgentStatus::Shutdown;
        store.update(&ended).unwrap();
        store.register(&resumed).unwrap();
        let restarted = store.get("resumed").unwrap();
        assert!(restarted.registered_at > resumed.registered_at, "{at}");
        assert!(store.current_supervisor_registration(&restarted).unwrap(), "{at}");
    }
}

/// An absent-only registration writes a row for an ID that has none. It
/// leaves a row that another start wrote first, and an ended supervisor gone.
#[test]
fn an_absent_only_registration_neither_overwrites_nor_resurrects_cas_7a27() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);
    let mut live = Agent::new("live".to_string(), "live".to_string());
    live.role = AgentRole::Supervisor;
    live.pid = Some(4242);
    live.metadata.insert("ppid_starttime".into(), "7".into());
    assert!(store.register_absent(&live).unwrap());

    let late = Agent::new("live".to_string(), "late".to_string());
    assert!(!store.register_absent(&late).unwrap());
    let kept = store.get("live").unwrap();
    assert_eq!((kept.name.as_str(), kept.pid), ("live", Some(4242)));
    assert_eq!(kept.metadata.get("ppid_starttime").map(String::as_str), Some("7"));

    store.unregister("live").unwrap();
    assert!(!store.register_absent(&live).unwrap());
    assert!(store.get("live").is_err());
}

/// A terminal SessionEnd that observed the epoch before a transport recovery
/// ends the recovered row after it stopped being live, with or without an end
/// of its own, and a later unregister cannot reopen it. A retained row that
/// does not continue the lineage leaves the observed epoch's end final.
#[test]
fn a_terminal_end_reaches_a_recovered_row_that_is_no_longer_live_cas_7a27() {
    for (linked, own_end) in [(true, true), (true, false), (false, false)] {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let (_temp, store) = create_test_store(&mut env);
        let mut first = Agent::new("sup".to_string(), "sup".to_string());
        first.role = AgentRole::Supervisor;
        first.cc_session_id = Some("transcript".to_string());
        store.register(&first).unwrap();
        let observed = store.get("sup").unwrap();
        store.shutdown_registration(&observed, Some("front_transport_closed")).unwrap();
        store.unregister_registration(&observed).unwrap();
        let lost = store.last_supervisor_end("sup").unwrap().unwrap().1;

        let mut next = observed.clone();
        next.registered_at = observed.registered_at + Duration::milliseconds(1);
        if linked {
            next.metadata.insert("recovered_session_end".into(), lost.id);
        }
        store.register(&next).unwrap();
        let mut retained = store.get("sup").unwrap();
        if own_end {
            store.shutdown_registration(&retained, Some("front_transport_closed")).unwrap();
        } else {
            retained.status = AgentStatus::Stale;
            store.update(&retained).unwrap();
        }

        let case = format!("linked {linked}, own end {own_end}");
        let exit = "exit";
        let ended = store.record_harness_end("transcript", Some(&observed), exit, |_| false).unwrap();
        assert_eq!(ended.map(|row| row.registered_at), linked.then_some(retained.registered_at), "{case}");
        let epoch = if linked { retained.registered_at } else { observed.registered_at };
        let end = store.last_supervisor_end("sup").unwrap().unwrap().1;
        assert_eq!((end.reason.as_str(), end.registered_at), (exit, epoch.to_rfc3339()), "{case}");
        if linked {
            store.unregister("sup").unwrap();
            assert_eq!(store.last_supervisor_end("sup").unwrap().unwrap().1.reason, exit, "{case}");
        }
    }
}

/// A replacement or repair of the same live supervisor keeps the claims its
/// row records at the write. A new public session, another factory session,
/// a row that is no longer live and a retired row pass none on.
#[test]
fn a_replacement_keeps_the_claims_its_live_row_records_cas_7a27() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);
    env.set("CAS_FACTORY_SESSION", "factory");
    let (focus, sources) = ("cloud_focus_epic", "cloud_source_claims");
    let claims = |row: &Agent| [focus, sources].map(|key| row.metadata.get(key).cloned());
    let replacement = || {
        let mut agent = Agent::new("sup".to_string(), "sup".to_string());
        agent.role = AgentRole::Supervisor;
        agent
    };
    let (epic, keys, later) = ("epic-1".to_string(), "[\"a\"]".to_string(), "[\"b\"]".to_string());
    let none: [Option<String>; 2] = [None, None];
    store.register(&replacement()).unwrap();

    let prior = store.get("sup").unwrap();
    assert!(store.patch_metadata(&prior, focus, Some(&epic)).unwrap().is_some());
    assert!(store.patch_metadata(&prior, sources, Some(&keys)).unwrap().is_some());
    let kept = store.register_mcp(&replacement(), Some(&prior), None, None, false).unwrap();
    assert_eq!(claims(&kept), [Some(epic.clone()), Some(keys)]);

    let snapshot = store.get("sup").unwrap();
    assert!(store.patch_metadata(&snapshot, focus, None).unwrap().is_some());
    assert!(store.patch_metadata(&snapshot, sources, Some(&later)).unwrap().is_some());
    let repaired = store.register_mcp(&snapshot, Some(&snapshot), None, None, false).unwrap();
    assert_eq!(claims(&repaired), [None, Some(later.clone())]);

    let read = store.get("sup").unwrap();
    let mut explicit = replacement();
    explicit.registered_at = read.registered_at + Duration::milliseconds(1);
    let started = store.register_mcp(&explicit, Some(&read), None, None, true).unwrap();
    assert_eq!(claims(&started), none);

    let read = store.get("sup").unwrap();
    assert!(store.patch_metadata(&read, focus, Some(&epic)).unwrap().is_some());
    env.remove("CAS_FACTORY_SESSION");
    let foreign = store.register_mcp(&replacement(), Some(&read), None, None, false).unwrap();
    assert_eq!(claims(&foreign), none);
    env.set("CAS_FACTORY_SESSION", "factory");

    let mut stale = store.get("sup").unwrap();
    stale.metadata.insert(focus.to_string(), epic.clone());
    stale.status = AgentStatus::Stale;
    store.update(&stale).unwrap();
    let read = store.get("sup").unwrap();
    assert_eq!(claims(&read), [Some(epic.clone()), None]);
    let revived = store.register_mcp(&replacement(), Some(&read), None, None, false).unwrap();
    assert_eq!(claims(&revived), none);

    let read = store.get("sup").unwrap();
    assert!(store.patch_metadata(&read, focus, Some(&epic)).unwrap().is_some());
    store.shutdown_registration(&read, Some("front_transport_closed")).unwrap();
    store.unregister_registration(&read).unwrap();
    let lost = store.last_supervisor_end("sup").unwrap().unwrap().1;
    let recovered = store.register_mcp(&replacement(), None, Some(&lost), None, false).unwrap();
    assert_eq!(claims(&recovered), none);
}

/// A reaper lists rows and acts later: a heartbeat or a resume in between
/// must leave the row alone.
#[test]
fn reapers_act_only_on_the_row_they_listed_cas_7a27() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);
    store.register(&Agent::new("reaped".to_string(), "reaped".to_string())).unwrap();
    let listed = store.get("reaped").unwrap();
    store.heartbeat("reaped").unwrap();
    assert!(!store.mark_stale_as_listed(&listed).unwrap());
    assert_eq!(store.get("reaped").unwrap().status, AgentStatus::Active);

    let listed = store.get("reaped").unwrap();
    assert!(store.mark_stale_as_listed(&listed).unwrap());
    let stale = store.get("reaped").unwrap();
    assert_eq!(stale.status, AgentStatus::Stale);

    store.revive("reaped").unwrap();
    assert!(!store.purge_as_listed(&stale).unwrap());
    let mut ended = store.get("reaped").unwrap();
    assert!(ended.is_alive());
    ended.status = AgentStatus::Shutdown;
    store.update(&ended).unwrap();
    assert!(store.purge_as_listed(&store.get("reaped").unwrap()).unwrap());
    assert!(store.get("reaped").is_err());
}

#[test]
fn test_agent_factory_session_stamps_from_env_and_survives_absent_reregister() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);
    env.set("CAS_FACTORY_SESSION", "env-session-a");

    let agent = Agent::new("agent-env-factory".to_string(), "env factory".to_string());
    assert!(agent.factory_session.is_none());
    store.register(&agent).unwrap();

    let retrieved = store.get("agent-env-factory").unwrap();
    assert_eq!(retrieved.factory_session.as_deref(), Some("env-session-a"));

    env.remove("CAS_FACTORY_SESSION");
    let mut reregister = Agent::new("agent-env-factory".to_string(), "env factory 2".to_string());
    reregister.factory_session = None;
    store.register(&reregister).unwrap();

    let retrieved = store.get("agent-env-factory").unwrap();
    assert_eq!(
        retrieved.factory_session.as_deref(),
        Some("env-session-a"),
        "re-register without struct/env session must not erase existing tag"
    );
}

#[test]
fn test_agent_factory_session_update_none_preserves_existing_tag() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);

    let mut agent = Agent::new("agent-update-preserve".to_string(), "preserve".to_string());
    agent.factory_session = Some("session-original".to_string());
    store.register(&agent).unwrap();

    let mut updated = store.get("agent-update-preserve").unwrap();
    updated.name = "preserved after update".to_string();
    updated.factory_session = None;
    store.update(&updated).unwrap();

    let retrieved = store.get("agent-update-preserve").unwrap();
    assert_eq!(
        retrieved.factory_session.as_deref(),
        Some("session-original"),
        "update without struct session must preserve existing tag"
    );
}

/// GH #677 / #678: a supervisor restart changes the factory session id but
/// not the logical supervisor identity.  The new registration must adopt the
/// still-running workers and retire the prior supervisor row in one store
/// transition, otherwise every session-scoped coordination surface loses the
/// worker and the old supervisor later expires as a pseudo-worker death.
#[test]
fn supervisor_reregistration_rehomes_workers_and_supersedes_the_old_row() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (temp, store) = create_test_store(&mut env);

    let mut original_supervisor = Agent::new(
        "supervisor-session-1".to_string(),
        "steady-fox-24".to_string(),
    );
    original_supervisor.role = AgentRole::Supervisor;
    original_supervisor.machine_id = Some("machine-a".into());
    original_supervisor.factory_session = Some("factory-session-1".to_string());
    store.register(&original_supervisor).unwrap();

    let mut worker = Agent::new("worker-session".to_string(), "wild-cobra-45".to_string());
    worker.role = AgentRole::Worker;
    worker.agent_type = AgentType::Worker;
    worker.factory_session = Some("factory-session-1".to_string());
    store.register(&worker).unwrap();

    let mut replacement_supervisor = Agent::new(
        "supervisor-session-2".to_string(),
        "steady-fox-24".to_string(),
    );
    replacement_supervisor.role = AgentRole::Supervisor;
    replacement_supervisor.machine_id = Some("machine-a".into());
    replacement_supervisor.factory_session = Some("factory-session-2".to_string());
    store.register(&replacement_supervisor).unwrap();

    let mut peer = replacement_supervisor.clone();
    peer.id = "peer-supervisor".into();
    peer.machine_id = Some("machine-b".into());
    peer.factory_session = Some("peer-factory".into());
    store.register(&peer).unwrap();
    assert_eq!(store.get(&replacement_supervisor.id).unwrap().status, AgentStatus::Active);

    let active_supervisors = store
        .list(Some(AgentStatus::Active))
        .unwrap()
        .into_iter()
        .filter(|agent| agent.role == AgentRole::Supervisor && agent.name == "steady-fox-24"
            && agent.machine_id == original_supervisor.machine_id)
        .collect::<Vec<_>>();
    assert_eq!(
        active_supervisors.len(),
        1,
        "a logical supervisor must have exactly one active registry row after restart"
    );
    assert_eq!(active_supervisors[0].id, "supervisor-session-2");
    assert_eq!(
        store.get("supervisor-session-1").unwrap().status,
        AgentStatus::Shutdown,
        "the prior supervisor row must be superseded, not left active to expire"
    );

    let rehomed_worker = store.get("worker-session").unwrap();
    assert_eq!(
        rehomed_worker.factory_session.as_deref(),
        Some("factory-session-2"),
        "a still-active worker must move with its logical supervisor"
    );
    assert!(
        rehomed_worker.visible_to_factory_session(Some("factory-session-2")),
        "worker_status, worker_activity, and delivery target discovery all use this visibility gate"
    );

    // Exercise the real session-scoped queue selector used by the factory
    // daemon after it builds targets from the active registry roster.
    let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
    queue.init().unwrap();
    let message_id = queue
        .enqueue_full(
            "supervisor",
            "wild-cobra-45",
            "restart survived",
            Some("factory-session-2"),
            Some("restart reachability probe"),
            None,
        )
        .unwrap();
    let target_names = store
        .list(Some(AgentStatus::Active))
        .unwrap()
        .into_iter()
        .filter(|agent| {
            agent.role == AgentRole::Worker
                && agent.visible_to_factory_session(Some("factory-session-2"))
        })
        .map(|agent| agent.name)
        .collect::<Vec<_>>();
    let target_refs = target_names.iter().map(String::as_str).collect::<Vec<_>>();
    let selected = queue
        .peek_for_targets(&target_refs, Some("factory-session-2"), 10)
        .unwrap();
    assert_eq!(
        selected.len(),
        1,
        "the restarted supervisor must still reach its worker"
    );
    assert_eq!(selected[0].id, message_id);
    queue.mark_transport_delivered(message_id).unwrap();
    assert_eq!(
        queue
            .message_delivery_report(message_id)
            .unwrap()
            .unwrap()
            .stage,
        DeliveryStage::Delivered,
        "delivery must advance past awaiting_delivery"
    );
}

#[test]
fn distinct_supervisor_registration_does_not_steal_another_factorys_workers() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);

    let mut first_supervisor = Agent::new(
        "supervisor-a-session".to_string(),
        "supervisor-a".to_string(),
    );
    first_supervisor.role = AgentRole::Supervisor;
    first_supervisor.factory_session = Some("factory-a".to_string());
    store.register(&first_supervisor).unwrap();

    let mut worker = Agent::new("worker-a-session".to_string(), "worker-a".to_string());
    worker.role = AgentRole::Worker;
    worker.factory_session = Some("factory-a".to_string());
    store.register(&worker).unwrap();

    let mut second_supervisor = Agent::new(
        "supervisor-b-session".to_string(),
        "supervisor-b".to_string(),
    );
    second_supervisor.role = AgentRole::Supervisor;
    second_supervisor.factory_session = Some("factory-b".to_string());
    store.register(&second_supervisor).unwrap();

    assert_eq!(
        store
            .get("worker-a-session")
            .unwrap()
            .factory_session
            .as_deref(),
        Some("factory-a"),
        "logical supervisor identity, not registration recency, owns worker re-homing"
    );
    assert_eq!(
        store.get("supervisor-a-session").unwrap().status,
        AgentStatus::Active,
        "a differently named supervisor must not supersede the existing factory"
    );
}

#[test]
fn test_agent_pid_starttime_none_round_trips_as_null() {
    // Legacy / non-Linux path: no fingerprint → column is NULL → typed
    // field reads back as None (not Some(0) or a parse-defaulted value).
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);

    let agent = Agent::new("agent-no-fp".to_string(), "no fingerprint".to_string());
    assert!(agent.pid_starttime.is_none());
    store.register(&agent).unwrap();

    let retrieved = store.get("agent-no-fp").unwrap();
    assert!(
        retrieved.pid_starttime.is_none(),
        "None must round-trip as SQL NULL, not coerced to Some(0)"
    );
}

#[test]
fn test_agent_pid_starttime_cleared_on_update_to_none() {
    // Regression: an UPDATE that sets pid_starttime back to None must
    // null the column — otherwise a worker that replaced its process
    // would carry a stale fingerprint forever.
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);

    let mut agent = Agent::new("agent-clr".to_string(), "clear".to_string());
    agent.pid_starttime = Some(42);
    store.register(&agent).unwrap();
    assert_eq!(store.get("agent-clr").unwrap().pid_starttime, Some(42));

    let mut updated = agent.clone();
    updated.pid_starttime = None;
    store.update(&updated).unwrap();
    assert!(store.get("agent-clr").unwrap().pid_starttime.is_none());
}

#[test]
fn test_lease_claim_and_release() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);

    // Register agent
    let agent = Agent::new("agent-1".to_string(), "Agent 1".to_string());
    store.register(&agent).unwrap();

    // Claim task
    let result = store
        .try_claim("task-1", "agent-1", 600, Some("Testing"))
        .unwrap();
    assert!(result.is_success());

    let lease = result.lease().unwrap();
    assert_eq!(lease.task_id, "task-1");
    assert_eq!(lease.agent_id, "agent-1");
    assert_eq!(lease.claim_reason, Some("Testing".to_string()));

    // Verify agent's active task count
    let agent = store.get("agent-1").unwrap();
    assert_eq!(agent.active_tasks, 1);

    // Try to claim same task with different agent - should fail
    let agent2 = Agent::new("agent-2".to_string(), "Agent 2".to_string());
    store.register(&agent2).unwrap();

    let result = store.try_claim("task-1", "agent-2", 600, None).unwrap();
    assert!(!result.is_success());
    match result {
        ClaimResult::AlreadyClaimed { held_by, .. } => {
            assert_eq!(held_by, "agent-1");
        }
        _ => panic!("Expected AlreadyClaimed"),
    }

    // Release lease
    store.release_lease("task-1", "agent-1").unwrap();

    // Now agent-2 can claim
    let result = store.try_claim("task-1", "agent-2", 600, None).unwrap();
    assert!(result.is_success());
}

#[test]
fn test_lease_renewal() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (temp, store) = create_test_store(&mut env);

    let agent = Agent::new("agent-renew".to_string(), "Renew Test".to_string());
    store.register(&agent).unwrap();
    let tasks = SqliteTaskStore::open(temp.path()).unwrap();
    tasks.init().unwrap();
    let mut task = cas_types::Task::new("task-renew".into(), "Running task".into());
    task.status = cas_types::TaskStatus::InProgress;
    task.assignee = Some("agent-renew".into());
    tasks.add(&task).unwrap();

    store
        .try_claim("task-renew", "agent-renew", 60, None)
        .unwrap();

    let before = store.get_lease("task-renew").unwrap().unwrap();
    store.renew_lease("task-renew", "agent-renew", 120).unwrap();
    let after = store.get_lease("task-renew").unwrap().unwrap();

    assert!(after.expires_at > before.expires_at);
    assert_eq!(after.renewal_count, 1);

    // cas-eb7ff: the registry accepts canonical ids and legacy names, but
    // renewal belongs only to the currently assigned, running task.
    let peer = Agent::new("peer-id".into(), "peer-name".into());
    store.register(&peer).unwrap();
    for role in [
        AgentRole::Standard,
        AgentRole::Worker,
        AgentRole::Supervisor,
    ] {
        let mut owner = agent.clone();
        owner.role = role;
        store.update(&owner).unwrap();
        for (assignee, owns_task) in [
            (Some("agent-renew"), true),
            (Some("  AGENT-RENEW  "), true),
            (Some("\tRENEW TEST\n"), true),
            (Some("peer-id"), false),
            (Some("peer-name"), false),
            (None, false),
        ] {
            for status in [
                cas_types::TaskStatus::Open,
                cas_types::TaskStatus::InProgress,
                cas_types::TaskStatus::Blocked,
                cas_types::TaskStatus::Closed,
                cas_types::TaskStatus::Cancelled,
                cas_types::TaskStatus::AwaitingMerge,
            ] {
                let mut task = tasks.get("task-renew").unwrap();
                task.assignee = assignee.map(str::to_string);
                task.status = status;
                tasks.update(&task).unwrap();
                let eligible = status == cas_types::TaskStatus::InProgress && owns_task;
                let before = store.get_lease(&task.id).unwrap().unwrap();
                let renewed = store.renew_lease(&task.id, &agent.id, 120);
                assert_eq!(
                    renewed.is_ok(),
                    eligible,
                    "{role:?}/{assignee:?}/{status:?}"
                );
                store.heartbeat(&agent.id).unwrap();
                let after = store.get_lease(&task.id).unwrap().unwrap();
                assert_eq!(
                    after.renewal_count - before.renewal_count,
                    if eligible { 2 } else { 0 },
                    "{role:?}/{assignee:?}/{status:?}"
                );
                assert_eq!(after.epoch, before.epoch);
            }
        }
    }
    // A display-name collision cannot steal an opaque id assignment.
    let mut replacement = Agent::new("replacement-id".into(), agent.id.clone());
    replacement.registered_at = agent.registered_at + Duration::seconds(1);
    store.register(&replacement).unwrap();
    let mut task = tasks.get("task-renew").unwrap();
    task.status = cas_types::TaskStatus::InProgress;
    task.assignee = Some(agent.id.clone());
    tasks.update(&task).unwrap();
    store.renew_lease(&task.id, &agent.id, 120).unwrap();

    // Restarted sessions reuse a display name, never the old session's id.
    replacement.name = agent.name.clone();
    store.update(&replacement).unwrap();
    task.assignee = Some(agent.name.clone());
    tasks.update(&task).unwrap();
    assert!(store.renew_lease(&task.id, &agent.id, 120).is_err());
    task.assignee = Some(agent.id.clone());
    tasks.update(&task).unwrap();
    store.renew_lease(&task.id, &agent.id, 120).unwrap();

    for status in [AgentStatus::Idle, AgentStatus::Stale, AgentStatus::Shutdown] {
        let mut owner = agent.clone();
        owner.status = status;
        store.update(&owner).unwrap();
        assert_eq!(
            store.renew_lease(&task.id, &agent.id, 120).is_ok(),
            status == AgentStatus::Idle,
            "{status:?}"
        );
    }
    store.update(&agent).unwrap();
    tasks.delete(&task.id).unwrap();
    store.try_claim(&task.id, &agent.id, 60, None).unwrap();
    let before = store.get_lease(&task.id).unwrap().unwrap();
    store.heartbeat(&agent.id).unwrap();
    assert!(store.renew_lease(&task.id, &agent.id, 120).is_err());
    assert_eq!(
        store.get_lease(&task.id).unwrap().unwrap().renewal_count,
        before.renewal_count
    );

    let (_bootstrap_temp, bootstrap) = create_test_store(&mut env);
    bootstrap.register(&agent).unwrap();
    bootstrap
        .try_claim("missing-task", &agent.id, 60, None)
        .unwrap();
    bootstrap.heartbeat(&agent.id).unwrap();
    assert!(
        bootstrap
            .renew_lease("missing-task", &agent.id, 120)
            .is_err()
    );
    assert_eq!(
        bootstrap
            .get_lease("missing-task")
            .unwrap()
            .unwrap()
            .renewal_count,
        0
    );
}

/// Heartbeat must renew an agent's assigned, running task leases,
/// not just worktree leases — this is the root-cause fix for "task leases
/// are never renewed" (found while verifying cas-d165). Before this fix,
/// `renew_lease` had zero production call sites for task leases at all.
#[test]
fn test_heartbeat_only_renews_unexpired_task_leases() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (temp, store) = create_test_store(&mut env);

    let agent = Agent::new(
        "agent-hb-renew".to_string(),
        "Heartbeat Renew Test".to_string(),
    );
    store.register(&agent).unwrap();
    let tasks = SqliteTaskStore::open(temp.path()).unwrap();
    tasks.init().unwrap();
    let mut task = cas_types::Task::new("task-hb-renew".into(), "Running task".into());
    task.status = cas_types::TaskStatus::InProgress;
    task.assignee = Some("agent-hb-renew".into());
    tasks.add(&task).unwrap();

    store
        .try_claim("task-hb-renew", "agent-hb-renew", 60, None)
        .unwrap();

    let before = store.get_lease("task-hb-renew").unwrap().unwrap();

    store.heartbeat("agent-hb-renew").unwrap();

    let after = store.get_lease("task-hb-renew").unwrap().unwrap();
    assert!(
        after.expires_at > before.expires_at,
        "heartbeat must extend the lease's expires_at"
    );
    assert_eq!(
        after.renewal_count, 1,
        "heartbeat-driven renewal must be recorded the same way explicit renew_lease is"
    );

    store.renew_lease("task-hb-renew", "agent-hb-renew", -60).unwrap();
    let expired = store.get_lease("task-hb-renew").unwrap().unwrap();
    store.heartbeat("agent-hb-renew").unwrap();
    assert!(store.renew_lease("task-hb-renew", "agent-hb-renew", 120).is_err());
    assert_eq!(store.get_lease("task-hb-renew").unwrap().unwrap().expires_at, expired.expires_at);
    assert_eq!(store.reclaim_expired_leases().unwrap(), 1);
}

/// cas-85d9: heartbeat must ALSO renew worktree leases at the store layer.
/// Discovered while auditing task leases: worktree leases nominally had a
/// renewal call site (`cas_agent_heartbeat`, the client-invoked MCP
/// `heartbeat` action), but the actual high-frequency production heartbeat
/// is the daemon's internal PID-liveness loop, which calls this `heartbeat`
/// store method directly and never goes through that MCP handler — so
/// worktree leases had the same latent gap as task leases in practice.
#[test]
fn test_heartbeat_renews_worktree_lease_past_original_duration() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);

    let agent = Agent::new(
        "agent-hb-wt-renew".to_string(),
        "Heartbeat Worktree Renew Test".to_string(),
    );
    store.register(&agent).unwrap();

    store
        .try_claim_worktree("wt-hb-renew", "agent-hb-wt-renew", -60)
        .unwrap();

    let before = store.get_worktree_lease("wt-hb-renew").unwrap().unwrap();

    store.heartbeat("agent-hb-wt-renew").unwrap();

    let after = store.get_worktree_lease("wt-hb-renew").unwrap().unwrap();
    assert!(
        after.expires_at > before.expires_at,
        "heartbeat must extend the worktree lease's expires_at"
    );

    // Reclaim now would collect the seeded lease without renewal.
    let reclaimed = store.reclaim_expired_worktree_leases().unwrap();
    assert_eq!(
        reclaimed, 0,
        "a heartbeat-renewed worktree lease must survive past its original claim duration"
    );
}

/// Heartbeat renewal must be scoped to the heartbeating agent's OWN leases
/// — must not accidentally touch or extend another agent's lease.
#[test]
fn test_heartbeat_renewal_does_not_affect_other_agents_leases() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (temp, store) = create_test_store(&mut env);

    let agent_a = Agent::new("agent-hb-a".to_string(), "A".to_string());
    let agent_b = Agent::new("agent-hb-b".to_string(), "B".to_string());
    store.register(&agent_a).unwrap();
    store.register(&agent_b).unwrap();

    let tasks = SqliteTaskStore::open(temp.path()).unwrap();
    tasks.init().unwrap();
    for (id, assignee) in [("task-a", &agent_a.id), ("task-b", &agent_b.id)] {
        let mut task = cas_types::Task::new(id.into(), "Running task".into());
        task.status = cas_types::TaskStatus::InProgress;
        task.assignee = Some(assignee.clone());
        tasks.add(&task).unwrap();
    }

    store.try_claim("task-a", "agent-hb-a", 600, None).unwrap();
    store.try_claim("task-b", "agent-hb-b", 600, None).unwrap();

    let b_before = store.get_lease("task-b").unwrap().unwrap();

    store.heartbeat("agent-hb-a").unwrap();

    assert_eq!(store.get_lease("task-a").unwrap().unwrap().renewal_count, 1);
    let b_after = store.get_lease("task-b").unwrap().unwrap();
    assert_eq!(
        b_after.expires_at, b_before.expires_at,
        "agent-hb-a's heartbeat must not renew agent-hb-b's lease"
    );
    assert_eq!(b_after.renewal_count, 0);
}

#[test]
fn test_expired_lease_reclaim() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);

    let agent = Agent::new("agent-expire".to_string(), "Expire Test".to_string());
    store.register(&agent).unwrap();

    // Seed an already expired active lease.
    store
        .try_claim("task-expire", "agent-expire", -60, None)
        .unwrap();
    // Reclaim expired
    let count = store.reclaim_expired_leases().unwrap();
    assert_eq!(count, 1);

    // Verify no active lease exists (get_lease only returns active leases)
    let lease = store.get_lease("task-expire").unwrap();
    assert!(
        lease.is_none(),
        "Expired lease should not be returned by get_lease"
    );

    // Verify expiration was logged in history
    let history = store.get_lease_history("task-expire", None).unwrap();
    assert_eq!(history[0].event_type, "expired");
    assert_eq!(history.len(), 2);
    assert_eq!(history[1].event_type, "claimed");

    // Another agent can now claim
    let agent2 = Agent::new("agent-2".to_string(), "Agent 2".to_string());
    store.register(&agent2).unwrap();

    let result = store
        .try_claim("task-expire", "agent-2", 600, None)
        .unwrap();
    assert!(result.is_success());
}

#[test]
fn test_list_agent_leases() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);

    let agent = Agent::new("agent-list".to_string(), "List Test".to_string());
    store.register(&agent).unwrap();

    store.try_claim("task-1", "agent-list", 600, None).unwrap();
    store.try_claim("task-2", "agent-list", 600, None).unwrap();
    store.try_claim("task-3", "agent-list", 600, None).unwrap();

    let leases = store.list_agent_leases("agent-list").unwrap();
    assert_eq!(leases.len(), 3);

    // Verify agent's active task count
    let agent = store.get("agent-list").unwrap();
    assert_eq!(agent.active_tasks, 3);
}

#[test]
fn test_mark_stale_releases_leases() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);

    let agent = Agent::new("agent-stale".to_string(), "Stale Test".to_string());
    store.register(&agent).unwrap();

    store
        .try_claim("task-stale", "agent-stale", 600, None)
        .unwrap();

    // Mark agent as stale
    store.mark_stale("agent-stale").unwrap();

    // Verify agent is stale
    let agent = store.get("agent-stale").unwrap();
    assert_eq!(agent.status, AgentStatus::Stale);

    // Verify no active lease exists (get_lease only returns active leases)
    let lease = store.get_lease("task-stale").unwrap();
    assert!(
        lease.is_none(),
        "Revoked lease should not be returned by get_lease"
    );

    // Verify revocation was logged in history
    let history = store.get_lease_history("task-stale", Some(1)).unwrap();
    assert!(!history.is_empty());
    assert_eq!(history[0].event_type, "revoked");

    // Another agent can now claim
    let agent2 = Agent::new("agent-alive".to_string(), "Alive".to_string());
    store.register(&agent2).unwrap();

    let result = store
        .try_claim("task-stale", "agent-alive", 600, None)
        .unwrap();
    assert!(result.is_success());
}

#[test]
fn mark_stale_after_shutdown_preserves_terminal_status() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);
    let agent = Agent::new("agent-retired".to_string(), "Retired Agent".to_string());
    store.register(&agent).unwrap();

    // A late pane-exit observation must not reverse recycle's shutdown.
    store.graceful_shutdown("agent-retired").unwrap();
    store.mark_stale("agent-retired").unwrap();

    assert_eq!(store.get("agent-retired").unwrap().status, AgentStatus::Shutdown);
}

#[test]
fn release_lease_if_owner_epoch_never_releases_replacement_generation() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);
    for (id, name) in [
        ("lease-owner", "owner"),
        ("lease-replacement", "replacement"),
    ] {
        store
            .register(&Agent::new(id.to_string(), name.to_string()))
            .unwrap();
    }

    let ClaimResult::Success(original) = store
        .try_claim("task-generation", "lease-owner", 600, None)
        .unwrap()
    else {
        panic!("original lease must be claimed")
    };
    store
        .release_lease("task-generation", "lease-owner")
        .unwrap();
    let ClaimResult::Success(replacement) = store
        .try_claim("task-generation", "lease-replacement", 600, None)
        .unwrap()
    else {
        panic!("replacement lease must be claimed")
    };

    assert!(!store
        .release_lease_if_owner_epoch(
            "task-generation",
            "lease-owner",
            original.epoch,
            "stale completion handoff",
        )
        .unwrap());
    assert_eq!(
        store.get_lease("task-generation").unwrap().unwrap().agent_id,
        "lease-replacement"
    );
    assert!(store
        .release_lease_if_owner_epoch(
            "task-generation",
            "lease-replacement",
            replacement.epoch,
            "exact completion handoff",
        )
        .unwrap());
    assert!(store.get_lease("task-generation").unwrap().is_none());
}

#[test]
fn test_agent_get_handles_legacy_text_active_tasks() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (temp, store) = create_test_store(&mut env);

    let agent = Agent::new("agent-legacy".to_string(), "Legacy Agent".to_string());
    store.register(&agent).unwrap();

    // Simulate legacy/dirty schema data where active_tasks was stored as TEXT.
    let conn = rusqlite::Connection::open(temp.path().join("cas.db")).unwrap();
    conn.execute(
        "UPDATE agents SET active_tasks = ? WHERE id = ?",
        params!["3", "agent-legacy"],
    )
    .unwrap();

    let loaded = store.get("agent-legacy").unwrap();
    assert_eq!(loaded.active_tasks, 3);
}

#[test]
fn test_lease_history_audit_log() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (temp, store) = create_test_store(&mut env);

    // Register agent
    let agent = Agent::new("agent-history".to_string(), "History Test".to_string());
    store.register(&agent).unwrap();
    let tasks = SqliteTaskStore::open(temp.path()).unwrap();
    tasks.init().unwrap();
    let mut task = cas_types::Task::new("task-history".into(), "Running task".into());
    task.status = cas_types::TaskStatus::InProgress;
    task.assignee = Some("agent-history".into());
    tasks.add(&task).unwrap();

    // Claim task with reason
    store
        .try_claim("task-history", "agent-history", 600, Some("Starting work"))
        .unwrap();

    // Verify claim is logged
    let history = store.get_lease_history("task-history", None).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].event_type, "claimed");
    assert_eq!(history[0].agent_id, "agent-history");
    assert_eq!(history[0].epoch, 1);
    assert!(history[0].details.is_some());

    // Renew the lease
    store
        .renew_lease("task-history", "agent-history", 120)
        .unwrap();

    // Verify renewal is logged
    let history = store.get_lease_history("task-history", None).unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].event_type, "renewed"); // Most recent first
    assert_eq!(history[1].event_type, "claimed");

    // Release the lease
    store
        .release_lease("task-history", "agent-history")
        .unwrap();

    // Verify release is logged
    let history = store.get_lease_history("task-history", None).unwrap();
    assert_eq!(history.len(), 3);
    assert_eq!(history[0].event_type, "released");

    // Test limit parameter
    let history = store.get_lease_history("task-history", Some(2)).unwrap();
    assert_eq!(history.len(), 2);
}

#[test]
fn test_lease_history_revoked() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);

    let agent = Agent::new(
        "agent-revoke-hist".to_string(),
        "Revoke History".to_string(),
    );
    store.register(&agent).unwrap();

    store
        .try_claim("task-revoke-hist", "agent-revoke-hist", 600, None)
        .unwrap();

    // Mark agent as stale (revokes lease)
    store.mark_stale("agent-revoke-hist").unwrap();

    // Verify revoked event is logged
    let history = store.get_lease_history("task-revoke-hist", None).unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].event_type, "revoked");
    assert_eq!(history[0].reason.as_deref(), Some("agent_stale"));
    assert_eq!(
        history[0].details, None,
        "the canonical reason column must not be duplicated in details JSON"
    );
    assert_eq!(history[1].event_type, "claimed");
}

#[test]
fn test_graceful_shutdown_records_reason_only_in_canonical_column() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);
    let agent = Agent::new(
        "agent-graceful-history".to_string(),
        "Graceful History".to_string(),
    );
    store.register(&agent).unwrap();
    store
        .try_claim(
            "task-graceful-history",
            "agent-graceful-history",
            600,
            None,
        )
        .unwrap();

    store.graceful_shutdown("agent-graceful-history").unwrap();

    let history = store
        .get_lease_history("task-graceful-history", Some(1))
        .unwrap();
    assert_eq!(history[0].event_type, "released");
    assert_eq!(history[0].reason.as_deref(), Some("graceful_shutdown"));
    assert_eq!(
        history[0].details, None,
        "the canonical reason column must not be duplicated in details JSON"
    );
}

#[test]
fn test_get_agent_worked_tasks() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);

    let agent = Agent::new("agent-worked".to_string(), "Worked Tasks Test".to_string());
    store.register(&agent).unwrap();

    // Claim multiple tasks
    store
        .try_claim("task-1", "agent-worked", 600, None)
        .unwrap();
    store
        .try_claim("task-2", "agent-worked", 600, None)
        .unwrap();
    store
        .try_claim("task-3", "agent-worked", 600, None)
        .unwrap();

    // Release some (simulating task completion)
    store.release_lease("task-1", "agent-worked").unwrap();
    store.release_lease("task-2", "agent-worked").unwrap();

    // get_agent_worked_tasks with None should return ALL tasks that were ever claimed
    // even if they were released
    let worked_tasks = store.get_agent_worked_tasks("agent-worked", None).unwrap();
    assert_eq!(worked_tasks.len(), 3);
    assert!(worked_tasks.contains(&"task-1".to_string()));
    assert!(worked_tasks.contains(&"task-2".to_string()));
    assert!(worked_tasks.contains(&"task-3".to_string()));

    // list_agent_leases should only return active leases (task-3)
    let active_leases = store.list_agent_leases("agent-worked").unwrap();
    assert_eq!(active_leases.len(), 1);
    assert_eq!(active_leases[0].task_id, "task-3");
}

#[test]
fn test_get_agent_worked_tasks_with_since_filter() {
    use chrono::Utc;

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);

    let agent = Agent::new("agent-filter".to_string(), "Filter Test".to_string());
    store.register(&agent).unwrap();

    // Claim a task
    store
        .try_claim("old-task", "agent-filter", 600, None)
        .unwrap();

    let cutoff = Utc::now() - Duration::days(1);
    store
        .lock_conn()
        .unwrap()
        .execute(
            "UPDATE task_lease_history SET timestamp = ?1 WHERE task_id = ?2",
            params![(cutoff - Duration::days(1)).to_rfc3339(), "old-task"],
        )
        .unwrap();

    // Claim another task after the cutoff
    store
        .try_claim("new-task", "agent-filter", 600, None)
        .unwrap();

    // Without filter: both tasks
    let all_tasks = store.get_agent_worked_tasks("agent-filter", None).unwrap();
    assert_eq!(all_tasks.len(), 2);

    // With filter: only new task
    let filtered_tasks = store
        .get_agent_worked_tasks("agent-filter", Some(cutoff))
        .unwrap();
    assert_eq!(filtered_tasks.len(), 1);
    assert!(filtered_tasks.contains(&"new-task".to_string()));
}

#[test]
fn test_working_epics() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);

    let agent = Agent::new("agent-epic".to_string(), "Epic Test".to_string());
    store.register(&agent).unwrap();

    // Add working epics
    store.add_working_epic("agent-epic", "epic-1").unwrap();
    store.add_working_epic("agent-epic", "epic-2").unwrap();
    store.add_working_epic("agent-epic", "epic-1").unwrap(); // Duplicate should be ignored

    // Get working epics
    let epics = store.get_working_epics("agent-epic").unwrap();
    assert_eq!(epics.len(), 2);
    assert!(epics.contains(&"epic-1".to_string()));
    assert!(epics.contains(&"epic-2".to_string()));

    // Remove one epic
    store.remove_working_epic("agent-epic", "epic-1").unwrap();
    let epics = store.get_working_epics("agent-epic").unwrap();
    assert_eq!(epics.len(), 1);
    assert!(epics.contains(&"epic-2".to_string()));

    // Clear all epics
    store.add_working_epic("agent-epic", "epic-3").unwrap();
    store.clear_working_epics("agent-epic").unwrap();
    let epics = store.get_working_epics("agent-epic").unwrap();
    assert_eq!(epics.len(), 0);
}

#[test]
fn test_orphaned_working_epics() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);

    // Create two agents - one active, one will be marked dead
    let agent_active = Agent::new("agent-active".to_string(), "Active Agent".to_string());
    let agent_dead = Agent::new("agent-dead".to_string(), "Dead Agent".to_string());
    store.register(&agent_active).unwrap();
    store.register(&agent_dead).unwrap();

    // Both agents work on epics
    store
        .add_working_epic("agent-active", "epic-active")
        .unwrap();
    store.add_working_epic("agent-dead", "epic-orphan").unwrap();

    // list_all_working_epics returns both
    let all_epics = store.list_all_working_epics().unwrap();
    assert_eq!(all_epics.len(), 2);

    // While both agents are active, no orphaned epics
    let orphaned = store.list_orphaned_working_epics().unwrap();
    assert_eq!(orphaned.len(), 0);

    // Mark one agent as stale
    store.mark_stale("agent-dead").unwrap();

    // Now the stale agent's epic should be orphaned
    let orphaned = store.list_orphaned_working_epics().unwrap();
    assert_eq!(orphaned.len(), 1);
    assert!(orphaned.contains(&"epic-orphan".to_string()));

    // Active agent's epic should NOT be in orphaned list
    assert!(!orphaned.contains(&"epic-active".to_string()));
}

#[test]
fn test_worker_can_takeover_supervisor_task() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);

    // Create supervisor agent
    let supervisor = Agent::new("supervisor-1".to_string(), "Supervisor".to_string());
    store.register(&supervisor).unwrap();

    // Create worker agent with supervisor as parent
    let mut worker = Agent::new("worker-1".to_string(), "Worker".to_string());
    worker.parent_id = Some("supervisor-1".to_string());
    store.register(&worker).unwrap();

    // Supervisor claims a task
    let result = store
        .try_claim("task-1", "supervisor-1", 600, Some("planning"))
        .unwrap();
    assert!(matches!(result, ClaimResult::Success(_)));

    // Verify supervisor has the lease
    let lease = store.get_lease("task-1").unwrap().unwrap();
    assert_eq!(lease.agent_id, "supervisor-1");

    // Worker should be able to take over the task from their supervisor
    let result = store
        .try_claim("task-1", "worker-1", 600, Some("executing"))
        .unwrap();
    assert!(matches!(result, ClaimResult::Success(_)));

    // Verify worker now has the lease
    let lease = store.get_lease("task-1").unwrap().unwrap();
    assert_eq!(lease.agent_id, "worker-1");
    assert_eq!(lease.epoch, 2); // Epoch incremented

    // Check lease history shows transfer
    let history = store.get_lease_history("task-1", None).unwrap();
    let transfer_event = history.iter().find(|e| e.event_type == "transferred");
    assert!(transfer_event.is_some(), "Should have a transfer event");
    let transfer = transfer_event.unwrap();
    assert_eq!(transfer.agent_id, "supervisor-1");
}

/// GH #2115: a recycled worker's new session reclaims the lease its retired
/// same-name predecessor still holds, without a supervisor force-reset.
#[test]
fn test_recycled_worker_reclaims_dead_predecessor_lease() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);

    let old = Agent::new("old-session".to_string(), "swift-lark-1".to_string());
    let new = Agent::new("new-session".to_string(), "swift-lark-1".to_string());
    let other = Agent::new("other-session".to_string(), "other-worker".to_string());
    for agent in [&old, &new, &other] {
        store.register(agent).unwrap();
    }
    store.try_claim("task-1", "old-session", 1800, None).unwrap();

    // The predecessor is still live, and another worker is never a successor.
    for requester in ["new-session", "other-session"] {
        let result = store.try_claim("task-1", requester, 600, None).unwrap();
        assert!(matches!(result, ClaimResult::AlreadyClaimed { .. }));
    }

    // Recycle retires the predecessor's row without revoking its lease.
    let mut retired = store.get("old-session").unwrap();
    retired.status = AgentStatus::Shutdown;
    store.update(&retired).unwrap();
    let result = store.try_claim("task-1", "other-session", 600, None).unwrap();
    assert!(matches!(result, ClaimResult::AlreadyClaimed { .. }));
    let result = store.try_claim("task-1", "new-session", 600, None).unwrap();
    assert!(matches!(result, ClaimResult::Success(_)));
    assert_eq!(store.get_lease("task-1").unwrap().unwrap().agent_id, "new-session");
}

#[test]
fn test_non_child_cannot_takeover_task() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);

    // Create two independent agents (no parent relationship)
    let agent1 = Agent::new("agent-1".to_string(), "Agent 1".to_string());
    let agent2 = Agent::new("agent-2".to_string(), "Agent 2".to_string());
    store.register(&agent1).unwrap();
    store.register(&agent2).unwrap();

    // Agent 1 claims a task
    let result = store.try_claim("task-1", "agent-1", 600, None).unwrap();
    assert!(matches!(result, ClaimResult::Success(_)));

    // Agent 2 should NOT be able to take over (no parent relationship)
    let result = store.try_claim("task-1", "agent-2", 600, None).unwrap();
    assert!(matches!(result, ClaimResult::AlreadyClaimed { .. }));

    // Verify agent 1 still has the lease
    let lease = store.get_lease("task-1").unwrap().unwrap();
    assert_eq!(lease.agent_id, "agent-1");
}

#[test]
fn test_list_failed_startup_detects_unconfirmed_agents() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (temp, store) = create_test_store(&mut env);

    // Register an agent (startup_confirmed defaults to 0)
    let agent = Agent::new("agent-crashed".to_string(), "Crashed Worker".to_string());
    store.register(&agent).unwrap();

    // Backdate registered_at so the agent appears old enough to be detected
    let conn = rusqlite::Connection::open(temp.path().join("cas.db")).unwrap();
    let old_time = (Utc::now() - Duration::seconds(120)).to_rfc3339();
    conn.execute(
        "UPDATE agents SET registered_at = ?, last_heartbeat = ? WHERE id = ?",
        params![old_time, old_time, "agent-crashed"],
    )
    .unwrap();

    // Should appear as failed startup (registered > 60s ago, never heartbeated)
    let failed = store.list_failed_startup(60).unwrap();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].id, "agent-crashed");
}

#[test]
fn test_list_failed_startup_ignores_confirmed_agents() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (temp, store) = create_test_store(&mut env);

    // Register and heartbeat (confirms startup)
    let agent = Agent::new("agent-alive".to_string(), "Alive Worker".to_string());
    store.register(&agent).unwrap();
    store.heartbeat("agent-alive").unwrap();

    // Backdate registered_at
    let conn = rusqlite::Connection::open(temp.path().join("cas.db")).unwrap();
    let old_time = (Utc::now() - Duration::seconds(120)).to_rfc3339();
    conn.execute(
        "UPDATE agents SET registered_at = ? WHERE id = ?",
        params![old_time, "agent-alive"],
    )
    .unwrap();

    // Should NOT appear as failed startup (heartbeat confirmed startup)
    let failed = store.list_failed_startup(60).unwrap();
    assert!(failed.is_empty());
}

#[test]
fn test_list_failed_startup_ignores_recent_registrations() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);

    // Register an agent just now (no heartbeat yet, but within grace period)
    let agent = Agent::new("agent-new".to_string(), "New Worker".to_string());
    store.register(&agent).unwrap();

    // Should NOT appear (registered less than 60s ago — still within grace period)
    let failed = store.list_failed_startup(60).unwrap();
    assert!(failed.is_empty());
}

#[test]
fn test_heartbeat_sets_startup_confirmed() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (temp, store) = create_test_store(&mut env);

    let agent = Agent::new("agent-confirm".to_string(), "Confirm Test".to_string());
    store.register(&agent).unwrap();

    // Before heartbeat: startup_confirmed = 0
    let conn = rusqlite::Connection::open(temp.path().join("cas.db")).unwrap();
    let confirmed: i64 = conn
        .query_row(
            "SELECT startup_confirmed FROM agents WHERE id = ?",
            params!["agent-confirm"],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(confirmed, 0);

    // After heartbeat: startup_confirmed = 1
    store.heartbeat("agent-confirm").unwrap();
    let confirmed: i64 = conn
        .query_row(
            "SELECT startup_confirmed FROM agents WHERE id = ?",
            params!["agent-confirm"],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(confirmed, 1);
}

#[test]
fn test_re_registration_preserves_startup_confirmed() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (temp, store) = create_test_store(&mut env);

    // Register agent, heartbeat to confirm startup
    let agent = Agent::new(
        "agent-reregister".to_string(),
        "ReRegister Test".to_string(),
    );
    store.register(&agent).unwrap();
    store.heartbeat("agent-reregister").unwrap();

    // Verify startup_confirmed = 1
    let conn = rusqlite::Connection::open(temp.path().join("cas.db")).unwrap();
    let confirmed: i64 = conn
        .query_row(
            "SELECT startup_confirmed FROM agents WHERE id = ?",
            params!["agent-reregister"],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(confirmed, 1);

    // Re-register (simulates SessionStart hook re-firing)
    let agent2 = Agent::new(
        "agent-reregister".to_string(),
        "ReRegister Test v2".to_string(),
    );
    store.register(&agent2).unwrap();

    // startup_confirmed must still be 1 (not reset to 0)
    let confirmed: i64 = conn
        .query_row(
            "SELECT startup_confirmed FROM agents WHERE id = ?",
            params!["agent-reregister"],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        confirmed, 1,
        "Re-registration must not reset startup_confirmed"
    );

    // Backdate registered_at and verify NOT detected as failed startup
    let old_time = (Utc::now() - Duration::seconds(120)).to_rfc3339();
    conn.execute(
        "UPDATE agents SET registered_at = ? WHERE id = ?",
        params![old_time, "agent-reregister"],
    )
    .unwrap();
    let failed = store.list_failed_startup(60).unwrap();
    assert!(
        failed.is_empty(),
        "Confirmed agent must not appear as failed startup after re-registration"
    );
}

#[test]
fn test_re_registration_preserves_role_and_agent_type_authority() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);
    let mut worker = Agent::new("agent-authority".to_string(), "worker".to_string());
    worker.role = AgentRole::Worker;
    worker.agent_type = AgentType::Worker;
    store.register(&worker).unwrap();

    let mut forged = Agent::new("agent-authority".to_string(), "supervisor".to_string());
    forged.role = AgentRole::Supervisor;
    forged.agent_type = AgentType::Primary;
    store.register(&forged).unwrap();

    let persisted = store.get("agent-authority").unwrap();
    assert_eq!(persisted.role, AgentRole::Worker);
    assert_eq!(persisted.agent_type, AgentType::Worker);
    assert_eq!(
        persisted.name, "supervisor",
        "non-authority metadata still refreshes"
    );
}

#[test]
fn test_revive_sets_startup_confirmed() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (temp, store) = create_test_store(&mut env);

    let agent = Agent::new("agent-revive".to_string(), "Revive Test".to_string());
    store.register(&agent).unwrap();

    // Mark stale (startup_confirmed stays 0)
    store.mark_stale("agent-revive").unwrap();

    // Revive — should set startup_confirmed = 1
    store.revive("agent-revive").unwrap();

    let conn = rusqlite::Connection::open(temp.path().join("cas.db")).unwrap();
    let confirmed: i64 = conn
        .query_row(
            "SELECT startup_confirmed FROM agents WHERE id = ?",
            params!["agent-revive"],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        confirmed, 1,
        "Revived agent must have startup_confirmed = 1"
    );

    // Backdate and verify NOT detected as failed startup
    let old_time = (Utc::now() - Duration::seconds(120)).to_rfc3339();
    conn.execute(
        "UPDATE agents SET registered_at = ? WHERE id = ?",
        params![old_time, "agent-revive"],
    )
    .unwrap();
    let failed = store.list_failed_startup(60).unwrap();
    assert!(
        failed.is_empty(),
        "Revived agent must not be detected as failed startup"
    );
}

#[test]
fn test_lease_release_atomically_decrements_active_tasks() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);

    let agent = Agent::new("agent-atomic".to_string(), "Atomic Test".to_string());
    store.register(&agent).unwrap();

    // Claim two tasks
    store
        .try_claim("task-a", "agent-atomic", 600, None)
        .unwrap();
    store
        .try_claim("task-b", "agent-atomic", 600, None)
        .unwrap();

    let agent = store.get("agent-atomic").unwrap();
    assert_eq!(agent.active_tasks, 2);

    // Release one lease — should atomically decrement active_tasks
    store.release_lease("task-a", "agent-atomic").unwrap();

    let agent = store.get("agent-atomic").unwrap();
    assert_eq!(
        agent.active_tasks, 1,
        "active_tasks should decrement atomically on release"
    );

    // Verify lease status changed
    let lease = store.get_lease("task-a").unwrap();
    assert!(lease.is_none(), "Released lease should not be active");

    // Verify release was logged
    let history = store.get_lease_history("task-a", Some(1)).unwrap();
    assert_eq!(history[0].event_type, "released");
}

#[test]
fn test_lease_release_for_task_atomically_decrements_active_tasks() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);

    let agent = Agent::new("agent-fortask".to_string(), "ForTask Test".to_string());
    store.register(&agent).unwrap();

    // Claim a task
    store
        .try_claim("task-close", "agent-fortask", 600, None)
        .unwrap();

    let agent = store.get("agent-fortask").unwrap();
    assert_eq!(agent.active_tasks, 1);

    // Release via release_lease_for_task (used when closing tasks)
    let released = store
        .release_lease_for_task("task-close", "Task closed")
        .unwrap();
    assert!(released, "Should return true when a lease was released");

    let agent = store.get("agent-fortask").unwrap();
    assert_eq!(
        agent.active_tasks, 0,
        "active_tasks should decrement atomically on task-close release"
    );

    // Verify release was logged with a dedicated "Task closed" reason
    let history = store.get_lease_history("task-close", Some(1)).unwrap();
    assert_eq!(history[0].event_type, "released");
    assert_eq!(history[0].reason.as_deref(), Some("Task closed"));
    assert_eq!(history[0].previous_agent_id, None);

    // Release again — should return false (no active lease)
    let released = store
        .release_lease_for_task("task-close", "Task closed")
        .unwrap();
    assert!(!released, "Should return false when no active lease exists");
}

#[test]
fn test_lease_release_for_task_records_awaiting_merge_park_reason() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);

    let agent = Agent::new("agent-park".to_string(), "Park Test".to_string());
    store.register(&agent).unwrap();

    store
        .try_claim("task-park", "agent-park", 600, None)
        .unwrap();

    let released = store
        .release_lease_for_task("task-park", "MERGE REQUIRED: parked awaiting_merge")
        .unwrap();
    assert!(released, "Should return true when a lease was released");

    let history = store.get_lease_history("task-park", Some(1)).unwrap();
    assert_eq!(history[0].event_type, "released");
    assert_eq!(
        history[0].reason.as_deref(),
        Some("MERGE REQUIRED: parked awaiting_merge")
    );
    assert_eq!(history[0].previous_agent_id, None);
}

#[test]
fn test_lease_history_reads_legacy_release_reason_from_previous_agent_id() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);
    {
        let conn = store.lock_conn().unwrap();
        conn.execute(
            "INSERT INTO task_lease_history
             (task_id, agent_id, event_type, epoch, timestamp, details, previous_agent_id, reason)
             VALUES (?, ?, 'released', 1, ?, NULL, ?, NULL)",
            params![
                "task-legacy-release",
                "agent-legacy",
                Utc::now().to_rfc3339(),
                "Task closed"
            ],
        )
        .unwrap();
    }

    let history = store
        .get_lease_history("task-legacy-release", Some(1))
        .unwrap();
    assert_eq!(history[0].reason.as_deref(), Some("Task closed"));
    assert_eq!(
        history[0].previous_agent_id.as_deref(),
        Some("Task closed"),
        "raw legacy field remains available for serialized compatibility"
    );
}

#[test]
fn test_agent_unregister_releases_leases_atomically() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);

    let agent = Agent::new("agent-unreg".to_string(), "Unreg Test".to_string());
    store.register(&agent).unwrap();

    // Claim tasks
    store
        .try_claim("task-u1", "agent-unreg", 600, None)
        .unwrap();
    store
        .try_claim("task-u2", "agent-unreg", 600, None)
        .unwrap();

    // Unregister — should atomically release leases and delete agent
    store.unregister("agent-unreg").unwrap();

    // Agent should be gone
    assert!(store.get("agent-unreg").is_err());

    // Leases should be released (not active)
    let lease1 = store.get_lease("task-u1").unwrap();
    assert!(
        lease1.is_none(),
        "Lease should be released after unregister"
    );
    let lease2 = store.get_lease("task-u2").unwrap();
    assert!(
        lease2.is_none(),
        "Lease should be released after unregister"
    );
}


#[test]
fn cas_8063_unregister_retains_minimal_peer_identity_once() {
    use crate::EventStore;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (temp, agents) = create_test_store(&mut env);
    let events = crate::event_store::SqliteEventStore::open(temp.path()).unwrap();
    events.init().unwrap();
    let mut agent = Agent::new("old-supervisor".into(), "peer-name".into());
    agent.role = AgentRole::Supervisor;
    agent.machine_id = Some("stable-machine".into());
    agent.factory_session = Some("old-factory".into());
    agent
        .metadata
        .insert("private-value".into(), "not-retirement-data".into());
    agents.register(&agent).unwrap();
    agents.unregister(&agent.id).unwrap();
    agents.unregister(&agent.id).unwrap();
    let retired = events
        .list_by_type(cas_types::EventType::AgentShutdown, 10)
        .unwrap();
    assert_eq!(retired.len(), 1);
    assert_eq!(retired[0].entity_id, agent.id);
    let metadata = retired[0]
        .metadata
        .as_ref()
        .expect("retirement survives row deletion");
    assert_eq!(metadata["retired_agent"]["role"], "supervisor");
    assert_eq!(metadata["retired_agent"]["machine_id"], "stable-machine");
    assert_eq!(metadata["retired_agent"]["factory_session"], "old-factory");
    assert_eq!(metadata["end_reason"], "unknown", "missing evidence must retain an explicit unknown end reason");
    assert!(metadata["retired_agent"].get("metadata").is_none());
    assert!(!metadata.to_string().contains("private-value"));
    let reopened = SqliteAgentStore::open(temp.path()).unwrap();
    reopened.init().unwrap();
    for (id, role, machine) in [
        ("worker", AgentRole::Worker, Some("stable-machine")),
        ("other-host", AgentRole::Supervisor, Some("other-machine")),
        ("unknown-host", AgentRole::Supervisor, None),
    ] {
        let mut ineligible = Agent::new(id.into(), id.into());
        ineligible.role = role;
        ineligible.machine_id = machine.map(str::to_string);
        reopened.register(&ineligible).unwrap();
        assert!(reopened.claim_supervisor_handoffs(&ineligible).unwrap().is_empty(), "{id}");
    }
    let mut successor = Agent::new(agent.id.clone(), "new-supervisor".into());
    successor.role = AgentRole::Supervisor;
    successor.machine_id = agent.machine_id.clone();
    reopened.register(&successor).unwrap();
    let claimed = reopened.claim_supervisor_handoffs(&successor).unwrap();
    assert_eq!(claimed.len(), 1, "retirement survives store reopen");
    let mut rival = Agent::new("rival".into(), "rival-supervisor".into());
    rival.role = AgentRole::Supervisor;
    rival.machine_id = agent.machine_id.clone();
    reopened.register(&rival).unwrap();
    assert!(reopened.claim_supervisor_handoffs(&rival).unwrap().is_empty(), "one successor wins");
    assert_eq!(reopened.claim_supervisor_handoffs(&successor).unwrap().len(), 1, "failed publication retries");
    reopened.mark_supervisor_handoff_queued(&claimed[0].id, &successor).unwrap();
    assert!(reopened.claim_supervisor_handoffs(&successor).unwrap().is_empty(), "durable queue publication is once-only");

}

#[test]
fn cas_4ac8_round3_registration_time_changes_only_for_real_start_after_shutdown() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);
    let mut original = Agent::new("retained-row".into(), "worker".into());
    original.cc_session_id = Some("same-session".into());
    store.register(&original).unwrap();
    let mut fresh = original.clone();
    fresh.registered_at += Duration::seconds(1);
    store.register(&fresh).unwrap();
    assert_eq!(store.get(&original.id).unwrap().registered_at, original.registered_at);
    store.graceful_shutdown(&original.id).unwrap();
    let mut automatic = fresh.clone();
    automatic.cc_session_id = None;
    store.register(&automatic).unwrap();
    assert_eq!(store.get(&original.id).unwrap().registered_at, original.registered_at);
    store.graceful_shutdown(&original.id).unwrap();
    store.register(&fresh).unwrap();
    assert_eq!(store.get(&original.id).unwrap().registered_at, fresh.registered_at);
}

#[test]
fn cas_4ac8_round4_explicit_update_advances_incarnation_but_stale_update_cannot_rewind() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);
    let mut old = Agent::new("active-resume-epoch".into(), "worker".into());
    old.cc_session_id = Some("same".into());
    store.register(&old).unwrap();
    let mut resumed = old.clone();
    resumed.registered_at += Duration::seconds(1);
    store.update(&resumed).unwrap();
    assert_eq!(store.get(&old.id).unwrap().registered_at, resumed.registered_at);
    // An unrelated metadata write can race a SessionStart; it must keep the
    // newer durable epoch while still saving the requested metadata.
    old.metadata.insert("control".into(), "retained".into());
    store.update(&old).unwrap();
    let current = store.get(&old.id).unwrap();
    assert_eq!(current.registered_at, resumed.registered_at);
    assert_eq!(current.metadata.get("control"), old.metadata.get("control"));
}

/// cas-1bc7: the heartbeat and its lease renewals are one transaction
/// (cas-85d9's contract), so they take the write lock once. A failure in the
/// last renewal leaves the heartbeat itself unwritten.
#[test]
fn cas_1bc7_heartbeat_and_lease_renewals_commit_atomically() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (temp, store) = create_test_store(&mut env);
    let mut agent = Agent::new("agent-1bc7".to_string(), "Heartbeat".to_string());
    agent.last_heartbeat = Utc::now() - Duration::days(1);
    store.register(&agent).unwrap();
    let before = store.get("agent-1bc7").unwrap().last_heartbeat;

    // An active worktree lease whose renewal fails.
    let raw = rusqlite::Connection::open(temp.path().join("cas.db")).unwrap();
    raw.execute_batch(
        "PRAGMA foreign_keys = OFF;
         INSERT INTO worktree_leases
             (worktree_id, agent_id, status, acquired_at, expires_at, renewed_at, renewal_count)
         VALUES ('wt-1bc7', 'agent-1bc7', 'active', '2026-01-01T00:00:00Z',
                 '2026-01-01T00:10:00Z', '2026-01-01T00:00:00Z', 0);
         CREATE TRIGGER cas_1bc7_fail_renewal BEFORE UPDATE ON worktree_leases
         BEGIN SELECT RAISE(ABORT, 'cas-1bc7 renewal probe'); END;",
    )
    .unwrap();

    let error = store.heartbeat("agent-1bc7").expect_err("the renewal fails");
    assert!(error.to_string().contains("cas-1bc7 renewal probe"), "{error}");
    assert_eq!(
        store.get("agent-1bc7").unwrap().last_heartbeat,
        before,
        "a failed renewal rolls the heartbeat back with it"
    );

    raw.execute_batch("DROP TRIGGER cas_1bc7_fail_renewal").unwrap();
    store.heartbeat("agent-1bc7").unwrap();
    assert_ne!(store.get("agent-1bc7").unwrap().last_heartbeat, before);
    let renewals: i64 = raw
        .query_row(
            "SELECT renewal_count FROM worktree_leases WHERE worktree_id = 'wt-1bc7'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(renewals, 1);
}

/// cas-ea31 (N1): a worker name must not extend another registered worker
/// name with `-` and any suffix. `ab` would otherwise own `factory/ab-cd-12`'s
/// branches by syntax, in Rust and in the Git hooks alike.
#[test]
fn factory_names_cannot_share_a_branch_namespace_cas_ea31() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, store) = create_test_store(&mut env);
    let worker = |id: &str, name: &str| Agent::new_with_role(id.into(), name.into(), AgentRole::Worker);
    store.register(&worker("ab-id", "ab")).unwrap();
    let overlap = store.register(&worker("abcd-id", "ab-cd-12")).expect_err("ab-cd-12 shares ab's namespace");
    assert!(overlap.to_string().contains("WORKER_NAME_OVERLAPS"), "{overlap}");
    store.register(&worker("ab-id", "ab")).expect("re-registering the same name");
    let owner = store.register(&worker("abowner-id", "ab-owner")).expect_err("ab and ab-owner would both own factory/ab-owner-cas-1234");
    assert!(owner.to_string().contains("WORKER_NAME_OVERLAPS"), "{owner}");
    store.register(&worker("ep2-id", "eager-panda-2")).unwrap();
    store.register(&worker("ep27-id", "eager-panda-27")).expect("no '-' boundary, so no shared branch");
    let supervisor = Agent::new_with_role("absup-id".into(), "ab-supervisor".into(), AgentRole::Supervisor);
    store.register(&supervisor).expect("a supervisor owns no factory branches, so it cannot collide");
    let mut renamed = worker("other-id", "other");
    store.register(&renamed).unwrap();
    renamed.name = "ab-cd-12".into();
    let rename = store.update(&renamed).expect_err("a rename gets the same check");
    assert!(rename.to_string().contains("WORKER_NAME_OVERLAPS"), "{rename}");
    assert!(store.get("abcd-id").is_err());
}

/// cas-8069: open operator asks carry across multi-hop supervisor restarts with
/// original identity and time, close on an ordinary successor reply without
/// explicit `reply_to` (while unrelated replies, receipts, questions, and
/// non-final readbacks leave them open), and retain the newest `(id, time)`
/// when an older unread row is retargeted into a successor session.
#[test]
fn cas_8069_open_operator_asks_carry_across_restarts_with_answer_and_retarget_chronology() {
    use crate::prompt_queue_store::{
        OperatorStamp, OperatorTurn, OperatorTurnMetadata, PromptQueueStore, QueueOrigin,
        SqlitePromptQueueStore,
    };

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (temp, store) = create_test_store(&mut env);
    let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
    queue.init().unwrap();

    let machine = "machine-cas-8069";
    let base = Utc::now() - Duration::minutes(30);
    let stamp = OperatorStamp {
        operator: "Fixture".into(),
        device_id: "phone-1".into(),
        device_label: "Phone".into(),
        scopes: vec!["message:send".into()],
        verified: true,
    };
    let make_sup = |machine: &str, id: &str, name: &str, session: &str, reg_at| {
        let mut sup = Agent::new_with_role(id.into(), name.into(), AgentRole::Supervisor);
        sup.machine_id = Some(machine.into());
        sup.factory_session = Some(session.into());
        sup.registered_at = reg_at;
        sup
    };

    // --- Scenario 1: multi-hop inheritance, negative controls, ordinary reply ---
    let s1 = make_sup(machine, "sup-1", "s1-sup", "factory-1", base);
    store.register(&s1).unwrap();

    let t1 = base + Duration::seconds(10);
    let t2 = base + Duration::seconds(20);
    let a1 = queue
        .record_terminal_transcript_turn(
            "factory-1",
            "pane-1",
            "turn-1",
            "For the finance meeting:\nExport the refund list.",
            t1,
        )
        .unwrap();
    let a2 = queue
        .record_terminal_transcript_turn(
            "factory-1",
            "pane-1",
            "turn-2",
            "For the finance meeting:\nMatch the outstanding orders.",
            t2,
        )
        .unwrap();
    let a3 = queue
        .enqueue_operator_message(
            "commander:Fixture@Phone",
            "s1-sup",
            "Verify billing webhook retries.",
            Some("factory-1"),
            None,
            None,
            false,
            None,
            &stamp,
        )
        .unwrap()
        .id();
    queue.mark_transport_delivered(a3).unwrap();
    let unverified = queue
        .enqueue_operator_message(
            "commander:Fixture@Phone",
            "s1-sup",
            "Spoofed unverified instruction.",
            Some("factory-1"),
            None,
            None,
            false,
            None,
            &OperatorStamp {
                verified: false,
                ..stamp.clone()
            },
        )
        .unwrap()
        .id();
    queue.mark_transport_delivered(unverified).unwrap();

    store.graceful_shutdown(&s1.id).unwrap();
    let s1_end = store.last_supervisor_end(&s1.id).unwrap().unwrap().1;
    let s1_ids: Vec<(i64, &str)> = s1_end
        .operator_asks
        .iter()
        .map(|a| (a["id"].as_i64().unwrap(), a["status"].as_str().unwrap()))
        .collect();
    assert_eq!(
        s1_ids,
        vec![(a1, "unanswered"), (a2, "unanswered"), (a3, "uncertain")],
        "S1 carries verified asks oldest-first and excludes unverified rows"
    );

    let s2 = make_sup(machine, "sup-2", "s2-sup", "factory-2", base + Duration::minutes(1));
    store.register(&s2).unwrap();
    let claimed_1 = store.claim_supervisor_handoffs(&s2).unwrap();
    assert_eq!(claimed_1.len(), 1);
    store
        .mark_supervisor_handoff_queued(&claimed_1[0].id, &s2)
        .unwrap();

    let inherited_before = store.inherited_asks_for_supervisor(&s2).unwrap();
    assert_eq!(
        inherited_before.iter().map(|a| (a.id, a.answered)).collect::<Vec<_>>(),
        vec![(a1, false), (a2, false), (a3, false)]
    );

    // Negative controls: unrelated reply, non-final progress readback, question,
    // and receipt must all keep inherited asks open.
    let record_reply = |session: &str, kind: &str, payload: serde_json::Value, ack: Option<i64>| {
        queue
            .record_operator_turn(&OperatorTurn {
                source: "supervisor",
                target: "operator",
                prompt: &payload.to_string(),
                factory_session: Some(session),
                metadata: OperatorTurnMetadata {
                    summary: payload["summary"].as_str(),
                    origin: Some(&QueueOrigin::Daemon),
                    kind: Some(kind),
                    acknowledge_prompt_id: ack,
                    ..Default::default()
                },
            })
            .unwrap();
    };
    record_reply(
        "factory-2",
        "status",
        serde_json::json!({
            "schema_version": 2,
            "kind": "status",
            "device_id": "*",
            "summary": "Unrelated update",
            "message": "Merged worker branch for cas-9999 and ran unit checks."
        }),
        None,
    );
    record_reply(
        "factory-2",
        "status",
        serde_json::json!({
            "schema_version": 2,
            "kind": "status",
            "device_id": "*",
            "summary": "Progress readback",
            "message": "1. Export the refund list. Still in progress.\n2. Match the outstanding orders — pending review."
        }),
        None,
    );
    record_reply(
        "factory-2",
        "status",
        serde_json::json!({
            "schema_version": 2,
            "kind": "status",
            "device_id": "*",
            "summary": "Clarifying question",
            "message": "Should I still export the refund list?"
        }),
        None,
    );
    // Two-sentence, clarifying-question, and two-line non-final readbacks must
    // not split off a standalone ask echo and close the ask (FC-2).
    for (summary, message) in [
        ("Two-sentence progress", "Export the refund list. It is still in progress."),
        ("Two-sentence not started", "Export the refund list. I haven't started it yet."),
        ("Two-sentence blocked", "Export the refund list. This is blocked on Stripe."),
        ("Two-sentence question", "Export the refund list. Did you want CSV or JSON?"),
        (
            "Embedded question + unrelated",
            "Export the refund list. Did you want CSV or JSON?\nMerged worker branch for cas-9999.",
        ),
        (
            "Two-line progress",
            "Export the refund list:\nStill in progress — waiting on Stripe.",
        ),
    ] {
        record_reply(
            "factory-2",
            "status",
            serde_json::json!({
                "schema_version": 2,
                "kind": "status",
                "device_id": "*",
                "summary": summary,
                "message": message,
            }),
            None,
        );
    }
    record_reply(
        "factory-2",
        "receipt",
        serde_json::json!({
            "schema_version": 2,
            "kind": "receipt",
            "reply_to": a3,
            "reply_to_session": "factory-1",
            "device_id": "phone-1",
            "summary": "Received",
            "message": "Got it, checking billing webhook retries."
        }),
        Some(a3),
    );
    assert!(
        store
            .inherited_asks_for_supervisor(&s2)
            .unwrap()
            .iter()
            .all(|ask| !ask.answered),
        "negative controls must leave every inherited ask open"
    );
    assert!(
        !queue.supervisor_answered("factory-1", a3).unwrap(),
        "a receipt must not mark a cross-session ask answered"
    );

    // Positive: ordinary reply without explicit `reply_to` closes ONLY sibling A1,
    // and explicit cross-session answer closes A3.
    record_reply(
        "factory-2",
        "status",
        serde_json::json!({
            "schema_version": 2,
            "kind": "status",
            "device_id": "*",
            "summary": "Refund list exported",
            "message": "Exported the refund list to refunds.csv for the finance meeting."
        }),
        None,
    );
    record_reply(
        "factory-2",
        "answer",
        serde_json::json!({
            "schema_version": 2,
            "kind": "answer",
            "reply_to": a3,
            "reply_to_session": "factory-1",
            "device_id": "phone-1",
            "summary": "Webhook retries verified",
            "message": "Billing webhook retries succeeded on staging."
        }),
        Some(a3),
    );
    assert!(queue.supervisor_answered("factory-1", a3).unwrap());
    assert!(!queue.supervisor_answered("factory-other", a3).unwrap());

    store.graceful_shutdown(&s2.id).unwrap();
    let s2_end = store.last_supervisor_end(&s2.id).unwrap().unwrap().1;
    let s2_asks: Vec<(i64, &str, &str)> = s2_end
        .operator_asks
        .iter()
        .map(|a| {
            (
                a["id"].as_i64().unwrap(),
                a["status"].as_str().unwrap(),
                a["at"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(s2_asks.len(), 3, "{s2_asks:?}");
    assert_eq!((s2_asks[0].0, s2_asks[0].1), (a1, "answered"));
    assert_eq!(s2_asks[0].2, t1.to_rfc3339());
    assert_eq!((s2_asks[1].0, s2_asks[1].1), (a2, "unanswered"));
    assert_eq!(s2_asks[1].2, t2.to_rfc3339());
    assert_eq!((s2_asks[2].0, s2_asks[2].1), (a3, "answered"));

    // Hop 3: answered asks drop out; still-open sibling A2 keeps original id and time.
    let s3 = make_sup(machine, "sup-3", "s3-sup", "factory-3", base + Duration::minutes(2));
    store.register(&s3).unwrap();
    let claimed_2 = store.claim_supervisor_handoffs(&s3).unwrap();
    assert_eq!(claimed_2.len(), 1);
    store
        .mark_supervisor_handoff_queued(&claimed_2[0].id, &s3)
        .unwrap();
    store.graceful_shutdown(&s3.id).unwrap();
    let s3_end = store.last_supervisor_end(&s3.id).unwrap().unwrap().1;
    assert_eq!(s3_end.operator_asks.len(), 1, "{:?}", s3_end.operator_asks);
    assert_eq!(s3_end.operator_asks[0]["id"], a2);
    assert_eq!(s3_end.operator_asks[0]["status"], "unanswered");
    assert_eq!(s3_end.operator_asks[0]["at"], t2.to_rfc3339());

    // --- Scenario 2: older retargeted Commander row never overwrites a newer request ---
    let ret_machine = "machine-cas-8069-retarget";
    let r1 = make_sup(ret_machine, "ret-sup-1", "r1-sup", "ret-1", base + Duration::minutes(3));
    store.register(&r1).unwrap();
    let old_cmd = queue
        .enqueue_operator_message(
            "commander:Fixture@Phone",
            "r1-sup",
            "Rotate the staging deploy key.",
            Some("ret-1"),
            None,
            None,
            false,
            None,
            &stamp,
        )
        .unwrap()
        .id();
    let old_at = (base + Duration::minutes(3) + Duration::seconds(5)).to_rfc3339();
    {
        let conn = store.lock_conn().unwrap();
        conn.execute(
            "UPDATE prompt_queue SET created_at = ?1 WHERE id = ?2",
            params![old_at, old_cmd],
        )
        .unwrap();
    }
    store.graceful_shutdown(&r1.id).unwrap();

    let r2 = make_sup(ret_machine, "ret-sup-2", "r2-sup", "ret-2", base + Duration::minutes(4));
    store.register(&r2).unwrap();
    let claimed_r = store.claim_supervisor_handoffs(&r2).unwrap();
    assert_eq!(claimed_r.len(), 1);
    store
        .mark_supervisor_handoff_queued(&claimed_r[0].id, &r2)
        .unwrap();
    let moved = queue
        .retarget_operator_rows_to_successor("r1-sup", Some("ret-1"), "r2-sup", Some("ret-2"))
        .unwrap();
    assert_eq!(moved, vec![old_cmd]);

    let new_cmd = queue
        .enqueue_operator_message(
            "commander:Fixture@Phone",
            "r2-sup",
            "Rotate the staging deploy key.",
            Some("ret-2"),
            None,
            None,
            false,
            None,
            &stamp,
        )
        .unwrap()
        .id();
    let new_at = (base + Duration::minutes(4) + Duration::seconds(15)).to_rfc3339();
    {
        let conn = store.lock_conn().unwrap();
        conn.execute(
            "UPDATE prompt_queue SET created_at = ?1 WHERE id = ?2",
            params![new_at, new_cmd],
        )
        .unwrap();
    }
    record_reply(
        "ret-2",
        "answer",
        serde_json::json!({
            "schema_version": 2,
            "kind": "answer",
            "reply_to": new_cmd,
            "device_id": "phone-1",
            "summary": "Key rotated",
            "message": "Rotated the staging deploy key."
        }),
        Some(new_cmd),
    );
    store.graceful_shutdown(&r2.id).unwrap();
    let r2_end = store.last_supervisor_end(&r2.id).unwrap().unwrap().1;
    let rotate_r2: Vec<_> = r2_end
        .operator_asks
        .iter()
        .filter(|a| a["ask"] == "Rotate the staging deploy key.")
        .collect();
    assert_eq!(rotate_r2.len(), 1, "{rotate_r2:?}");
    assert_eq!(rotate_r2[0]["id"], new_cmd);
    assert_eq!(rotate_r2[0]["at"], new_at);
    assert_eq!(rotate_r2[0]["status"], "answered");

    // Same-session hop (R2 -> R2b in ret-2) with the older unread duplicate
    // still pending/retargetable, followed by different sessions (R3 in ret-3,
    // R4 in ret-4): the answered tombstone must survive the same-session cutoff,
    // never resurface in open or pending, and still allow a genuinely newer
    // repeat (ver-8db2a6ffe155 / FC-3A).
    let r2b = make_sup(
        ret_machine,
        "ret-sup-2b",
        "r2-sup",
        "ret-2",
        base + Duration::minutes(4) + Duration::seconds(30),
    );
    store.register(&r2b).unwrap();
    let claimed_r2b = store.claim_supervisor_handoffs(&r2b).unwrap();
    assert_eq!(claimed_r2b.len(), 1);
    store
        .mark_supervisor_handoff_queued(&claimed_r2b[0].id, &r2b)
        .unwrap();
    assert!(
        !r2_end.pending.iter().any(|p| p["id"] == old_cmd),
        "superseded older unread duplicate must not leak into R2 pending: {:?}",
        r2_end.pending
    );
    assert!(
        store.inherited_asks_for_supervisor(&r2b).unwrap().is_empty(),
        "answered tombstone must not reopen superseded duplicate on same-session hop"
    );
    store.graceful_shutdown(&r2b.id).unwrap();
    let r2b_end = store.last_supervisor_end(&r2b.id).unwrap().unwrap().1;
    assert!(
        !r2b_end.directions.iter().any(|d| d["id"] == old_cmd),
        "cutoff pending Commander row must stay excluded from same-session directions: {:?}",
        r2b_end.directions
    );
    assert!(
        !r2b_end.pending.iter().any(|p| p["id"] == old_cmd),
        "cutoff pending Commander row must stay excluded from same-session pending: {:?}",
        r2b_end.pending
    );
    assert_eq!(r2b_end.operator_asks.len(), 1, "{:?}", r2b_end.operator_asks);
    assert_eq!(r2b_end.operator_asks[0]["id"], new_cmd);
    assert_eq!(r2b_end.operator_asks[0]["at"], new_at);
    assert_eq!(r2b_end.operator_asks[0]["status"], "answered");
    assert!(!r2b_end.operator_asks[0]["answered_at"].is_null());

    // Different-session hop (R2b in ret-2 -> R3 in ret-3): old_cmd still moves
    // via retarget, yet the surviving tombstone keeps it out of open and pending.
    let r3 = make_sup(ret_machine, "ret-sup-3", "r3-sup", "ret-3", base + Duration::minutes(5));
    store.register(&r3).unwrap();
    let claimed_r2 = store.claim_supervisor_handoffs(&r3).unwrap();
    assert_eq!(claimed_r2.len(), 1);
    store
        .mark_supervisor_handoff_queued(&claimed_r2[0].id, &r3)
        .unwrap();
    assert_eq!(
        queue
            .retarget_operator_rows_to_successor("r2-sup", Some("ret-2"), "r3-sup", Some("ret-3"))
            .unwrap(),
        vec![old_cmd]
    );
    assert!(
        store.inherited_asks_for_supervisor(&r3).unwrap().is_empty(),
        "answered tombstone must not reopen superseded duplicate after same-session -> cross-session retarget"
    );
    store.graceful_shutdown(&r3.id).unwrap();
    let r3_end = store.last_supervisor_end(&r3.id).unwrap().unwrap().1;
    assert!(
        !r3_end.pending.iter().any(|p| p["id"] == old_cmd),
        "superseded older unread duplicate must not leak into R3 pending: {:?}",
        r3_end.pending
    );
    assert!(
        !r3_end
            .operator_asks
            .iter()
            .any(|a| a["ask"] == "Rotate the staging deploy key." && a["answered_at"].is_null()),
        "stale retargeted row must not reopen a newer answered request in R3: {:?}",
        r3_end.operator_asks
    );
    assert_eq!(r3_end.operator_asks[0]["id"], new_cmd);
    assert_eq!(r3_end.operator_asks[0]["at"], new_at);
    assert_eq!(r3_end.operator_asks[0]["status"], "answered");

    // Next cross-session hop (R4 in ret-4): old_cmd still suppressed, while a
    // genuinely newer repeat (newer_cmd > new_cmd) remains eligible and open.
    let r4 = make_sup(ret_machine, "ret-sup-4", "r4-sup", "ret-4", base + Duration::minutes(6));
    store.register(&r4).unwrap();
    let claimed_r3 = store.claim_supervisor_handoffs(&r4).unwrap();
    assert_eq!(claimed_r3.len(), 1);
    store
        .mark_supervisor_handoff_queued(&claimed_r3[0].id, &r4)
        .unwrap();
    assert_eq!(
        queue
            .retarget_operator_rows_to_successor("r3-sup", Some("ret-3"), "r4-sup", Some("ret-4"))
            .unwrap(),
        vec![old_cmd]
    );
    assert!(
        store.inherited_asks_for_supervisor(&r4).unwrap().is_empty(),
        "stale retargeted row must remain suppressed on hop 4 before any newer repeat"
    );
    let newer_cmd = queue
        .enqueue_operator_message(
            "commander:Fixture@Phone",
            "r4-sup",
            "Rotate the staging deploy key.",
            Some("ret-4"),
            None,
            None,
            false,
            None,
            &stamp,
        )
        .unwrap()
        .id();
    let newer_at = (base + Duration::minutes(6) + Duration::seconds(15)).to_rfc3339();
    {
        let conn = store.lock_conn().unwrap();
        conn.execute(
            "UPDATE prompt_queue SET created_at = ?1 WHERE id = ?2",
            params![newer_at, newer_cmd],
        )
        .unwrap();
    }
    store.graceful_shutdown(&r4.id).unwrap();
    let r4_end = store.last_supervisor_end(&r4.id).unwrap().unwrap().1;
    assert!(
        !r4_end.pending.iter().any(|p| p["id"] == old_cmd),
        "superseded older unread duplicate must stay out of R4 pending: {:?}",
        r4_end.pending
    );
    assert!(
        r4_end.pending.iter().any(|p| p["id"] == newer_cmd),
        "genuinely newer repeat must remain eligible in R4 pending: {:?}",
        r4_end.pending
    );
    let rotate_r4: Vec<_> = r4_end
        .operator_asks
        .iter()
        .filter(|a| a["ask"] == "Rotate the staging deploy key.")
        .collect();
    assert_eq!(rotate_r4.len(), 1, "{rotate_r4:?}");
    assert_eq!(rotate_r4[0]["id"], newer_cmd);
    assert_eq!(rotate_r4[0]["at"], newer_at);
    assert_eq!(rotate_r4[0]["status"], "unanswered");
    assert!(rotate_r4[0]["answered_at"].is_null());

    // --- Scenario 3: ordinary unbound reply closes repeated retargeted ask (FC-3B) ---
    let rep_machine = "machine-cas-8069-repeat-unbound";
    let u1 = make_sup(rep_machine, "u-sup-1", "u1-sup", "u-1", base + Duration::minutes(7));
    store.register(&u1).unwrap();
    let u_old = queue
        .enqueue_operator_message(
            "commander:Fixture@Phone",
            "u1-sup",
            "Audit the webhook retries.",
            Some("u-1"),
            None,
            None,
            false,
            None,
            &stamp,
        )
        .unwrap()
        .id();
    let u_old_at = (base + Duration::minutes(7) + Duration::seconds(5)).to_rfc3339();
    {
        let conn = store.lock_conn().unwrap();
        conn.execute(
            "UPDATE prompt_queue SET created_at = ?1 WHERE id = ?2",
            params![u_old_at, u_old],
        )
        .unwrap();
    }
    store.graceful_shutdown(&u1.id).unwrap();
    let u2 = make_sup(rep_machine, "u-sup-2", "u2-sup", "u-2", base + Duration::minutes(8));
    store.register(&u2).unwrap();
    let claimed_u = store.claim_supervisor_handoffs(&u2).unwrap();
    assert_eq!(claimed_u.len(), 1);
    store
        .mark_supervisor_handoff_queued(&claimed_u[0].id, &u2)
        .unwrap();
    assert_eq!(
        queue
            .retarget_operator_rows_to_successor("u1-sup", Some("u-1"), "u2-sup", Some("u-2"))
            .unwrap(),
        vec![u_old]
    );
    let u_new = queue
        .enqueue_operator_message(
            "commander:Fixture@Phone",
            "u2-sup",
            "Audit the webhook retries.",
            Some("u-2"),
            None,
            None,
            false,
            None,
            &stamp,
        )
        .unwrap()
        .id();
    let u_new_at = (base + Duration::minutes(8) + Duration::seconds(15)).to_rfc3339();
    {
        let conn = store.lock_conn().unwrap();
        conn.execute(
            "UPDATE prompt_queue SET created_at = ?1 WHERE id = ?2",
            params![u_new_at, u_new],
        )
        .unwrap();
    }
    // Unified ask resolution selects newest eligible request (u_new) while
    // retaining u_old in related_ids and preserving Commander authorization.
    let u2_inherited = store.inherited_asks_for_supervisor(&u2).unwrap();
    assert_eq!(u2_inherited.len(), 1, "{u2_inherited:?}");
    assert_eq!(u2_inherited[0].id, u_new);
    assert_eq!(u2_inherited[0].related_ids, vec![u_old]);
    assert!(u2_inherited[0].authorizes_commander(u_old));
    assert!(u2_inherited[0].authorizes_commander(u_new));
    assert!(!u2_inherited[0].authorizes_terminal(u_old));
    record_reply(
        "u-2",
        "status",
        serde_json::json!({
            "schema_version": 2,
            "kind": "status",
            "device_id": "*",
            "summary": "Webhook audit done",
            "message": "Audited the webhook retries — all green."
        }),
        None,
    );
    store.graceful_shutdown(&u2.id).unwrap();
    let u2_end = store.last_supervisor_end(&u2.id).unwrap().unwrap().1;
    assert_eq!(u2_end.operator_asks.len(), 1, "{:?}", u2_end.operator_asks);
    assert_eq!(u2_end.operator_asks[0]["id"], u_new);
    assert_eq!(u2_end.operator_asks[0]["at"], u_new_at);
    assert_eq!(u2_end.operator_asks[0]["status"], "answered");
    assert!(
        !u2_end
            .pending
            .iter()
            .any(|p| p["id"] == u_old || p["id"] == u_new),
        "answered duplicates stay out of pending: {:?}",
        u2_end.pending
    );
    // Sibling: same-ID & same-key unacked pending rows answered by an unbound
    // reply survive a same-session hop (u2b in u-2) followed by a different
    // session (u3 in u-3) without resurrecting when both rows retarget.
    let u2b = make_sup(
        rep_machine,
        "u-sup-2b",
        "u2-sup",
        "u-2",
        base + Duration::minutes(8) + Duration::seconds(30),
    );
    store.register(&u2b).unwrap();
    let claimed_u2b = store.claim_supervisor_handoffs(&u2b).unwrap();
    assert_eq!(claimed_u2b.len(), 1);
    store
        .mark_supervisor_handoff_queued(&claimed_u2b[0].id, &u2b)
        .unwrap();
    assert!(store.inherited_asks_for_supervisor(&u2b).unwrap().is_empty());
    store.graceful_shutdown(&u2b.id).unwrap();
    let u2b_end = store.last_supervisor_end(&u2b.id).unwrap().unwrap().1;
    assert!(
        !u2b_end
            .directions
            .iter()
            .any(|d| d["id"] == u_old || d["id"] == u_new),
        "cutoff pending rows stay out of same-session directions: {:?}",
        u2b_end.directions
    );
    assert_eq!(u2b_end.operator_asks.len(), 1, "{:?}", u2b_end.operator_asks);
    assert_eq!(u2b_end.operator_asks[0]["id"], u_new);
    assert_eq!(u2b_end.operator_asks[0]["status"], "answered");
    let u3 = make_sup(
        rep_machine,
        "u-sup-3",
        "u3-sup",
        "u-3",
        base + Duration::minutes(8) + Duration::seconds(45),
    );
    store.register(&u3).unwrap();
    let claimed_u3 = store.claim_supervisor_handoffs(&u3).unwrap();
    assert_eq!(claimed_u3.len(), 1);
    store
        .mark_supervisor_handoff_queued(&claimed_u3[0].id, &u3)
        .unwrap();
    assert_eq!(
        queue
            .retarget_operator_rows_to_successor("u2-sup", Some("u-2"), "u3-sup", Some("u-3"))
            .unwrap(),
        vec![u_old, u_new]
    );
    assert!(store.inherited_asks_for_supervisor(&u3).unwrap().is_empty());
    store.graceful_shutdown(&u3.id).unwrap();
    let u3_end = store.last_supervisor_end(&u3.id).unwrap().unwrap().1;
    assert!(
        !u3_end
            .pending
            .iter()
            .any(|p| p["id"] == u_old || p["id"] == u_new),
        "unbound-answered unacked rows must not resurface in pending after same->diff hop: {:?}",
        u3_end.pending
    );
    assert!(
        !u3_end
            .operator_asks
            .iter()
            .any(|a| a["answered_at"].is_null()),
        "unbound-answered unacked rows must not resurrect as open after same->diff hop: {:?}",
        u3_end.operator_asks
    );

    // --- Scenario 4: same-session (F1 == F1) unbound-answered terminal ask never resurrects (FC-3A sibling) ---
    let same_machine = "machine-cas-8069-same-session";
    let f1 = make_sup(same_machine, "f-sup-1", "f-sup", "same-f1", base + Duration::minutes(9));
    store.register(&f1).unwrap();
    let f_term = queue
        .record_terminal_transcript_turn(
            "same-f1",
            "pane-f1",
            "turn-f1",
            "Prune stale preview buckets.",
            base + Duration::minutes(9) + Duration::seconds(5),
        )
        .unwrap();
    store.graceful_shutdown(&f1.id).unwrap();
    let f2 = make_sup(same_machine, "f-sup-2", "f-sup", "same-f1", base + Duration::minutes(10));
    store.register(&f2).unwrap();
    let claimed_f1 = store.claim_supervisor_handoffs(&f2).unwrap();
    assert_eq!(claimed_f1.len(), 1);
    store
        .mark_supervisor_handoff_queued(&claimed_f1[0].id, &f2)
        .unwrap();
    record_reply(
        "same-f1",
        "status",
        serde_json::json!({
            "schema_version": 2,
            "kind": "status",
            "device_id": "*",
            "summary": "Buckets pruned",
            "message": "Pruned the stale preview buckets."
        }),
        None,
    );
    store.graceful_shutdown(&f2.id).unwrap();
    let f2_end = store.last_supervisor_end(&f2.id).unwrap().unwrap().1;
    assert_eq!(f2_end.operator_asks[0]["id"], f_term);
    assert_eq!(f2_end.operator_asks[0]["status"], "answered");
    let f3 = make_sup(same_machine, "f-sup-3", "f-sup", "same-f1", base + Duration::minutes(11));
    store.register(&f3).unwrap();
    let claimed_f2 = store.claim_supervisor_handoffs(&f3).unwrap();
    assert_eq!(claimed_f2.len(), 1);
    store
        .mark_supervisor_handoff_queued(&claimed_f2[0].id, &f3)
        .unwrap();
    store.graceful_shutdown(&f3.id).unwrap();
    let f3_end = store.last_supervisor_end(&f3.id).unwrap().unwrap().1;
    assert!(f3_end.operator_asks.is_empty(), "{:?}", f3_end.operator_asks);
    let f4 = make_sup(same_machine, "f-sup-4", "f-sup", "same-f1", base + Duration::minutes(12));
    store.register(&f4).unwrap();
    let claimed_f3 = store.claim_supervisor_handoffs(&f4).unwrap();
    assert_eq!(claimed_f3.len(), 1);
    store
        .mark_supervisor_handoff_queued(&claimed_f3[0].id, &f4)
        .unwrap();
    store.graceful_shutdown(&f4.id).unwrap();
    let f4_end = store.last_supervisor_end(&f4.id).unwrap().unwrap().1;
    assert!(
        f4_end.operator_asks.is_empty(),
        "same-session unbound-answered terminal ask must not resurrect in S4: {:?}",
        f4_end.operator_asks
    );

    // --- Scenario 5: stale S1 snapshot sees late predecessor-session answer (FC-7) ---
    let stale_machine = "machine-cas-8069-stale-snapshot";
    let st1 = make_sup(stale_machine, "st-sup-1", "st1-sup", "stale-1", base + Duration::minutes(13));
    store.register(&st1).unwrap();
    let st_ask = queue
        .record_terminal_transcript_turn(
            "stale-1",
            "pane-st1",
            "turn-st1",
            "Verify the nightly backup checksum.",
            base + Duration::minutes(13) + Duration::seconds(5),
        )
        .unwrap();
    // Transport-loss snapshot captures before S1's final answer lands.
    store
        .record_session_end(&st1.id, Some("front_transport_closed"))
        .unwrap();
    record_reply(
        "stale-1",
        "answer",
        serde_json::json!({
            "schema_version": 2,
            "kind": "answer",
            "reply_to": st_ask,
            "device_id": "*",
            "summary": "Backup checksum verified",
            "message": "Nightly backup checksum matched."
        }),
        Some(st_ask),
    );
    // promote_end updates reason only; payload still shows unanswered.
    store
        .record_session_end(&st1.id, Some("prompt_input_exit"))
        .unwrap();
    store.unregister(&st1.id).unwrap();
    let st2 = make_sup(stale_machine, "st-sup-2", "st2-sup", "stale-2", base + Duration::minutes(14));
    store.register(&st2).unwrap();
    let claimed_st = store.claim_supervisor_handoffs(&st2).unwrap();
    assert_eq!(claimed_st.len(), 1);
    store
        .mark_supervisor_handoff_queued(&claimed_st[0].id, &st2)
        .unwrap();
    let st2_inherited = store.inherited_asks_for_supervisor(&st2).unwrap();
    assert_eq!(st2_inherited.len(), 1);
    assert_eq!(st2_inherited[0].id, st_ask);
    assert!(
        st2_inherited[0].answered,
        "refresh_inherited_asks must observe answers recorded in predecessor session"
    );
    store.graceful_shutdown(&st2.id).unwrap();
    let st2_end = store.last_supervisor_end(&st2.id).unwrap().unwrap().1;
    assert_eq!(st2_end.operator_asks[0]["status"], "answered");
}
