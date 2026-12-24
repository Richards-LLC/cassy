use super::super::test_support::Fixture;
use super::*;
use crate::store::open_agent_store;

/// GH #197: requested shutdown is still a worker termination. It must use
/// the same durable supervisor relay as a crash rather than disappearing
/// merely because the exit was intentional.
#[test]
fn intentional_shutdown_emits_supervisor_lifecycle_relay() {
    let fixture = Fixture::new();
    let worker = fixture.dead_worker("retired-worker", 0);
    let summary = OrphanRecoverySummary {
        held_task_ids: vec!["cas-active".to_string()],
        recovered_task_ids: vec!["cas-active".to_string()],
        ..Default::default()
    };
    emit_worker_died_signals(
        &fixture.cas_root,
        fixture.agent_store.as_ref(),
        &worker,
        &summary,
        "worker terminated by shutdown request",
    );

    let relays = fixture.prompt_relays();
    assert_eq!(relays.len(), 1, "one termination, one relay: {relays:?}");
    assert!(relays[0].prompt.contains("retired-worker"));
    assert!(relays[0].prompt.contains("cas-active"));
    assert!(relays[0].prompt.contains("shutdown request"));
    assert_eq!(fixture.durable_notices(), 1);
}

/// The 1,452-notices-for-one-agent class, proven at the emitter: however
/// many times the same corpse is re-detected, one incident yields one
/// notice on each channel.
#[test]
fn re_detecting_the_same_death_cannot_storm() {
    let fixture = Fixture::new();
    let worker = fixture.dead_worker("re-detected", 900);

    for _ in 0..50 {
        fixture.emit(&worker);
    }

    assert_eq!(
        fixture.prompt_relays().len(),
        1,
        "50 re-detections must not produce 50 prompt relays"
    );
    assert_eq!(
        fixture.durable_notices(),
        1,
        "50 re-detections must not produce 50 durable notices"
    );
}

/// Dedup keys the death INCIDENT, not the agent: a worker that comes back,
/// heartbeats, and dies again is a new fact the supervisor must hear.
#[test]
fn a_genuinely_separate_death_is_reported_again() {
    let fixture = Fixture::new();
    let mut worker = fixture.dead_worker("twice-dead", 900);
    fixture.emit(&worker);
    fixture.emit(&worker);
    assert_eq!(fixture.prompt_relays().len(), 1);

    // Revived, worked, died again — a later heartbeat is a later incident.
    worker.last_heartbeat = Utc::now() - chrono::Duration::seconds(60);
    fixture.emit(&worker);
    fixture.emit(&worker);

    assert_eq!(
        fixture.prompt_relays().len(),
        2,
        "the second death must be reported; dedup must not silence a live worker's \
         later death"
    );
    assert_eq!(fixture.durable_notices(), 2);
}

/// Existing `supervisor_queue` consumers must keep seeing the death, and
/// the durable row must record that the prompt handoff completed.
#[test]
fn durable_row_survives_and_is_stamped_delivered() {
    let fixture = Fixture::new();
    let worker = fixture.dead_worker("stamped", 900);
    fixture.emit(&worker);

    let queue = open_supervisor_queue_store(&fixture.cas_root).expect("queue");
    let notices: Vec<_> = queue
        .peek(&fixture.supervisor_id, 50)
        .expect("peek")
        .into_iter()
        .filter(|n| n.event_type == "worker_died")
        .collect();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].priority, NotificationPriority::Critical);
    assert!(
        notices[0].payload.contains("stamped"),
        "existing consumers still read the same payload shape: {}",
        notices[0].payload
    );
    assert!(
        notices[0].prompt_delivered_at.is_some(),
        "prompt handoff must be stamped so the outbox does not retry forever"
    );
}

/// With no live supervisor row, the notice still goes to the parent agent
/// rather than being dropped — and stays deduped there.
#[test]
fn falls_back_to_parent_when_no_supervisor_is_registered() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cas_root = dir.path().to_path_buf();
    let agent_store = open_agent_store(&cas_root).expect("agent store");

    let parent_id = Agent::generate_fallback_id();
    let mut worker = Agent::new(Agent::generate_fallback_id(), "orphan".to_string());
    worker.role = AgentRole::Worker;
    worker.parent_id = Some(parent_id.clone());
    worker.last_heartbeat = Utc::now() - chrono::Duration::seconds(900);
    agent_store.register(&worker).expect("register");

    for _ in 0..5 {
        emit_worker_died_signals(
            &cas_root,
            agent_store.as_ref(),
            &worker,
            &OrphanRecoverySummary::default(),
            "no supervisor present",
        );
    }

    let queue = open_supervisor_queue_store(&cas_root).expect("queue");
    let notices = queue.peek(&parent_id, 50).expect("peek");
    assert_eq!(
        notices
            .iter()
            .filter(|n| n.event_type == "worker_died")
            .count(),
        1,
        "the parent fallback must fire exactly once, not once per tick"
    );
}
