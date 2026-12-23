//! Message-bound watchdog evidence on the shared relay job lanes (cas-031e).
use crate::factory::daemon::mcp_hooks::{Liveness, mcp};
use cas_observe::harness_observation::AgyStep;
use super::queue_and_events::message_attention::{AttentionInputs, MessageAttention};
use super::queue_and_events::{
    IDLE_UNACKED_RELAY_AFTER, NormalDeliveryProbe, NormalDeliveryTurnEvidence, RecipientActivity,
    classify_normal_delivery_turn, normal_delivery_watchdog_flag_detail,
};
use crate::store::open_agent_store;
use chrono::{DateTime, Utc};
use std::collections::HashMap;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub struct NormalPrepared {
    pub row_id: i64,
    pub probe: NormalDeliveryProbe,
    pub activity: RecipientActivity,
    pub evidence: NormalDeliveryTurnEvidence,
    pub live: Arc<AtomicBool>,
}
#[derive(Default)]
pub struct NormalProbeJobs {
    owned: HashMap<i64, (NormalDeliveryProbe, Arc<AtomicBool>)>,
    pub ready: HashMap<i64, NormalPrepared>,
}
impl NormalProbeJobs {
    pub fn sync_current(&mut self, current: &HashMap<i64, NormalDeliveryProbe>) {
        let stale: Vec<_> = self
            .owned
            .iter()
            .filter(|(id, (probe, _))| current.get(id) != Some(probe))
            .map(|(id, _)| *id)
            .collect();
        for id in stale {
            self.forget_row(id);
        }
        self.ready
            .retain(|id, result| current.get(id) == Some(&result.probe));
    }
    pub fn track(&mut self, id: i64, probe: &NormalDeliveryProbe) -> Arc<AtomicBool> {
        self.owned
            .entry(id)
            .or_insert_with(|| (probe.clone(), Arc::new(AtomicBool::new(true))))
            .1
            .clone()
    }
    pub fn forget_row(&mut self, id: i64) {
        if let Some((_, live)) = self.owned.remove(&id) {
            live.store(false, Ordering::Release);
        }
        self.ready.remove(&id);
    }
    pub fn forget_pane(&mut self, pane: &str) {
        let ids: Vec<_> = self
            .owned
            .iter()
            .filter(|(_, (probe, _))| probe.pane == pane || probe.target == pane)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.forget_row(id);
        }
    }
}
/// A probe is about its original notification, never merely a quiet pane.
/// A read, acknowledgment, or completed worker-check handoff can retire it
/// without an authored reply. None means retry the read.
fn normal_probe_still_needed(
    queue: &dyn cas_store::PromptQueueStore,
    session: &str,
    row_id: i64,
    probe: &NormalDeliveryProbe,
) -> Option<bool> {
    let Some(row) = queue.queued_prompt(row_id).ok()? else { return Some(false) };
    if row.target != probe.target || row.source != probe.source || row.prompt != probe.prompt
        || row.factory_session.as_deref().is_some_and(|owner| owner != session)
        || row.created_at > probe.delivered_at_utc
    {
        return Some(false);
    }
    // The detached runner's completion has already reached the worker.
    // Keep its inbox receipt independent from this redundant wake.
    if row.origin == Some(cas_store::QueueOrigin::Daemon)
        && row.source == "worker-check"
        && queue.message_delivery_report(row_id).ok()??.delivered_at.is_some()
    {
        return Some(false);
    }
    super::poison_sweep_jobs::still_unread(queue, &row)
}

const AGY_ROW_INPUT_WINDOW: u64 = 4 * 1024 * 1024;

fn agy_input_with_row_envelope_since_delivery_second(
    path: &std::path::Path,
    row_id: i64,
    delivered_at: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let delivery_second = chrono::SubsecRound::trunc_subsecs(delivered_at, 0);
    let envelope = format!("[cas #{row_id} ");
    let (_, tail) = cas_observe::worker_liveness::read_jsonl_tail(path, AGY_ROW_INPUT_WINDOW)?;
    tail.lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|step| Some((cas_observe::harness_observation::agy_step_time(&step)?, step)))
        .take_while(|(at, _)| *at >= delivery_second)
        .find(|(_, step)| {
            cas_observe::harness_observation::agy_step(step) == AgyStep::TurnStart
                && step.get("content").and_then(serde_json::Value::as_str).is_some_and(|content| {
                    content.split_once("<USER_REQUEST>").map_or(content, |(_, body)| body)
                        .trim_start().starts_with(&envelope)
                })
        })
        .map(|(at, _)| at)
}

