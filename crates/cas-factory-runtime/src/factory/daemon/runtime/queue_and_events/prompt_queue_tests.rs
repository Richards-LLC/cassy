use super::{
    prompt_poison_sweep_due, prompt_poison_sweep_targets, registered_prompt_sweep_agents,
};
use crate::factory::daemon::FactoryDaemon;
use cas_store::DeliveryStage;
use std::time::{Duration, Instant};

// app-test #[test]
pub fn deferred_recipient_is_not_counted_as_broadcast_delivery_cas_0b64() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let row_id = queue
        .enqueue_with_session("supervisor", "all_workers", "report", "factory-session")
        .unwrap();
    let outcome = cas_mux::InjectOutcome::DeferredComposerDirty;
    let succeeded = match outcome {
        cas_mux::InjectOutcome::Delivered => 1,
        cas_mux::InjectOutcome::DeferredComposerDirty => 0,
    };

    queue
        .mark_broadcast_outcome(
            row_id,
            1,
            succeeded,
            1 - succeeded,
            Some("worker-1: operator composer is dirty"),
        )
        .unwrap();

    let report = queue.message_delivery_report(row_id).unwrap().unwrap();
    assert_ne!(report.stage, cas_store::DeliveryStage::Delivered);
    assert_eq!(report.delivered_at, None);
    assert_eq!(queue.pending_count().unwrap(), 1);
}

// app-test #[test]
pub fn first_prompt_queue_tick_with_empty_roster_does_not_abandon_pending_rows() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let row_id = queue
        .enqueue_with_session(
            "supervisor",
            "not-yet-paneled",
            "start assigned task",
            "reused-session",
        )
        .unwrap();
    let daemon_started_at = Instant::now();
    let valid_target_names = prompt_poison_sweep_targets("lead", &[], &[]);
    let valid_targets: Vec<&str> = valid_target_names.iter().map(String::as_str).collect();

    if prompt_poison_sweep_due(Some(daemon_started_at), daemon_started_at) {
        queue
            .abandon_ineligible_session_targets(&valid_targets, "reused-session", -1)
            .unwrap();
    }

    let report = queue.message_delivery_report(row_id).unwrap().unwrap();
    assert_eq!(
        report.stage,
        DeliveryStage::Enqueued,
        "the daemon's first tick must preserve a queued row while its roster is still empty"
    );
}

// app-test #[test]
pub fn registered_but_not_paneled_agent_is_eligible_for_poison_sweep() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let agent_store = crate::store::open_agent_store(&cas_dir).unwrap();
    let mut registered =
        cas_types::Agent::new("agent-registered".into(), "registered-worker".into());
    registered.factory_session = Some("factory-session".into());
    agent_store.register(&registered).unwrap();
    let mut foreign = cas_types::Agent::new("agent-foreign".into(), "foreign-worker".into());
    foreign.factory_session = Some("other-session".into());
    agent_store.register(&foreign).unwrap();

    let agents = agent_store.list(None).unwrap();
    let registered_names = registered_prompt_sweep_agents(&agents, "factory-session");
    let valid = prompt_poison_sweep_targets("lead", &[], &registered_names);
    let valid_targets: Vec<&str> = valid.iter().map(String::as_str).collect();
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let row_id = queue
        .enqueue_with_session(
            "supervisor",
            "registered-worker",
            "wait for pane",
            "factory-session",
        )
        .unwrap();

    assert!(valid.contains("registered-worker"));
    assert!(!valid.contains("foreign-worker"));
    assert_eq!(
        queue
            .abandon_ineligible_session_targets(&valid_targets, "factory-session", -1)
            .unwrap(),
        0
    );
    assert_eq!(
        queue
            .message_delivery_report(row_id)
            .unwrap()
            .unwrap()
            .stage,
        DeliveryStage::Enqueued
    );
}

// app-test #[test]
pub fn genuinely_orphaned_prompt_is_reclaimed_after_sweep_interval() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let row_id = queue
        .enqueue_with_session(
            "supervisor",
            "never-registered",
            "orphaned work",
            "factory-session",
        )
        .unwrap();
    let now = Instant::now();
    let last_sweep = now - Duration::from_secs(61);
    let valid_target_names = prompt_poison_sweep_targets("lead", &[], &[]);
    let valid_targets: Vec<&str> = valid_target_names.iter().map(String::as_str).collect();

    assert!(prompt_poison_sweep_due(Some(last_sweep), now));
    assert_eq!(
        queue
            .abandon_ineligible_session_targets(&valid_targets, "factory-session", -1)
            .unwrap(),
        1
    );
    let report = queue.message_delivery_report(row_id).unwrap().unwrap();
    assert_eq!(report.stage, DeliveryStage::Abandoned);
}

