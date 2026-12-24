use super::*;
use crate::store::open_task_store;
use cas_observe::test_support::Fixture;
use cas_store::NotificationPriority;
use cas_types::{Task, TaskStatus};

/// cas-b06f (spec-6194 P2.6): a requested stop parks and releases what
/// the worker held, exactly as GH #197 requires, but raises no death
/// alarm; the shutdown receipt reports it. An unexpected death of the same
/// shape still alarms (`ct2_p2_unexpected_death_still_alarms`).
#[test]
fn ct2_p2_requested_stop_parks_tasks_without_alarm_cas_b06f() {
    let fixture = Fixture::new();
    let worker = fixture.dead_worker("stopped-on-request", 900);
    let tasks = open_task_store(&fixture.cas_root).expect("task store");
    let mut task = Task::new("cas-requested".into(), "held at shutdown".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some(worker.name.clone());
    tasks.add(&task).expect("add task");

    let summary = recover_worker_retired_on_request(
        &fixture.cas_root,
        fixture.agent_store.as_ref(),
        &worker,
        &[],
        "worker terminated by shutdown request",
    );
    assert_eq!(summary.recovered_task_ids, vec!["cas-requested"]);
    assert_eq!(tasks.get("cas-requested").unwrap().assignee, None);
    // pin: a requested stop must enqueue no death relay at all.
    assert!(fixture.prompt_relays().is_empty(), "no death relay");
    assert_eq!(fixture.durable_notices(), 0, "no Critical worker_died notice");
}

/// cas-20ac live shape: duplicate nested registrations for one logical
/// worker all expire in one cleanup pass. None held work, so thirty
/// critical rows must become one explicit no-action forensic batch across
/// both queue views before the director can inject them.
#[test]
fn thirty_duplicate_no_task_deaths_coalesce_to_one_bounded_batch() {
    let fixture = Fixture::new();
    let mut worker_ids = Vec::new();
    for _ in 0..30 {
        let worker = fixture.dead_worker("lt-codemap-refresh", 900);
        worker_ids.push(worker.id.clone());
        fixture.emit_summary(&worker, OrphanRecoverySummary::default());
    }

    let prompt_queue = open_prompt_queue_store(&fixture.cas_root).expect("prompt queue");
    let supervisor_queue =
        open_supervisor_queue_store(&fixture.cas_root).expect("supervisor queue");
    let before = fixture.prompt_relays();
    assert_eq!(before.len(), 30, "fixture must reproduce the flood first");

    let report = coalesce_pending_worker_deaths(
        prompt_queue.as_ref(),
        Some(supervisor_queue.as_ref()),
        &before,
    )
    .expect("coalesce");
    assert_eq!(
        report,
        WorkerDeathCoalesceReport {
            families: 1,
            duplicates: 29
        }
    );

    let after = fixture.prompt_relays();
    assert_eq!(after.len(), 1, "one logical worker must inject one turn");
    let batch = &after[0].prompt;
    assert!(batch.contains("30 duplicate registry rows expire"));
    assert!(batch.contains("No tasks were held or parked"));
    for worker_id in worker_ids {
        assert!(
            batch.contains(&worker_id),
            "forensic registration ID missing from batch: {worker_id}"
        );
    }
    assert_eq!(
        fixture.durable_notices(),
        1,
        "queue_poll/queue_peek must see the same single batch, not 30 rows"
    );
}

/// The durable and prompt queues use independent sequences. A coalesced
/// batch must expose the durable ID linked to the canonical prompt, even
/// when durable notification order and prompt insertion order disagree.
#[test]
fn coalesced_batch_ack_id_always_points_to_the_canonical_prompt() {
    let fixture = Fixture::new();
    let prompt_queue = open_prompt_queue_store(&fixture.cas_root).expect("prompt queue");
    let supervisor_queue =
        open_supervisor_queue_store(&fixture.cas_root).expect("supervisor queue");

    let durable_one = supervisor_queue
        .notify(
            &fixture.supervisor_id,
            "worker_died",
            "{}",
            NotificationPriority::Critical,
        )
        .expect("durable one");
    let durable_two = supervisor_queue
        .notify(
            &fixture.supervisor_id,
            "worker_died",
            "{}",
            NotificationPriority::Critical,
        )
        .expect("durable two");

    // Reverse the durable order in prompt_queue: durable_two owns the
    // canonical (lowest prompt ID), while durable_one is the sibling.
    for (worker_id, incident, notification_id) in [
        ("registration-two", "incident-two", durable_two),
        ("registration-one", "incident-one", durable_one),
    ] {
        prompt_queue
            .enqueue_idempotent(
                &format!("lifecycle-wake:worker-died:{notification_id}"),
                "supervisor",
                &crate::prompt_revalidation::format_worker_died_relay(
                    worker_id,
                    "logical-worker",
                    incident,
                    "stale registration",
                    &[],
                    &[],
                    notification_id,
                ),
                None,
                Some("worker died: logical-worker"),
                Some(NotificationPriority::Critical),
                &format!("worker-died-outbox:{notification_id}"),
                None,
            )
            .expect("prompt relay");
    }

    let before = fixture.prompt_relays();
    coalesce_pending_worker_deaths(
        prompt_queue.as_ref(),
        Some(supervisor_queue.as_ref()),
        &before,
    )
    .expect("coalesce");

    let canonical = fixture.prompt_relays();
    assert_eq!(canonical.len(), 1);
    let envelope = crate::prompt_revalidation::parse_worker_died_envelope(&canonical[0].prompt)
        .expect("batch envelope");
    assert_eq!(
        envelope.notification_id, durable_two,
        "the visible ACK ID must resolve to the canonical prompt's dedupe key"
    );

    prompt_queue
        .ack_by_dedupe_key(&format!(
            "worker-died-outbox:{}",
            envelope.notification_id
        ))
        .expect("ack canonical dedupe key")
        .expect("canonical prompt");
    let replay = prompt_queue
        .poll_unseen_for_recipient("supervisor", None, 10)
        .expect("replay poll");
    assert!(
        replay.iter().all(|row| row.id != canonical[0].id),
        "acknowledging the visible batch ID must prevent canonical replay: {replay:?}"
    );
}

/// Task-bearing deaths are actionable incidents, not registry noise. Even
/// when names match, different held tasks must retain separate urgent rows.
#[test]
fn distinct_task_holding_deaths_are_never_coalesced() {
    let fixture = Fixture::new();
    let first = fixture.dead_worker("logical-worker", 900);
    let second = fixture.dead_worker("logical-worker", 901);
    fixture.emit_summary(
        &first,
        OrphanRecoverySummary {
            held_task_ids: vec!["cas-task-a".to_string()],
            recovered_task_ids: vec!["cas-task-a".to_string()],
            ..Default::default()
        },
    );
    fixture.emit_summary(
        &second,
        OrphanRecoverySummary {
            held_task_ids: vec!["cas-task-b".to_string()],
            recovered_task_ids: vec!["cas-task-b".to_string()],
            ..Default::default()
        },
    );

    let prompt_queue = open_prompt_queue_store(&fixture.cas_root).expect("prompt queue");
    let supervisor_queue =
        open_supervisor_queue_store(&fixture.cas_root).expect("supervisor queue");
    let before = fixture.prompt_relays();
    let report = coalesce_pending_worker_deaths(
        prompt_queue.as_ref(),
        Some(supervisor_queue.as_ref()),
        &before,
    )
    .expect("coalesce");

    assert_eq!(report, WorkerDeathCoalesceReport::default());
    let after = fixture.prompt_relays();
    assert_eq!(after.len(), 2);
    assert!(after.iter().any(|row| row.prompt.contains("cas-task-a")));
    assert!(after.iter().any(|row| row.prompt.contains("cas-task-b")));
    assert_eq!(fixture.durable_notices(), 2);
}
