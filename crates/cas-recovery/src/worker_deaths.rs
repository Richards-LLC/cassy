//! Records of worker deaths: parking the tasks of a worker stopped on request,
//! relaying a death to its supervisor and folding duplicate relays.

use std::path::Path;

use cas_observe::orphan_recovery::*;
use cas_store::{PromptQueueStore, SupervisorQueueStore};
use cas_types::{Agent, AgentRole};

use crate::store::{AgentStore, open_prompt_queue_store, open_supervisor_queue_store};

/// Maximum pending worker-death relays examined in one daemon pass.
///
/// This is deliberately much larger than the ordinary ten-row delivery batch:
/// duplicate registry cleanup must collapse before it can monopolize turns,
/// while the finite cap keeps one malformed queue from creating an unbounded
/// allocation on the hot path.
pub const WORKER_DEATH_COALESCE_SCAN_LIMIT: usize = 4_096;

/// `recover_worker_vanished` for a worker stopped by a supervisor request
/// (cas-b06f): the same task parking, no per-worker death alarm.
pub fn recover_worker_retired_on_request(
    cas_root: &Path,
    agent_store: &dyn AgentStore,
    agent: &Agent,
    held_task_ids: &[String],
    reason: &str,
) -> OrphanRecoverySummary {
    recover_worker(
        cas_root,
        agent_store,
        agent,
        held_task_ids,
        reason,
        None,
        DeathRelay::Requested,
    )
}

/// cas-26c8: the per-worker Critical `worker_died` relay for a death recorded
/// with [`DeathRelay::Deferred`] that turned out to be a lone death.
pub fn relay_worker_death(
    cas_root: &Path,
    agent_store: &dyn AgentStore,
    agent: &Agent,
    summary: &OrphanRecoverySummary,
    reason: &str,
    exit: Option<&crate::prompt_revalidation::WorkerExitCause>,
) {
    if agent.role != AgentRole::Worker {
        return;
    }
    let payload = worker_died_payload(agent, summary, reason, exit);
    relay_worker_death_payload(cas_root, agent_store, agent, summary, reason, exit, &payload, false);
}