/// cas-d047 / GH #69, reproduced at the daemon's own sweep + selection
/// composition: an untagged row addressed to a worker name that a LATER
/// session reuses is in-roster (so the roster sweep leaves it alone) but
/// must still never be injected into that worker's pane.
// app-test #[test]
pub fn stale_untagged_row_for_a_reused_worker_name_is_swept_not_injected() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    // The reused name belongs to a live worker of this session. cas-bf890:
    // that is what keeps the sender notice an actionable inbox row; a
    // notice about a recipient with no live agent is a digest row instead.
    crate::store::open_agent_store(&cas_dir)
        .unwrap()
        .register(&crate::types::Agent::new("wise-raven-21-id".into(), "wise-raven-21".into()))
        .unwrap();

    let ancient = queue
        .enqueue("supervisor", "wise-raven-21", "verify+close cas-85c0")
        .unwrap();
    {
        let old = (chrono::Utc::now() - chrono::Duration::days(130)).to_rfc3339();
        let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
        conn.execute(
            "UPDATE prompt_queue SET created_at = ? WHERE id = ?",
            rusqlite::params![old, ancient],
        )
        .unwrap();
    }
    let live = queue
        .enqueue_with_session(
            "supervisor",
            "wise-raven-21",
            "start cas-4717",
            "factory-session",
        )
        .unwrap();

    // The worker name IS in this session's roster, so the roster-scoped
    // sweep correctly declines to touch either row.
    let valid_target_names =
        prompt_poison_sweep_targets("lead", &["wise-raven-21".to_string()], &[]);
    let valid_targets: Vec<&str> = valid_target_names.iter().map(String::as_str).collect();
    assert_eq!(
        queue
            .abandon_ineligible_session_targets(
                &valid_targets,
                "factory-session",
                cas_store::PROMPT_RETRY_MAX_AGE_SECS
            )
            .unwrap(),
        0
    );

    let expired = queue
        .expire_stale_pending(cas_store::PROMPT_QUEUE_STALE_TTL_SECS)
        .unwrap();
    assert_eq!(expired.len(), 1, "only the ancient row is stale");
    assert_eq!(expired[0].id, ancient);
    assert_eq!(
        queue
            .message_delivery_report(ancient)
            .unwrap()
            .unwrap()
            .stage,
        DeliveryStage::Abandoned
    );

    let selected = queue
        .peek_for_targets(&valid_targets, Some("factory-session"), 10)
        .unwrap();
    let selected_ids: Vec<i64> = selected
        .iter()
        .filter(|row| row.target == "wise-raven-21")
        .map(|row| row.id)
        .collect();
    assert_eq!(
        selected_ids,
        vec![live],
        "the reused worker must receive only this session's live row"
    );
    assert!(selected.iter().all(|row| row.id != ancient));
    // cas-757f: the quarantine notice is inbox-only, so nothing selects it.
    assert_eq!(selected.len(), 1, "only the live worker row is selected");
    let notice = queue
        .poll_unseen_for_recipient("supervisor", None, 10)
        .unwrap()
        .into_iter()
        .find(|row| row.source == "delivery-watchdog")
        .expect("stale quarantine notifies the supervisor sender");
    assert_eq!(notice.target, "supervisor");
    assert_eq!(notice.origin, Some(cas_store::QueueOrigin::Daemon));
    // pin: the stale-row notice names the exact quarantined message and recipient.
    assert!(notice.prompt.contains(&format!("Message {ancient} to wise-raven-21")));
    // pin: the notice classifies the stale queue item so the supervisor knows it needs action.
}

/// cas-d047 / GH #70 at the daemon boundary: a message the worker already
/// drained through its inbox poll must not appear in the daemon's next
/// selection — that re-selection is what re-wrote the message to the inbox
/// and re-typed it into an idle pane.
// app-test #[test]
pub fn message_drained_by_worker_is_not_reselected_for_injection() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    queue
        .enqueue_with_session(
            "supervisor",
            "calm-heron-93",
            "contract addendum",
            "factory-session",
        )
        .unwrap();
    let valid_target_names =
        prompt_poison_sweep_targets("lead", &["calm-heron-93".to_string()], &[]);
    let valid_targets: Vec<&str> = valid_target_names.iter().map(String::as_str).collect();

    assert_eq!(
        queue
            .poll_unseen_for_recipient("calm-heron-93", Some("factory-session"), 10)
            .unwrap()
            .len(),
        1
    );
    assert!(
        queue
            .peek_for_targets(&valid_targets, Some("factory-session"), 10)
            .unwrap()
            .is_empty(),
        "an already-drained message must never be selected for a second delivery"
    );
}