pub fn read_normal_probe(
    cas_dir: &std::path::Path,
    session: &str,
    row_id: i64,
    probe: NormalDeliveryProbe,
    agent_id: Option<String>,
    supervisor_cli: Option<cas_mux::SupervisorCli>,
    live: Arc<AtomicBool>,
) -> NormalPrepared {
    let activity = crate::store::open_prompt_queue_store(cas_dir)
        .map(|queue| {
            // Native startup has its own pane/turn observation lifetime. An
            // ordinary probe must stop once its notification leaves the inbox.
            if probe.startup_pane.is_none() {
                match normal_probe_still_needed(queue.as_ref(), session, row_id, &probe) {
                    Some(false) => return RecipientActivity::Found,
                    None => return RecipientActivity::Unknown,
                    Some(true) => {}
                }
            }
            authored_activity_io(
                cas_dir,
                session,
                agent_id,
                queue.as_ref(),
                &probe.pane,
                probe.delivered_at_utc,
            )
        })
        .unwrap_or(RecipientActivity::Unknown);
    let mut evidence = NormalDeliveryTurnEvidence::Unavailable {
        pane_output_grew: false,
    };
    let supervisor_cli = match probe.startup_pane {
        Some(_) => Some(cas_mux::SupervisorCli::Claude),
        None => supervisor_cli.filter(|cli| {
            *cli != cas_mux::SupervisorCli::OpenCode && activity == RecipientActivity::Absent
        }),
    };
    if let Some(cli) = supervisor_cli {
        // Supervisor registrations carry the project root/native session and
        // supervisor_account_dir, not a worker clone or worker account.
        if let Some(path) = super::supervisor_commands::supervisor_transcript(
            cas_dir, session, &probe.pane, cli,
        ).filter(|path| path.is_file()) {
            let latest = cas_observe::harness_observation::latest_turn_observations(
                &path, cli,
            );
            let row_input = (cli == cas_mux::SupervisorCli::Agy)
                .then(|| agy_input_with_row_envelope_since_delivery_second(&path, row_id, probe.delivered_at_utc))
                .flatten();
            evidence = classify_normal_delivery_turn(
                probe.delivered_at_utc, row_input,
                latest.wake.map(|observation| observation.at),
                latest.completion.map(|observation| observation.at),
            );
        }
    } else if activity == RecipientActivity::Absent {
        evidence = normal_delivery_turn_evidence_io(
            cas_dir,
            &probe.pane,
            probe.delivered_at_utc,
            &probe.prompt,
            false,
        );
        if evidence != NormalDeliveryTurnEvidence::TurnStarted
            && crate::factory::director::idle_worker_liveness(cas_dir, &probe.pane).is_some_and(
                |o| o.state == Liveness::Executing,
            )
        {
            evidence = NormalDeliveryTurnEvidence::RecipientBusy;
        }
    }
    NormalPrepared {
        row_id,
        probe,
        activity,
        evidence,
        live,
    }
}
pub const SUPERVISOR_RESTART_REQUESTER: &str = "delivery-watchdog";

/// What a watchdog flag write leaves for its row's probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NormalFlag {
    /// The row settled, or its worker relay persisted.
    Done,
    /// cas-30db: a guarded supervisor restart was requested. A busy pane or a
    /// held draft defers it, so the row stays watched.
    RestartRequested,
    /// The flag did not land; check again.
    Retry,
}

