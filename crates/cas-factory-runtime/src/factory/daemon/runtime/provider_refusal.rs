//! cas-2589: a Codex supervisor or worker turn the provider's safety filter
//! refused. The turn scanner records it as failed; this module makes sure
//! someone hears about it. A worker's supervisor gets a blocker wake. A
//! supervisor's turn is retried once with the operator told; a refused retry
//! asks the operator to switch harness, and nothing retries after that.
use std::path::Path;

use cas_store::{NotificationPriority, PromptQueueStore, QueueOrigin};
use cas_types::{Agent, AgentRole};
use chrono::{DateTime, Duration, Utc};

/// A refused turn the scanner recorded first, with what its alert needs.
pub(super) struct Refusal {
    pub turn: String,
    pub at: DateTime<Utc>,
    /// The provider's message, as the harness wrote it.
    pub message: String,
    pub task: Option<String>,
    /// Refused turns in a row ending with this one, and the turn that opened the run.
    pub streak: u32,
    pub first: String,
}

/// An older refusal is history being read, not a live stall.
const FRESH_MINUTES: i64 = 30;
const RETRY_SOURCE: &str = "provider-refusal-retry";
const PAGE_SOURCE: &str = "provider-refusal";

/// Alert for one refused turn. False when a write failed and the alert must
/// be tried again; every write is keyed on the turn, so a retry repeats nothing.
pub(super) fn alert(root: &Path, session: &str, queue: &dyn PromptQueueStore, agent: &Agent, refusal: &Refusal) -> bool {
    if Utc::now() - refusal.at > Duration::minutes(FRESH_MINUTES) {
        return true;
    }
    let message: String = refusal.message.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(400).collect();
    match agent.role {
        AgentRole::Worker => {
            let on_task = refusal.task.as_deref().map(|task| format!(" on {task}")).unwrap_or_default();
            let detail = format!(
                "Worker {worker}'s turn{on_task} was refused by the model provider before it could act: \"{message}\". \
                 The worker is idle until it gets new input. Message it to retry the step another way, or reassign \
                 the task to a worker on another harness.",
                worker = agent.name,
            );
            matches!(
                super::lifecycle::enqueue_worker_turn_refused_relay(root, &agent.name, refusal.task.as_deref(), &refusal.turn, &detail),
                super::lifecycle::WorkerAttentionRelayOutcome::Persisted { .. }
            )
        }
        AgentRole::Supervisor if refusal.streak <= 1 => {
            let prompt = "[cas] Your last turn ended before you could act: the model provider's safety filter refused it. \
                Cassy is retrying it once. Continue the work that turn was doing. If this turn is refused too, \
                the operator is asked to switch your harness.";
            let retried = queue.enqueue_idempotent(
                RETRY_SOURCE, &agent.name, prompt, Some(session),
                Some("Retry of a turn the provider refused"), Some(NotificationPriority::High),
                &format!("{RETRY_SOURCE}:{session}:{}:{}", agent.id, refusal.turn), Some(&QueueOrigin::Daemon),
            );
            if let Err(error) = &retried {
                tracing::warn!(%error, supervisor = %agent.name, "provider-refusal retry not queued");
            }
            let paged = super::lifecycle::record_session_operator_page(
                root, session, PAGE_SOURCE,
                &format!("Supervisor {}'s turn was refused by the model provider", agent.name),
                format!(
                    "Supervisor {}'s turn ended without a reply: the model provider refused it (\"{message}\"). \
                     Cassy is retrying the turn once. If the retry is refused too, Cassy will ask you to switch \
                     the supervisor to another harness.",
                    agent.name,
                ),
                &format!("{PAGE_SOURCE}:{session}:{}:{}", agent.id, refusal.turn),
            );
            retried.is_ok() && paged
        }
        // One page per run of refusals: no further retry, however long it lasts.
        AgentRole::Supervisor => super::lifecycle::record_session_operator_page(
            root, session, PAGE_SOURCE,
            &format!("Switch supervisor {} to another harness", agent.name),
            format!(
                "Supervisor {}'s turn was refused by the model provider again after Cassy's one retry \
                 (\"{message}\"). Cassy will not retry it again. Switch the supervisor to another harness to keep \
                 the factory moving, for example by restarting the factory with `cas claude`.",
                agent.name,
            ),
            &format!("{PAGE_SOURCE}-switch:{session}:{}:{}", agent.id, refusal.first),
        ),
        _ => true,
    }
}
