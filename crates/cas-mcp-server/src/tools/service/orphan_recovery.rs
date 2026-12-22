//! Orphan recovery when a worker vanishes mid-task (cas-2e81).
//!
//! `mark_stale` / lease reclaim revoke leases but historically left the task
//! row as `InProgress` with no supervisor signal. This module parks eligible
//! tasks Open with an audit note, records a `WorkerDied` event, and queues a
//! critical `worker_died` notification for active supervisors.
//!
//! cas-3dcb (GH #168): that notification used to be `supervisor_queue`-only, so
//! 2,044 critical death alerts — 100% of them — never entered a supervisor turn
//! and deaths surfaced only if someone polled `worker_status`. It now follows
//! the cas-ecff outbox: durable row keyed by death incident, then a prompt-path
//! relay the daemon can inject, wake an idle pane with, and report as a lost
//! relay if it never lands. The incident key also bounds re-emission — the same
//! corpse re-detected on every maintenance tick used to yield a fresh critical
//! notice each time (1,452 for a single agent over ten days).

use std::path::Path;

use cas_types::{Agent, AgentRole, AgentStatus, EventType, TaskStatus};
use chrono::Utc;

use crate::store::{AgentStore, open_event_store, open_task_store};
pub use cas_observe::orphan_recovery::*;

/// Park orphaned working tasks for a dead agent and emit supervisor signals.
///
/// `held_task_ids` should be the leases observed *before* `mark_stale` /
/// reclaim (those calls clear active leases). Also recovers InProgress/
/// Blocked tasks still assigned to the agent by name or id. Blocked remains
/// blocked and is listed in the death relay for the supervisor to resolve.
pub fn recover_worker_vanished(
    cas_root: &Path,
    agent_store: &dyn AgentStore,
    agent: &Agent,
    held_task_ids: &[String],
    reason: &str,
) -> OrphanRecoverySummary {
    recover_worker_vanished_with_exit(cas_root, agent_store, agent, held_task_ids, reason, None)
}

/// [`recover_worker_vanished`] carrying the harness exit cause the daemon
/// observed (cas-2ffe, GH #915): exit code, signal and a bounded, redacted
/// output tail. They reach the supervisor as structured relay fields and
/// the WorkerDied event metadata.
pub(crate) fn recover_worker_vanished_with_exit(
    cas_root: &Path,
    agent_store: &dyn AgentStore,
    agent: &Agent,
    held_task_ids: &[String],
    reason: &str,
    exit: Option<&crate::prompt_revalidation::WorkerExitCause>,
) -> OrphanRecoverySummary {
    recover_worker(
        cas_root,
        agent_store,
        agent,
        held_task_ids,
        reason,
        exit,
        DeathRelay::Alarm,
    )
}

/// Recover tasks whose leases just expired, but only when the holder is dead
/// or heartbeat-stale (worker vanished) — not when a live agent simply failed
/// to renew mid-turn.
// gate[W-21 watchdog]: Expired lease with a dead holder
pub fn recover_expired_leases_for_dead_holders(
    cas_root: &Path,
    agent_store: &dyn AgentStore,
    expired: &[(String, String)], // (task_id, agent_id)
    stale_threshold_secs: i64,
) -> Vec<OrphanRecoverySummary> {
    use std::collections::HashMap;

    let mut by_agent: HashMap<String, Vec<String>> = HashMap::new();
    for (task_id, agent_id) in expired {
        by_agent
            .entry(agent_id.clone())
            .or_default()
            .push(task_id.clone());
    }

    let mut out = Vec::new();
    for (agent_id, task_ids) in by_agent {
        let agent = match agent_store.get(&agent_id) {
            Ok(a) => a,
            Err(_) => continue,
        };
        if holder_is_alive(&agent, stale_threshold_secs) {
            if let Ok(tasks) = open_task_store(cas_root) {
                keep_live_worker_leases(cas_root, &tasks, agent_store, &agent, &task_ids);
            }
            continue;
        }
        let summary = recover_worker_vanished(
            cas_root,
            agent_store,
            &agent,
            &task_ids,
            "lease expired while holder gone",
        );
        out.push(summary);
    }
    out
}