// gate[W-28 watchdog]: Worker delivery stalled after bounded retry (worker_delivery_stalled)
pub fn write_normal_flag(
    cas_dir: &std::path::Path,
    session: &str,
    row_id: i64,
    probe: &NormalDeliveryProbe,
    evidence: NormalDeliveryTurnEvidence,
    supervisor: bool,
    live: &Arc<AtomicBool>,
) -> NormalFlag {
    if !live.load(Ordering::Acquire) {
        return NormalFlag::Retry;
    }
    let Ok(queue) = crate::store::open_prompt_queue_store(cas_dir) else {
        return NormalFlag::Retry;
    };
    match normal_probe_still_needed(queue.as_ref(), session, row_id, probe) {
        Some(false) => return NormalFlag::Done,
        None => return NormalFlag::Retry,
        Some(true) => {}
    }
    let detail = normal_delivery_watchdog_flag_detail(evidence, supervisor, probe.nudge_sent_at.is_some());
    if let Err(error) =
        queue.record_wake_attempt(row_id, cas_store::WakeAttempt::Failed, Some(&detail))
    {
        tracing::warn!(row_id, %error, "failed to record delivery watchdog flag");
    }
    if supervisor {
        return match crate::factory_daemon_health::request_supervisor_restart(
            cas_dir, session, SUPERVISOR_RESTART_REQUESTER,
        ) {
            Ok(()) => {
                tracing::warn!(target: "cas::coordination", stage = "normal_delivery_watchdog_supervisor_restart",
                    message_id = row_id, target_agent = %probe.pane, ?evidence,
                    "supervisor started no harness turn after retry; restart requested");
                NormalFlag::RestartRequested
            }
            Err(error) => {
                tracing::warn!(row_id, %error, "failed to request supervisor restart");
                NormalFlag::Retry
            }
        };
    }
    let persisted = matches!(
        super::lifecycle::enqueue_worker_delivery_stalled_relay(
            cas_dir,
            &probe.pane,
            row_id,
            Utc::now()
        ),
        super::lifecycle::WorkerAttentionRelayOutcome::Persisted { .. }
    );
    if persisted {
        tracing::warn!(target: "cas::coordination", stage = "normal_delivery_watchdog_flagged",
            message_id = row_id, target_agent = %probe.pane, ?evidence,
            "normal delivery started no harness turn after retry; supervisor notified without urgent escalation");
        return NormalFlag::Done;
    }
    NormalFlag::Retry
}
pub struct IdleCandidate {
    pub row: cas_store::QueuedPrompt,
    pub completion: Option<DateTime<Utc>>,
}
pub fn read_idle_unread(context: &AttentionInputs, supervisor: &str) -> Vec<IdleCandidate> {
    let Ok(queue) = crate::store::open_prompt_queue_store(&context.cas_dir) else {
        return vec![];
    };
    let after = i64::try_from(IDLE_UNACKED_RELAY_AFTER.as_secs()).unwrap_or(i64::MAX);
    let rows = match queue.delivery_stalled_candidates(&context.session_name, after, after, 50) {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "cas-913c: failed to scan idle unacked messages");
            return vec![];
        }
    };
    let decisions = context.decisions(queue.as_ref(), &rows);
    rows.into_iter()
        .filter(|row| {
            decisions.get(&row.id) == Some(&MessageAttention::Needed)
                && row.target != "supervisor"
                && !row.target.eq_ignore_ascii_case(supervisor)
        })
        .map(|row| {
            let completion =
                recipient_turn_completion_after_io(&context.cas_dir, &row.target, row.created_at);
            IdleCandidate { row, completion }
        })
        .collect()
}
pub fn validate_idle_unread(
    context: &AttentionInputs,
    candidate: IdleCandidate,
) -> Option<IdleCandidate> {
    let Ok(queue) = crate::store::open_prompt_queue_store(&context.cas_dir) else {
        return None;
    };
    let old = &candidate.row;
    let Ok(Some(row)) = queue.queued_prompt(old.id) else {
        return None;
    };
    if row.created_at != old.created_at
        || row.target != old.target
        || row.prompt != old.prompt
        || row.factory_session != old.factory_session
    {
        return None;
    }
    if context
        .decisions(queue.as_ref(), std::slice::from_ref(&row))
        .get(&row.id)
        != Some(&MessageAttention::Needed)
    {
        return None;
    }
    Some(candidate)
}

pub fn write_idle_unread(
    context: &AttentionInputs,
    supervisor: &str,
    candidate: IdleCandidate,
    live: &Arc<AtomicBool>,
) -> bool {
    if !live.load(Ordering::Acquire) {
        return false;
    }
    let Ok(queue) = crate::store::open_prompt_queue_store(&context.cas_dir) else {
        return false;
    };
    let row = candidate.row;
    if super::poison_sweep_jobs::still_unread(queue.as_ref(), &row) != Some(true) {
        return false;
    }
    let summary: String = row
        .summary
        .as_deref()
        .unwrap_or("(no summary)")
        .chars()
        .take(240)
        .collect();
    let idle_since = candidate
        .completion
        .map(|at| at.to_rfc3339())
        .unwrap_or_else(|| "its pane went silent".to_string());
    let notice = format!(
        "<system-notice>Unread message on an idle worker: notification_id={}; target='{}'; from='{}'; summary='{}'. The worker has been idle since {} and has not read or acknowledged it. Check `message_status notification_id={}` and re-send it urgently (`coordination action=interrupt`) if the worker should act on it.</system-notice>",
        row.id, row.target, row.source, summary, idle_since, row.id
    );
    match queue.enqueue_idempotent(
        "daemon",
        supervisor,
        &notice,
        Some(&context.session_name),
        Some(&format!(
            "Unread on idle worker {}: #{}",
            row.target, row.id
        )),
        Some(cas_store::NotificationPriority::High),
        &format!("idle-unacked:{}", row.id),
        None,
    ) {
        Ok(cas_store::EnqueueIdempotentResult::Created(relay_id)) => {
            super::delivery::wake_daemon_after_enqueue(&context.cas_dir);
            tracing::warn!(target: "cas::coordination", stage = "idle_unacked_relayed",
                message_id = row.id, relay_id, target_agent = %row.target,
                "cas-913c: relayed an unread message on an idle worker to the supervisor");
            true
        }
        Ok(cas_store::EnqueueIdempotentResult::AlreadyExists(_)) => true,
        Err(error) => {
            tracing::warn!(message_id=row.id, %error, "cas-913c: failed to relay an unread message on an idle worker");
            false
        }
    }
}