/// cas-26c8 (relay write job): inject one unstamped death's prompt. The row
/// is re-read first: a fold that stamped it in the meantime (both run on the
/// one write lane, so they never interleave) means nothing is sent.
pub fn inject_unstamped_worker_death(cas_root: &Path, death: &UnstampedWorkerDeath) -> bool {
    let (Ok(queue), Ok(prompt_queue)) =
        (open_supervisor_queue_store(cas_root), open_prompt_queue_store(cas_root))
    else {
        return false;
    };
    match queue.get(death.notification_id) {
        Ok(Some(row)) if row.prompt_delivered_at.is_none() && row.processed_at.is_none() => {}
        _ => return false,
    }
    let payload = &death.payload;
    let text = |key: &str| payload.get(key).and_then(serde_json::Value::as_str);
    let list = |key: &str| {
        payload
            .get(key)
            .and_then(serde_json::Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    let (Some(worker_id), Some(worker_name)) = (text("worker_id"), text("worker_name")) else {
        return false;
    };
    let mut agent = Agent::new(worker_id.to_string(), worker_name.to_string());
    agent.role = AgentRole::Worker;
    agent.factory_session = text("factory_session").map(str::to_string);
    let summary = OrphanRecoverySummary {
        held_task_ids: list("held_tasks"),
        recovered_task_ids: list("recovered_tasks"),
        preserved_delivery_task_ids: list("preserved_delivery_tasks"),
    };
    let exit = crate::prompt_revalidation::WorkerExitCause {
        exit_code: payload
            .get("exit_code")
            .and_then(serde_json::Value::as_i64)
            .and_then(|code| i32::try_from(code).ok()),
        exit_signal: text("exit_signal").map(str::to_string),
        output_tail: text("exit_tail").map(str::to_string),
    };
    let has_exit = exit != crate::prompt_revalidation::WorkerExitCause::default();
    inject_worker_died_prompt(
        queue.as_ref(),
        Some(prompt_queue.as_ref()),
        &death.supervisor,
        death.notification_id,
        &agent,
        &summary,
        text("reason").unwrap_or("worker died"),
        &death.incident,
        has_exit.then_some(&exit),
    );
    true
}

/// Result of coalescing task-free duplicate worker-death relays.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct WorkerDeathCoalesceReport {
    /// Logical no-action incident families replaced by a batch.
    pub families: usize,
    /// Duplicate prompt/durable rows made terminal behind their canonical row.
    pub duplicates: usize,
}

type WorkerDeathFamilies = std::collections::BTreeMap<
    (String, Option<String>, String),
    Vec<(cas_store::QueuedPrompt, crate::prompt_revalidation::WorkerDiedEnvelope)>,
>;

/// Task-free worker-death rows grouped by recipient, session and worker.
fn worker_death_families(rows: &[cas_store::QueuedPrompt]) -> WorkerDeathFamilies {
    let mut families = WorkerDeathFamilies::new();
    for row in rows {
        let Some(envelope) = crate::prompt_revalidation::parse_worker_died_envelope(&row.prompt)
        else {
            continue;
        };
        if !envelope.held_tasks.is_empty()
            || !envelope.recovered_tasks.is_empty()
            || !envelope.preserved_delivery_tasks.is_empty()
        {
            continue;
        }
        families
            .entry((
                row.target.clone(),
                row.factory_session.clone(),
                envelope.worker_name.clone(),
            ))
            .or_default()
            .push((row.clone(), envelope));
    }
    families
}

/// Whether [`coalesce_pending_worker_deaths`] would collapse anything in
/// `rows`, read without writing (cas-b355: decides off the store writer).
pub fn has_coalescible_worker_deaths(rows: &[cas_store::QueuedPrompt]) -> bool {
    worker_death_families(rows).values().any(|family| family.len() >= 2)
}

/// Collapse pending no-action deaths for duplicate registrations of one
/// logical factory worker before any of them reaches the supervisor turn.
///
/// A death holding or parking even one task is never eligible: those failures
/// remain separate, critical, actionable relays. Task-free deaths group by
/// target, factory session and logical worker name. The canonical prompt lists
/// every registration UUID and durable notification ID for forensics; sibling
/// prompt rows are suppressed and sibling durable rows are processed so both
/// `message_*` and `queue_*` views expose one batch.
pub fn coalesce_pending_worker_deaths(
    prompt_queue: &dyn PromptQueueStore,
    supervisor_queue: Option<&dyn SupervisorQueueStore>,
    rows: &[cas_store::QueuedPrompt],
) -> Result<WorkerDeathCoalesceReport, cas_store::StoreError> {
    let mut report = WorkerDeathCoalesceReport::default();
    for ((_target, _session, worker_name), mut family) in worker_death_families(rows) {
        if family.len() < 2 {
            continue;
        }
        family.sort_by_key(|(row, _)| row.id);
        let (canonical, canonical_envelope) = &family[0];
        let mut worker_ids = family
            .iter()
            .flat_map(|(_, envelope)| envelope.forensic_worker_ids.clone())
            .collect::<Vec<_>>();
        worker_ids.sort();
        worker_ids.dedup();
        let incidents = family
            .iter()
            .map(|(_, envelope)| envelope.incident.clone())
            .collect::<Vec<_>>();
        let mut notification_ids = family
            .iter()
            .flat_map(|(_, envelope)| envelope.coalesced_notification_ids.clone())
            .collect::<Vec<_>>();
        notification_ids.sort_unstable();
        notification_ids.dedup();
        // The visible notification ID must identify the canonical prompt row's
        // dedupe key. The two queues have independent sequences, so sorting
        // durable IDs can otherwise expose a suppressed sibling's ID and make
        // message_ack leave the canonical replay row pending.
        notification_ids.retain(|id| *id != canonical_envelope.notification_id);
        notification_ids.insert(0, canonical_envelope.notification_id);
        let Some(prompt) = crate::prompt_revalidation::format_coalesced_worker_died_relay(
            &worker_name,
            &worker_ids,
            &incidents,
            &notification_ids,
        ) else {
            continue;
        };
        let summary = format!(
            "worker died: {worker_name} ({} duplicate no-task registrations)",
            family.len()
        );

        // Do not retire siblings unless the canonical row was safely rewritten.
        if !prompt_queue.rewrite_pending(canonical.id, &prompt, Some(&summary))? {
            continue;
        }

        for (duplicate, envelope) in family.iter().skip(1) {
            prompt_queue.mark_suppressed(
                duplicate.id,
                Some(&format!(
                    "coalesced into worker-death batch prompt {} for logical worker {}",
                    canonical.id, worker_name
                )),
            )?;
            if let Some(queue) = supervisor_queue
                && let Ok(Some(durable)) = queue.get(envelope.notification_id)
                && durable.processed_at.is_none()
            {
                let _ = queue.ack(envelope.notification_id);
            }
            report.duplicates += 1;
        }
        report.families += 1;
    }

    Ok(report)
}

#[cfg(test)]
mod tests;