/// Regression for cas-5a5c: a worker name is reusable. When a Claude worker
/// shuts down, its name enters the insert-only `dead_workers` set; a Codex
/// worker later respawned into that same name must still be able to send
/// messages. Keying the drop on the name alone silently discarded every
/// message from the live Codex worker (marked processed, never delivered),
/// which is what made Codex workers appear to "not communicate".
// app-test #[test]
pub fn test_source_is_dead_respects_live_name_reuse() {
    use std::collections::HashSet;

    let mut dead: HashSet<String> = HashSet::new();
    dead.insert("backend-admin".to_string());
    dead.insert("frontend-dry".to_string());

    // No live worker owns the retired name → genuinely dead, drop its messages.
    assert!(FactoryDaemon::source_is_dead(&dead, &[], "backend-admin"));

    // A live worker was respawned into the same name → NOT dead, must deliver.
    let live = vec!["backend-admin".to_string(), "frontend-dry".to_string()];
    assert!(!FactoryDaemon::source_is_dead(
        &dead,
        &live,
        "backend-admin"
    ));
    assert!(!FactoryDaemon::source_is_dead(&dead, &live, "frontend-dry"));

    // A source never in the dead set (external sender / fresh worker) passes.
    assert!(!FactoryDaemon::source_is_dead(&dead, &live, "openclaw"));
    assert!(!FactoryDaemon::source_is_dead(&dead, &[], "supervisor"));
}

// app-test #[test]
pub fn test_is_idle_message_matches_stock_heartbeats() {
    // Bare stock phrases.
    assert!(FactoryDaemon::is_idle_message("Standing by."));
    assert!(FactoryDaemon::is_idle_message("Ready for task."));
    assert!(FactoryDaemon::is_idle_message("Ready for tasks."));
    assert!(FactoryDaemon::is_idle_message("Awaiting instructions."));
    assert!(FactoryDaemon::is_idle_message("Awaiting task."));
    assert!(FactoryDaemon::is_idle_message("Waiting for work."));
    assert!(FactoryDaemon::is_idle_message("No task assigned."));
    // Case-insensitive and leading whitespace tolerant.
    assert!(FactoryDaemon::is_idle_message("  STANDING BY."));
    assert!(FactoryDaemon::is_idle_message(
        "standing by for further direction"
    ));
}

/// Regression for cas-f9e8: the old unanchored substring filter silently
/// dropped any message containing the literal word "idle" or an idle
/// phrase buried mid-message. These are real status/debug messages that
/// must flow through to the supervisor.
// app-test #[test]
pub fn test_is_idle_message_does_not_match_status_reports_containing_idle_words() {
    // "idle" as a bare substring — the old filter would have dropped this.
    assert!(!FactoryDaemon::is_idle_message(
        "Fix 1 for the WorkerIdle debounce race is in HEAD."
    ));
    assert!(!FactoryDaemon::is_idle_message(
        "the idle detector now requires two consecutive ticks"
    ));
    assert!(!FactoryDaemon::is_idle_message(
        "I am idle, waiting for work." // starts with "I am", not a stock phrase
    ));
    // Idle phrase buried mid-message, not at the start.
    assert!(!FactoryDaemon::is_idle_message(
        "Task cas-1234 closed. Standing by for the next assignment now."
    ));
    // Diagnostic message that previously matched "mcp tools unavailable"
    // as a substring — that phrase has been removed from the filter.
    assert!(!FactoryDaemon::is_idle_message(
        "MCP tools unavailable — falling back to direct sqlite; see bugfix memory."
    ));
    // Real work reports.
    assert!(!FactoryDaemon::is_idle_message(
        "COMPLETED task cas-1234. Commit: abc123."
    ));
    assert!(!FactoryDaemon::is_idle_message(
        "Blocked: cannot compile due to missing dep."
    ));
    assert!(!FactoryDaemon::is_idle_message(
        "Fixed the bug in parser.rs, tests pass."
    ));
}

/// Regression for cas-f9e8: very long messages that happen to mention an
/// idle phrase must never be classified as idle heartbeats, because the
/// daemon silently drops rate-limited matches without delivering them.
// app-test #[test]
pub fn test_is_idle_message_rejects_long_messages_even_when_starting_with_idle_phrase() {
    let long_report = format!(
        "Standing by. {}",
        "x".repeat(320) // pushes total length past MAX_IDLE_LEN
    );
    assert!(
        !FactoryDaemon::is_idle_message(&long_report),
        "long messages must never be treated as idle heartbeats even when they \
         start with a stock phrase — idle filter silently drops matches, so a \
         false positive here would lose the entire report"
    );
}