pub fn authored_activity_io(
    cas_dir: &std::path::Path,
    session: &str,
    snapshot: Option<String>,
    queue: &dyn cas_store::PromptQueueStore,
    worker: &str,
    after: chrono::DateTime<chrono::Utc>,
) -> RecipientActivity {
    match queue.has_message_from_since(worker, session, after) {
        Ok(true) => return RecipientActivity::Found,
        Ok(false) => {}
        Err(error) => {
            tracing::debug!(%error, worker, "recipient reply evidence unavailable this pass");
            return RecipientActivity::Unknown;
        }
    }
    let agent_id = match snapshot {
        Some(id) => id,
        None => match open_agent_store(cas_dir)
            .and_then(|store| store.list(None).map_err(crate::error::CasError::from))
        {
            Ok(agents) => match agents
                .into_iter()
                .filter(|agent| agent.name == worker)
                .max_by_key(|agent| agent.registered_at)
            {
                Some(agent) => agent.id,
                None => return RecipientActivity::Absent,
            },
            Err(error) => {
                tracing::debug!(%error, worker, "recipient agent unavailable this pass");
                return RecipientActivity::Unknown;
            }
        },
    };
    match crate::store::open_event_store(cas_dir).and_then(|store| {
        Ok(store.has_event_since(cas_types::EventType::TaskNoteAdded, &agent_id, after)?)
    }) {
        Ok(true) => RecipientActivity::Found,
        Ok(false) => RecipientActivity::Absent,
        Err(error) => {
            tracing::debug!(%error, worker, "recipient note evidence unavailable this pass");
            RecipientActivity::Unknown
        }
    }
}

pub fn normal_delivery_turn_evidence_io(
    cas_dir: &std::path::Path,
    pane_target: &str,
    delivered_at: chrono::DateTime<chrono::Utc>,
    prompt: &str,
    pane_output_grew: bool,
) -> NormalDeliveryTurnEvidence {
    let unavailable = NormalDeliveryTurnEvidence::Unavailable { pane_output_grew };
    let Some(agent) = open_agent_store(cas_dir)
        .ok()
        .and_then(|store| store.list(None).ok())
        .and_then(|agents| cas_observe::workers::preferred_worker_registration(&agents, pane_target).cloned())
    else {
        return unavailable;
    };
    let cli = cas_factory_ops::worker_cli::worker_cli_from_agent(&agent);
    if cli == cas_mux::SupervisorCli::OpenCode {
        return unavailable;
    }
    let Some(path) =
        cas_observe::transcripts::worker_transcript_path_for_agent(cas_dir, &agent)
            .filter(|path| path.is_file())
    else {
        return unavailable;
    };
    let message = cas_observe::harness_observation::observations_after_delivery(
        &path,
        cli,
        delivered_at,
        prompt,
    );
    let latest =
        cas_observe::harness_observation::latest_turn_observations(&path, cli);
    classify_normal_delivery_turn(
        delivered_at,
        message.wake.map(|observation| observation.at),
        latest.wake.map(|observation| observation.at),
        latest.completion.map(|observation| observation.at),
    )
}

pub fn recipient_turn_completion_after_io(
    cas_dir: &std::path::Path,
    pane_target: &str,
    after: chrono::DateTime<chrono::Utc>,
) -> Option<chrono::DateTime<chrono::Utc>> {
    let Ok(store) = open_agent_store(cas_dir) else {
        return None;
    };
    let Ok(agents) = store.list(None) else {
        return None;
    };
    let Some(agent) =
        cas_observe::workers::preferred_worker_registration(&agents, pane_target).cloned()
    else {
        return None;
    };
    let cli = cas_factory_ops::worker_cli::worker_cli_from_agent(&agent);
    let Some(path) =
        cas_observe::transcripts::worker_transcript_path_for_agent(cas_dir, &agent)
    else {
        return None;
    };
    cas_observe::harness_observation::turn_completion_after(&path, cli, after)
}