/// Format the "Recently died while leased" section for worker_status.
///
/// Pulls recent WorkerDied events (last `window_secs`) and any still-stale
/// workers that held leases at death. Returns empty string when nothing to show.
pub fn format_recently_died_while_leased(
    cas_root: &Path,
    agent_store: &dyn AgentStore,
    factory_session: Option<&str>,
    window_secs: i64,
    live_worker_names: &std::collections::HashSet<String>,
) -> String {
    let cutoff = Utc::now() - chrono::Duration::seconds(window_secs);
    let mut lines: Vec<String> = Vec::new();

    // Prefer structured WorkerDied events.
    if let Ok(event_store) = open_event_store(cas_root) {
        if let Ok(events) = event_store.list_since(cutoff, 100) {
            for ev in events {
                if ev.event_type != EventType::WorkerDied {
                    continue;
                }
                let meta = ev.metadata.as_ref();
                let name = meta
                    .and_then(|m| m.get("worker_name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or(ev.entity_id.as_str());
                // A new registration for this logical worker is currently
                // live in the roster. The historical death is useful audit
                // data but presenting it beside that live row is a direct
                // contradiction and trains operators to distrust status.
                if live_worker_names.contains(name) {
                    continue;
                }
                let held = meta
                    .and_then(|m| m.get("held_tasks"))
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                if held.is_empty() {
                    // AC: died-while-leased — skip pure idle deaths.
                    continue;
                }
                let recovered = meta
                    .and_then(|m| m.get("recovered_tasks"))
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                let hb = meta
                    .and_then(|m| m.get("last_heartbeat"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("?");
                let elapsed = chrono::DateTime::parse_from_rfc3339(hb)
                    .map(|dt| (Utc::now() - dt.with_timezone(&Utc)).num_seconds())
                    .unwrap_or(-1);
                let since = if elapsed >= 0 {
                    format!("{elapsed}s ago")
                } else {
                    hb.to_string()
                };
                let rec_note = if recovered.is_empty() {
                    String::new()
                } else {
                    format!(" → Open (orphaned: {recovered})")
                };
                let evidence = meta
                    .and_then(|m| m.get("reason"))
                    .and_then(|v| v.as_str())
                    .filter(|reason| !reason.trim().is_empty())
                    .map(|reason| {
                        let bounded: String = reason.chars().take(2_000).collect();
                        format!("\n    exit evidence: {}", bounded.replace('\n', "\n    "))
                    })
                    .unwrap_or_default();
                lines.push(format!(
                    "  • {name} (last heartbeat: {since}) [stale]\n    held: {held}{rec_note}{evidence}"
                ));
            }
        }
    }

    // Also surface currently-stale workers that still hold InProgress assignee
    // (recovery not yet run) — defensive second signal.
    if let Ok(stale) = agent_store.list(Some(AgentStatus::Stale)) {
        if let Ok(task_store) = open_task_store(cas_root) {
            for agent in stale {
                if !agent.visible_to_factory_session(factory_session) {
                    continue;
                }
                if agent.role != AgentRole::Worker {
                    continue;
                }
                if live_worker_names.contains(&agent.name) {
                    continue;
                }
                // Skip if already listed via WorkerDied event for this agent.
                if lines.iter().any(|l| l.contains(&agent.name)) {
                    continue;
                }
                let mut held = Vec::new();
                if let Ok(tasks) = task_store.list(Some(TaskStatus::InProgress)) {
                    for t in tasks {
                        if cas_types::task_assignee_matches(t.assignee.as_deref(), &agent.id, &agent.name) {
                            held.push(t.id);
                        }
                    }
                }
                if held.is_empty() {
                    continue;
                }
                let elapsed = (Utc::now() - agent.last_heartbeat).num_seconds();
                lines.push(format!(
                    "  • {} (last heartbeat: {elapsed}s ago) [stale]\n    held: {} (still InProgress — run agent_cleanup)",
                    agent.name,
                    held.join(", ")
                ));
            }
        }
    }

    if lines.is_empty() {
        return String::new();
    }
    // Dedupe by worker name line prefix.
    lines.sort();
    lines.dedup();
    format!(
        "\nRecently died while leased ({}):\n{}\n",
        lines.len(),
        lines.join("\n")
    )
}

#[cfg(test)]
mod cas_3dcb_death_relay_tests {
    use super::*;
    use crate::store::{open_prompt_queue_store, open_task_store};
    use cas_observe::test_support::Fixture;
    use cas_store::NotificationPriority;
    use cas_types::{AgentRole, Event, EventEntityType, Task};

    #[test]
    fn orphan_qa_recovery_preserves_round_and_retries_failed_release_cas_3172() {
        let fixture = Fixture::new();
        let worker = fixture.dead_worker("dead-reviewer", 900);
        let store = open_task_store(&fixture.cas_root).unwrap();
        let mut task = cas_types::Task::new("cas-qa3172".into(), "QA".into());
        task.status = TaskStatus::InProgress;
        task.assignee = Some(worker.name.clone());
        store.add(&task).unwrap();
        let now = Utc::now();
        let opened = cas_store::open_qa_pass(&fixture.cas_root, &cas_store::NewQaPass {
            task_id: "cas-delivery3172", implementer_agent_id: "implementer",
            branch: "factory/implementer", bound_head: "aaaa1111",
            deadline_at: now + chrono::Duration::minutes(45), max_rounds: 3,
        }, now).unwrap();
        let cas_store::QaPassOpen::Dispatched(pass) = opened else { panic!("new round"); };
        cas_store::set_qa_task(&fixture.cas_root, &pass.id, &task.id).unwrap();
        let before = cas_store::claim_qa_pass(&fixture.cas_root, &pass.task_id, &worker.name, now).unwrap();
        let conn = rusqlite::Connection::open(fixture.cas_root.join("cas.db")).unwrap();
        conn.execute_batch("CREATE TRIGGER reject_qa_release BEFORE UPDATE ON qa_passes
            WHEN OLD.state = 'claimed' AND NEW.state = 'pending'
            BEGIN SELECT RAISE(ABORT, 'injected QA release failure'); END;").unwrap();
        let recover = || recover_worker_vanished(&fixture.cas_root, fixture.agent_store.as_ref(),
            &worker, std::slice::from_ref(&task.id), "heartbeat stale");
        assert!(recover().recovered_task_ids.is_empty());
        assert_eq!(store.get(&task.id).unwrap().assignee, task.assignee);
        assert_eq!(store.get(&task.id).unwrap().status, task.status);
        assert_eq!(cas_store::latest_qa_pass(&fixture.cas_root, &pass.task_id, now).unwrap().unwrap(), before);
        conn.execute_batch("DROP TRIGGER reject_qa_release;").unwrap();
        assert_eq!(recover().recovered_task_ids, vec![task.id.clone()]);
        let pending = cas_store::latest_qa_pass(&fixture.cas_root, &pass.task_id, now).unwrap().unwrap();
        assert_eq!(pending.state, cas_types::QaPassState::Pending);
        assert_eq!(pending.id, before.id);
        assert_eq!(pending.round, before.round);
        assert_eq!(pending.deadline_at, before.deadline_at);
        assert!(pending.reviewer_agent_id.is_none());
        assert_eq!(store.get(&task.id).unwrap().status, TaskStatus::Open);
        assert!(store.get(&task.id).unwrap().assignee.is_none());
        let replacement = cas_store::claim_qa_pass(&fixture.cas_root, &pass.task_id, "replacement", now).unwrap();
        assert_eq!(replacement.id, before.id);
        assert_eq!(replacement.deadline_at, before.deadline_at);
    }

    /// The reported defect (GH #168): the emitter wrote to `supervisor_queue`
    /// only, so 2,044 critical death alerts never entered a supervisor turn.
    #[test]
    fn a_death_lands_on_the_prompt_path_with_wake_semantics() {
        let fixture = Fixture::new();
        let worker = fixture.dead_worker("lost-worker", 900);
        fixture.emit(&worker);

        let relays = fixture.prompt_relays();
        assert_eq!(relays.len(), 1, "one death, one prompt relay: {relays:?}");
        let relay = &relays[0];
        assert_eq!(relay.target, "supervisor");
        assert!(
            crate::tools::core::task::lifecycle::supervisor_push::is_lifecycle_wake_source(
                &relay.source
            ),
            "the relay must be wake-eligible or it neither wakes an idle supervisor nor \
             surfaces as a lost relay. source={}",
            relay.source
        );
        // `is_dead_worker_source` drops rows sourced from a dead worker's name.
        assert!(!relay.source.contains(&worker.name));
        let envelope = crate::prompt_revalidation::parse_worker_died_envelope(&relay.prompt)
            .expect("the daemon must be able to classify what we wrote");
        assert_eq!(envelope.worker_name, "lost-worker");
        assert!(relay.prompt.contains("cas-held1"));
    }

    /// cas-2ffe (GH #915): the daemon's observed exit cause reaches the
    /// supervisor as structured relay fields and a quoted tail.
    #[test]
    fn the_harness_exit_cause_reaches_the_supervisor_cas_2ffe() {
        let fixture = Fixture::new();
        let worker = fixture.dead_worker("codex-a", 0);
        let cause = crate::prompt_revalidation::WorkerExitCause {
            exit_code: Some(0),
            exit_signal: None,
            output_tail: Some("model turn interrupted".to_string()),
        };

        recover_worker_vanished_with_exit(
            &fixture.cas_root,
            fixture.agent_store.as_ref(),
            &worker,
            &[],
            &cause.status(),
            Some(&cause),
        );

        let relays = fixture.prompt_relays();
        assert_eq!(relays.len(), 1, "{relays:?}");
        let prompt = &relays[0].prompt;
        assert!(prompt.contains("died — exited with code 0."), "{prompt}");
        assert!(prompt.contains("Exit cause: exited with code 0"), "{prompt}");
        assert!(prompt.contains("| model turn interrupted"), "{prompt}");
        let envelope = crate::prompt_revalidation::parse_worker_died_envelope(prompt)
            .expect("the daemon must classify it");
        assert_eq!(envelope.exit_code, Some(0));
        assert_eq!(fixture.durable_notices(), 1);
    }

    #[test]
    fn stale_supervisor_expiry_emits_no_worker_died_relay() {
        let fixture = Fixture::new();
        let supervisor = fixture
            .agent_store
            .get(&fixture.supervisor_id)
            .expect("registered supervisor");

        let summary = recover_worker_vanished(
            &fixture.cas_root,
            fixture.agent_store.as_ref(),
            &supervisor,
            &[],
            "daemon maintenance: heartbeat stale",
        );

        assert!(summary.held_task_ids.is_empty());
        assert!(summary.recovered_task_ids.is_empty());
        assert!(
            fixture.prompt_relays().is_empty(),
            "supervisor expiry must not inject a worker_died relay back to itself"
        );
        assert_eq!(
            fixture.durable_notices(),
            0,
            "supervisor expiry must not create a critical worker_died notification"
        );
    }

    #[test]
    fn recovery_parks_in_progress_and_reports_blocked_without_reopening_cas_230b() {
        let fixture = Fixture::new();
        let worker = fixture.dead_worker("task-holder", 900);
        let tasks = open_task_store(&fixture.cas_root).expect("task store");
        for (id, status) in [
            ("cas-in-progress", TaskStatus::InProgress),
            ("cas-blocked", TaskStatus::Blocked),
        ] {
            let mut task = Task::new(id.to_string(), id.to_string());
            task.status = status;
            task.assignee = Some(worker.name.clone());
            tasks.add(&task).expect("add task");
        }

        let summary = recover_worker_vanished(
            &fixture.cas_root,
            fixture.agent_store.as_ref(),
            &worker,
            &[],
            "test worker death",
        );
        assert_eq!(summary.held_task_ids, vec!["cas-blocked", "cas-in-progress"]);
        assert_eq!(summary.recovered_task_ids, vec!["cas-in-progress"]);
        assert_eq!(tasks.get("cas-blocked").unwrap().status, TaskStatus::Blocked);
        for id in &summary.recovered_task_ids {
            let task = tasks.get(id).expect("recovered task");
            assert_eq!(task.status, TaskStatus::Open);
            assert_eq!(task.assignee, None);
            assert!(task.notes.contains("orphan recovery"));
        }
        let relay = fixture.prompt_relays().pop().expect("death relay");
        assert!(relay.prompt.contains("cas-in-progress") && relay.prompt.contains("cas-blocked"));
    }

    #[test]
    fn ct2_p2_unexpected_death_still_alarms_cas_b06f() {
        let fixture = Fixture::new();
        let worker = fixture.dead_worker("died-unasked", 900);
        recover_worker_vanished(
            &fixture.cas_root,
            fixture.agent_store.as_ref(),
            &worker,
            &[],
            "harness exited",
        );
        // pin: an unexpected death must still enqueue exactly one relay.
        assert_eq!(fixture.prompt_relays().len(), 1, "one death relay");
        assert_eq!(fixture.durable_notices(), 1);
    }

    #[test]
    fn expired_stale_lease_keeps_live_worker_process_cas_230b() {
        let fixture = Fixture::new();
        let mut worker = fixture.dead_worker("live-process-cas-230b", 900);
        worker.pid = Some(std::process::id());
        fixture.agent_store.register(&worker).unwrap();
        let tasks = open_task_store(&fixture.cas_root).unwrap();
        let mut task = Task::new("cas-live-process".into(), "Long-running proof".into());
        task.status = TaskStatus::InProgress;
        task.assignee = Some(worker.name.clone());
        tasks.add(&task).unwrap();
        assert!(
            fixture
                .agent_store
                .try_claim(&task.id, &worker.id, -1, None)
                .unwrap()
                .is_success()
        );
        // Match the stale registry and revoked-lease state seen under CPU
        // starvation, while the actual worker process is still alive.
        fixture.agent_store.mark_stale(&worker.id).unwrap();
        let summaries = recover_expired_leases_for_dead_holders(
            &fixture.cas_root,
            fixture.agent_store.as_ref(),
            &[(task.id.clone(), worker.id.clone())],
            600,
        );
        assert!(
            summaries.is_empty(),
            "live process must not produce orphan recovery: {summaries:?}"
        );
        let after = tasks.get(&task.id).unwrap();
        assert_eq!(after.status, TaskStatus::InProgress);
        assert_eq!(after.assignee, task.assignee);
        let lease = fixture
            .agent_store
            .get_lease(&task.id)
            .unwrap()
            .expect("live worker keeps a renewed lease");
        assert_eq!(lease.agent_id, worker.id);
        assert!(lease.expires_at > Utc::now());
        assert!(
            fixture.prompt_relays().is_empty(),
            "no false worker-death/reassignment signal"
        );
    }

    #[test]
    fn dead_holder_recovery_preserves_blocked_status_cas_230b() {
        let fixture = Fixture::new();
        let worker = fixture.dead_worker("blocked-holder-cas-230b", 900);
        let tasks = open_task_store(&fixture.cas_root).unwrap();
        let mut task = Task::new("cas-still-blocked".into(), "Waiting for credentials".into());
        task.status = TaskStatus::Blocked;
        task.assignee = Some(worker.name.clone());
        task.notes = "BLOCKER: waiting for operator credentials".into();
        tasks.add(&task).unwrap();
        let summary = recover_worker_vanished(
            &fixture.cas_root,
            fixture.agent_store.as_ref(),
            &worker,
            &[task.id.clone()],
            "holder died while blocked",
        );
        let after = tasks.get(&task.id).unwrap();
        assert_eq!(
            after.status,
            TaskStatus::Blocked,
            "worker death must not clear the blocker"
        );
        assert_eq!(after.notes, task.notes);
        assert!(summary.recovered_task_ids.is_empty());
        assert_eq!(summary.held_task_ids, vec![task.id]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn live_pty_keeps_work_until_the_child_actually_dies_cas_230b() {
        let fixture = Fixture::new();
        let mut pty = cas_pty::Pty::spawn(
            "orphan-live-pty",
            cas_pty::PtyConfig {
                command: "/bin/cat".into(),
                args: vec![],
                ..Default::default()
            },
        )
        .expect("spawn actual worker PTY");
        let mut worker = fixture.dead_worker("pty-holder-cas-230b", 900);
        worker.pid = pty.process_group_id();
        fixture.agent_store.register(&worker).unwrap();
        let tasks = open_task_store(&fixture.cas_root).unwrap();
        for (id, status) in [
            ("cas-pty-working", TaskStatus::InProgress),
            ("cas-pty-blocked", TaskStatus::Blocked),
        ] {
            let mut task = Task::new(id.into(), id.into());
            task.status = status;
            task.assignee = Some(worker.name.clone());
            tasks.add(&task).unwrap();
            assert!(
                fixture
                    .agent_store
                    .try_claim(id, &worker.id, -1, None)
                    .unwrap()
                    .is_success()
            );
        }
        fixture.agent_store.mark_stale(&worker.id).unwrap();
        let stale = fixture.agent_store.get(&worker.id).unwrap();
        let held = vec!["cas-pty-working".to_string(), "cas-pty-blocked".to_string()];
        let live = recover_worker_vanished(
            &fixture.cas_root,
            fixture.agent_store.as_ref(),
            &stale,
            &held,
            "heartbeat and lease lapsed",
        );
        let live_work = tasks.get("cas-pty-working").unwrap();
        let live_blocker = tasks.get("cas-pty-blocked").unwrap();
        let live_leases: Vec<_> = held
            .iter()
            .map(|id| fixture.agent_store.get_lease(id).unwrap())
            .collect();
        let false_relays = fixture.prompt_relays();
        // Reap before assertions, so a failed expectation cannot leave a
        // test-owned PTY child behind. No heartbeat changes the death control.
        pty.kill_tree(true).await;
        assert!(worker.pid.is_some());
        assert!(live.recovered_task_ids.is_empty());
        assert_eq!(live_work.status, TaskStatus::InProgress);
        assert_eq!(live_work.assignee.as_deref(), Some(worker.name.as_str()));
        assert_eq!(live_blocker.status, TaskStatus::Blocked);
        assert!(live_leases.iter().all(|lease| {
            lease
                .as_ref()
                .is_some_and(|lease| lease.agent_id == worker.id && lease.expires_at > Utc::now())
        }));
        assert!(false_relays.is_empty());
        assert_eq!(
            fixture.agent_store.get(&worker.id).unwrap().status,
            AgentStatus::Active
        );

        fixture.agent_store.mark_stale(&worker.id).unwrap();
        let dead = fixture.agent_store.get(&worker.id).unwrap();
        let recovered = recover_worker_vanished(
            &fixture.cas_root,
            fixture.agent_store.as_ref(),
            &dead,
            &held,
            "PTY child exited",
        );
        assert_eq!(recovered.recovered_task_ids, vec!["cas-pty-working"]);
        assert_eq!(
            tasks.get("cas-pty-working").unwrap().status,
            TaskStatus::Open
        );
        assert_eq!(tasks.get("cas-pty-working").unwrap().assignee, None);
        assert_eq!(
            tasks.get("cas-pty-blocked").unwrap().status,
            TaskStatus::Blocked
        );
        assert_eq!(
            fixture.prompt_relays().len(),
            1,
            "actual dead child still emits a death relay"
        );
    }

    #[test]
    fn live_recovery_keeps_competing_leases_and_parked_tasks_cas_230b() {
        let fixture = Fixture::new();
        let mut worker = fixture.dead_worker("safety-holder-cas-230b", 900);
        worker.pid = Some(std::process::id());
        fixture.agent_store.register(&worker).unwrap();
        let other = fixture.dead_worker("other-holder-cas-230b", 0);
        let tasks = open_task_store(&fixture.cas_root).unwrap();
        let held = vec![
            "cas-competing".to_string(),
            "cas-reassigned".to_string(),
            "cas-parked".to_string(),
        ];
        for (id, status, assignee) in [
            ("cas-competing", TaskStatus::InProgress, worker.name.clone()),
            ("cas-reassigned", TaskStatus::InProgress, other.name.clone()),
            ("cas-parked", TaskStatus::AwaitingMerge, worker.name.clone()),
        ] {
            let mut task = Task::new(id.into(), id.into());
            task.status = status;
            task.assignee = Some(assignee);
            tasks.add(&task).unwrap();
        }
        assert!(
            fixture
                .agent_store
                .try_claim("cas-competing", &other.id, 600, None)
                .unwrap()
                .is_success()
        );
        let original = fixture
            .agent_store
            .get_lease("cas-competing")
            .unwrap()
            .unwrap();
        fixture.agent_store.mark_stale(&worker.id).unwrap();
        let stale = fixture.agent_store.get(&worker.id).unwrap();
        let summary = recover_worker_vanished(
            &fixture.cas_root,
            fixture.agent_store.as_ref(),
            &stale,
            &held,
            "late maintenance pass",
        );
        assert!(summary.recovered_task_ids.is_empty());
        let after = fixture
            .agent_store
            .get_lease("cas-competing")
            .unwrap()
            .unwrap();
        assert_eq!(after.agent_id, other.id);
        assert_eq!(after.expires_at, original.expires_at);
        assert!(
            fixture
                .agent_store
                .get_lease("cas-reassigned")
                .unwrap()
                .is_none()
        );
        assert!(
            fixture
                .agent_store
                .get_lease("cas-parked")
                .unwrap()
                .is_none()
        );
        assert_eq!(
            tasks.get("cas-reassigned").unwrap().assignee.as_deref(),
            Some(other.name.as_str())
        );
        assert_eq!(
            tasks.get("cas-parked").unwrap().status,
            TaskStatus::AwaitingMerge
        );
        assert!(fixture.prompt_relays().is_empty());
    }
    /// GH #924: a worker re-registered under a new row while its old row went
    /// stale. The old row's lease expires; recovery must not park the task the
    /// live worker is on, nor report its death. The lease moves to the live row.
    #[test]
    fn superseded_row_lease_expiry_keeps_the_live_workers_task_in_progress_gh_924() {
        let fixture = Fixture::new();
        let old_row = fixture.dead_worker("twin-worker", 900);
        let mut live_row = Agent::new(Agent::generate_fallback_id(), "twin-worker".to_string());
        live_row.role = AgentRole::Worker;
        live_row.last_heartbeat = Utc::now();
        fixture.agent_store.register(&live_row).expect("register live row");

        let tasks = open_task_store(&fixture.cas_root).expect("task store");
        let mut task = Task::new("cas-live-work".to_string(), "live work".to_string());
        task.status = TaskStatus::InProgress;
        task.assignee = Some("twin-worker".to_string());
        tasks.add(&task).expect("add task");
        // The old row holds the lease, already expired, and the maintenance
        // pass has reclaimed it, as in the reported incident.
        assert!(
            fixture
                .agent_store
                .try_claim("cas-live-work", &old_row.id, -1, None)
                .expect("claim")
                .is_success()
        );
        let _ = fixture.agent_store.reclaim_expired_leases();

        let summaries = recover_expired_leases_for_dead_holders(
            &fixture.cas_root,
            fixture.agent_store.as_ref(),
            &[("cas-live-work".to_string(), old_row.id.clone())],
            600,
        );
        assert!(
            summaries.iter().all(|summary| summary.recovered_task_ids.is_empty()),
            "a live same-name worker's task must not be parked: {summaries:?}"
        );
        let after = tasks.get("cas-live-work").expect("task");
        assert_eq!(after.status, TaskStatus::InProgress);
        assert_eq!(after.assignee.as_deref(), Some("twin-worker"));
        assert!(after.notes.contains("lease kept"), "{}", after.notes);
        let lease = fixture
            .agent_store
            .get_lease("cas-live-work")
            .expect("lease lookup")
            .expect("the live row holds the lease");
        assert_eq!(lease.agent_id, live_row.id);
        assert!(fixture.prompt_relays().is_empty(), "no death relay for a live worker");

        // Without a live row the same expiry still parks the task (control).
        let lone = fixture.dead_worker("lone-worker", 900);
        let mut lone_task = Task::new("cas-lone-work".to_string(), "lone work".to_string());
        lone_task.status = TaskStatus::InProgress;
        lone_task.assignee = Some("lone-worker".to_string());
        tasks.add(&lone_task).expect("add lone task");
        let summaries = recover_expired_leases_for_dead_holders(
            &fixture.cas_root,
            fixture.agent_store.as_ref(),
            &[("cas-lone-work".to_string(), lone.id.clone())],
            600,
        );
        assert_eq!(summaries.len(), 1);
        assert_eq!(tasks.get("cas-lone-work").unwrap().status, TaskStatus::Open);
    }

    #[test]
    fn recently_died_section_excludes_a_name_that_is_live_in_the_roster() {
        let fixture = Fixture::new();
        let worker = fixture.dead_worker("returned-worker", 900);
        let event = Event::new(
            EventType::WorkerDied,
            EventEntityType::Agent,
            worker.id.clone(),
            "returned worker died before respawn",
        )
        .with_metadata(serde_json::json!({
            "worker_name": worker.name,
            "held_tasks": ["cas-held1"],
            "last_heartbeat": worker.last_heartbeat.to_rfc3339(),
        }));
        open_event_store(&fixture.cas_root)
            .unwrap()
            .record(&event)
            .unwrap();

        let live_names = std::collections::HashSet::from(["returned-worker".to_string()]);
        let rendered = format_recently_died_while_leased(
            &fixture.cas_root,
            fixture.agent_store.as_ref(),
            None,
            3600,
            &live_names,
        );
        assert!(
            rendered.is_empty(),
            "a current live row and a historical death for the same name must not render together: {rendered}"
        );
    }

    #[test]
    fn recently_died_section_renders_bounded_exit_evidence() {
        let fixture = Fixture::new();
        let worker = fixture.dead_worker("evidence-worker", 900);
        let event = Event::new(
            EventType::WorkerDied,
            EventEntityType::Agent,
            worker.id.clone(),
            "evidence worker exited",
        )
        .with_metadata(serde_json::json!({
            "worker_name": worker.name,
            "held_tasks": ["cas-held1"],
            "last_heartbeat": worker.last_heartbeat.to_rfc3339(),
            "reason": format!(
                "exited with code 23\\n\\nLast worker PTY output (bounded):\\n{}",
                "x".repeat(2_100)
            ),
        }));
        open_event_store(&fixture.cas_root)
            .unwrap()
            .record(&event)
            .unwrap();

        let rendered = format_recently_died_while_leased(
            &fixture.cas_root,
            fixture.agent_store.as_ref(),
            None,
            3600,
            &std::collections::HashSet::new(),
        );
        assert!(rendered.contains("exited with code 23"), "{rendered}");
        assert!(
            rendered.contains("Last worker PTY output (bounded)"),
            "{rendered}"
        );
        assert!(
            rendered.chars().count() < 2_500,
            "status evidence must stay bounded: {} chars",
            rendered.chars().count()
        );
    }
}
