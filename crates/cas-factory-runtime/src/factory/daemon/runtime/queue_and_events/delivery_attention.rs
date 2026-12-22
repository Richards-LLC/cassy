use crate::factory::daemon::mcp_hooks::mcp;
use super::{COMPOSER_HOLD_DETAIL, SILENCE_FOR_ACTIVE_RECIPIENT_WAKE, message_attention};
use super::delivery_receipts::SUPERVISOR_DRAFT_HOLD_AFTER_SECS;
use crate::factory::daemon::FactoryDaemon;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

pub(super) const PROMPT_POISON_SWEEP_INTERVAL: Duration = Duration::from_secs(60);

/// cas-1f0c: how long a Claude Teams pointer copy may go unexpanded (no hook
/// or poll showing its row) before the daemon writes the full body instead.
pub const TEAMS_POINTER_FALLBACK_AFTER_SECS: i64 = 3 * 60;

/// cas-1f0c: how far back the sweep looks for unexpanded pointer copies:
/// the queue's own stale TTL, so a daemon that was down for hours still
/// covers every row a hook could still show. The re-sent copy keeps the
/// row's `[cas #N … age]` line, so an old message does not read as new.
pub const TEAMS_POINTER_FALLBACK_WINDOW_SECS: i64 = cas_store::PROMPT_QUEUE_STALE_TTL_SECS;

pub(super) fn prompt_poison_sweep_due(last: Option<Instant>, now: Instant) -> bool {
    last.is_some_and(|last| now.saturating_duration_since(last) >= PROMPT_POISON_SWEEP_INTERVAL)
}

/// cas-1f0c: the full Teams copy of `queued`, framed as the queue loop frames
/// it (provenance line, reply hint, body), so the teammate turn that renders it
/// carries the `[cas #N …]` envelope and body the turn recorder matches.
pub fn teams_body_fallback_text(root: Option<&std::path::Path>, queued: &cas_store::QueuedPrompt) -> String {
    // A reference is not a first body delivery. Keep body provenance and
    // reply framing out of the wire consumed by transcript correlation.
    if queued.reference_only {
        return queued.prompt.clone();
    }
    format!(
        "{}\n{}\n{}",
        mcp().first_message_provenance(queued),
        mcp().commander_reply_framing(root, queued).unwrap_or_default().trim_end(),
        queued.prompt,
    )
}

pub fn delivery_stalled_notice(
    queued: &cas_store::QueuedPrompt,
    recipient_harness: cas_mux::SupervisorCli,
    report: Option<&cas_store::MessageDeliveryReport>,
) -> String {
    let age_secs = (chrono::Utc::now() - queued.created_at)
        .num_seconds()
        .max(0);
    let summary = queued.summary.as_deref().unwrap_or("(no summary)");
    // Commander is a paired-device recipient, not a factory harness. Keep
    // transport/read state untouched: an unanswered ask can still stall.
    let recipient_harness = if queued.target.eq_ignore_ascii_case("operator") {
        "commander"
    } else {
        recipient_harness.backend().name()
    };
    let delivery_state = report.map_or_else(
        || "delivery state unavailable".to_string(),
        |report| {
            format!(
                "stage={}, legacy_status={:?}, wake_attempt={}, wake={}",
                report.stage, report.legacy_status, report.wake_attempt, report.wake
            )
        },
    );
    format!(
        "<system-notice>Delivery confirmation missing: notification_id={}; recipient='{}'; recipient_harness={}; age_secs={}; summary='{}'; delivery_state={}. Cassy has no acknowledgement or observed rendering of this message. Check for a reply or completed action before resending. Use another channel only if the request is still pending and time-critical.</system-notice>",
        queued.id,
        queued.target,
        recipient_harness,
        age_secs,
        summary,
        delivery_state,
    )
}

pub(super) fn registered_prompt_sweep_agents(
    agents: &[cas_types::Agent],
    factory_session: &str,
) -> Vec<String> {
    agents
        .iter()
        .filter(|agent| agent.factory_session.as_deref() == Some(factory_session))
        .map(|agent| agent.name.clone())
        .collect()
}

pub(super) fn prompt_poison_sweep_targets(
    supervisor_name: &str,
    worker_names: &[String],
    registered_session_agents: &[String],
) -> std::collections::HashSet<String> {
    let mut targets = std::collections::HashSet::with_capacity(
        worker_names.len() + registered_session_agents.len() + 4,
    );
    targets.insert(supervisor_name.to_string());
    targets.insert("supervisor".to_string());
    targets.insert("all_workers".to_string());
    targets.insert(super::super::teams::DIRECTOR_AGENT_NAME.to_string());
    targets.extend(worker_names.iter().cloned());
    targets.extend(registered_session_agents.iter().cloned());
    targets
}

/// cas-913c: a supervisor attention relay is due for a still-unread message
/// once its recipient has been idle for [`IDLE_UNACKED_RELAY_AFTER`]: its
/// turn ended after the message arrived (transcript), or — with no transcript
/// — its pane has been silent that long. A recipient that is working again is
/// not idle and is left to the wake path.
// gate[W-33 watchdog]: Idle-unacked message relay
pub(in super::super) fn idle_unacked_relay_due(
    now: chrono::DateTime<chrono::Utc>,
    message_created_at: chrono::DateTime<chrono::Utc>,
    turn_completed_at: Option<chrono::DateTime<chrono::Utc>>,
    pane_silent_for: Option<std::time::Duration>,
) -> bool {
    let after = IDLE_UNACKED_RELAY_AFTER;
    let pane_quiet =
        |at_least: std::time::Duration| pane_silent_for.is_some_and(|silent| silent >= at_least);
    match turn_completed_at.filter(|completed| *completed > message_created_at) {
        Some(completed) => {
            pane_quiet(SILENCE_FOR_ACTIVE_RECIPIENT_WAKE)
                && (now - completed).to_std().is_ok_and(|idle| idle >= after)
        }
        None => {
            pane_quiet(after)
                && (now - message_created_at)
                    .to_std()
                    .is_ok_and(|age| age >= after)
        }
    }
}

/// cas-913c: how long a recipient may sit idle with a message it has not
/// acknowledged before the supervisor is told.
pub(in super::super) const IDLE_UNACKED_RELAY_AFTER: std::time::Duration =
    std::time::Duration::from_secs(5 * 60);

/// GH #894: a supervisor lifecycle relay (awaiting merge, blocked, close
/// rejected, completion, worker death) that has not reached the supervisor
/// after this long is escalated to the operator. The check rides the 60s
/// prompt sweep, so the operator hears within 10 minutes of the relay.
pub(in super::super) const RELAY_OPERATOR_ESCALATION_AFTER_SECS: i64 = 9 * 60;

/// Operator-facing summary and message for one relay the supervisor never
/// received (GH #894). Plain language: the operator reads this in Commander
/// or a desktop notification, not in a log.
pub(in super::super) fn undelivered_relay_operator_alert(
    queued: &cas_store::QueuedPrompt,
    envelope: Option<&crate::prompt_revalidation::LifecycleEnvelope>,
    supervisor_name: &str,
    supervisor_harness: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> (String, String) {
    let age_minutes = (now - queued.created_at).num_minutes().max(0);
    let subject = match envelope {
        Some(envelope) => format!(
            "{} is {}",
            envelope.task_id,
            envelope.new_status.to_string().replace('_', " ")
        ),
        None => {
            let summary = queued
                .summary
                .clone()
                .filter(|summary| !summary.trim().is_empty());
            match (&queued.origin, summary) {
                // cas-2961: a worker's own message, not a factory event.
                (Some(cas_store::QueueOrigin::RegisteredAgent { .. }), summary) => format!(
                    "{} sent \"{}\"",
                    queued.source,
                    summary.unwrap_or_else(|| "a message".to_string())
                ),
                (_, Some(summary)) => summary,
                (_, None) => "a factory event".to_string(),
            }
        }
    };
    let retry_state = if queued.processed_at.is_some() {
        "Cassy has stopped retrying it."
    } else {
        "Cassy is still retrying, but the supervisor has not taken it."
    };
    let summary = format!("Supervisor hasn't seen: {subject} ({age_minutes}m)");
    let message = format!(
        "The supervisor ({supervisor_name}, {supervisor_harness}) was told {age_minutes} minutes ago that {subject}, \
         and the message never reached it. {retry_state} Nothing waiting on that update moves until the supervisor \
         picks it up: check the supervisor pane, or handle it yourself."
    );
    (summary, message)
}

/// One operator alert raised by [`escalate_undelivered_supervisor_relays`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayOperatorAlert {
    pub relay_id: i64,
    pub alert_id: i64,
    pub summary: String,
}

/// GH #894: raise one Commander alert (`target = "operator"`, kind
/// `blocker`) for each supervisor lifecycle relay that has not reached the
/// supervisor after [`RELAY_OPERATOR_ESCALATION_AFTER_SECS`].
///
/// Waking the pane is the delivery loop's job. This covers the case where
/// that fails for any reason (busy or wedged pane, stuck submit, a harness
/// with no inbox escalation) and nobody would otherwise hear about it. Alerts
/// are durable and deduped by relay id, so a restart cannot repeat one. A
/// relay whose task has already moved on is left alone. Returns only alerts
/// created by this call.
#[cfg(any(test, feature = "test-support"))]
pub(in super::super) fn escalate_undelivered_supervisor_relays(
    cas_dir: &std::path::Path,
    queue: &dyn cas_store::PromptQueueStore,
    factory_session: &str,
    supervisor_name: &str,
    supervisor_harness: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<RelayOperatorAlert> {
    let candidates =
        undelivered_supervisor_relay_candidates(cas_dir, queue, factory_session, supervisor_name, false);
    record_undelivered_relay_alerts(
        queue,
        factory_session,
        supervisor_name,
        supervisor_harness,
        now,
        candidates,
        false,
    )
}

/// The read half of [`escalate_undelivered_supervisor_relays`]: lifecycle
/// relays past the escalation window whose task has not moved on.
// gate[W-34 watchdog]: Relay watchdog for lifecycle relays the supervisor never received
pub(in super::super) fn undelivered_supervisor_relay_candidates(
    cas_dir: &std::path::Path,
    queue: &dyn cas_store::PromptQueueStore,
    factory_session: &str,
    supervisor_name: &str,
    supervisor_draft: bool,
) -> Vec<cas_store::QueuedPrompt> {
    let candidates = match queue.undelivered_supervisor_lifecycle_relays(
        factory_session,
        &[supervisor_name, "supervisor"],
        RELAY_OPERATOR_ESCALATION_AFTER_SECS,
        supervisor_draft.then_some((COMPOSER_HOLD_DETAIL, SUPERVISOR_DRAFT_HOLD_AFTER_SECS)),
        20,
    ) {
        Ok(candidates) => candidates,
        Err(error) => {
            tracing::warn!(%error, "GH #894: failed to scan undelivered supervisor relays");
            return Vec::new();
        }
    };
    if candidates.is_empty() {
        return Vec::new();
    }
    let task_store = crate::store::open_task_store_local(cas_dir).ok();
    candidates
        .into_iter()
        // cas-2961: a worker's bare acknowledgement asks for nothing.
        .filter(|queued| !crate::supervisor_message_wakes::pure_ack(&queued.prompt))
        .filter(|queued| relay_task_still_current(task_store.as_deref(), queued))
        .collect()
}

/// Whether an undelivered relay's task still makes it worth an alert: a
/// relay whose task moved on, or is gone, is not escalated. An unreadable
/// task must not hide a lost relay.
fn relay_task_still_current(
    task_store: Option<&dyn cas_store::TaskStore>,
    queued: &cas_store::QueuedPrompt,
) -> bool {
    let envelope = crate::prompt_revalidation::parse_lifecycle_envelope(&queued.prompt);
    let (Some(envelope), Some(store)) = (envelope.as_ref(), task_store) else {
        return true;
    };
    match store.get(&envelope.task_id) {
        Ok(task) => matches!(
            crate::prompt_revalidation::revalidate_lifecycle_prompt_against_task(&queued.prompt, &task),
            crate::prompt_revalidation::LifecyclePromptDecision::Deliver
        ),
        Err(cas_store::StoreError::TaskNotFound(_)) => false,
        Err(_) => true,
    }
}

/// The escalation write's re-check of each candidate the read found
/// (cas-4491f review L5): still undelivered, and its task still current.
/// An unreadable row is kept: it must not hide a lost relay.
pub(in super::super) fn still_undelivered_relays(
    cas_dir: &std::path::Path,
    queue: &dyn cas_store::PromptQueueStore,
    candidates: Vec<cas_store::QueuedPrompt>,
) -> Vec<cas_store::QueuedPrompt> {
    let task_store = crate::store::open_task_store_local(cas_dir).ok();
    candidates
        .into_iter()
        .filter(|queued| {
            queue
                .supervisor_relay_still_undelivered(queued.id, None)
                .unwrap_or(true)
                && relay_task_still_current(task_store.as_deref(), queued)
        })
        .collect()
}

/// The write half of [`escalate_undelivered_supervisor_relays`]: one durable,
/// deduped operator alert per candidate. Returns only alerts created here.
pub(in super::super) fn record_undelivered_relay_alerts(
    queue: &dyn cas_store::PromptQueueStore,
    factory_session: &str,
    supervisor_name: &str,
    supervisor_harness: &str,
    now: chrono::DateTime<chrono::Utc>,
    candidates: Vec<cas_store::QueuedPrompt>,
    supervisor_draft: bool,
) -> Vec<RelayOperatorAlert> {
    let mut alerts = Vec::new();
    for queued in candidates {
        let held_by_draft = supervisor_draft
            && queue
                .supervisor_relay_still_undelivered(queued.id, Some(COMPOSER_HOLD_DETAIL))
                .unwrap_or(false);
        if !held_by_draft
            && queued.processed_at.is_none()
            && (now - queued.created_at).num_seconds() < RELAY_OPERATOR_ESCALATION_AFTER_SECS
        {
            continue;
        }
        // cas-2961: the alarm's wake. A worker message CAS filed as a digest
        // goes back to ordinary delivery, which wakes the idle supervisor once
        // with the whole message; the alert's dedupe keeps the alarm single.
        if let Err(error) = queue.release_stranded_supervisor_digest(queued.id) {
            tracing::warn!(prompt_id = queued.id, %error, "cas-2961: failed to release a stranded digest");
        }
        let envelope = crate::prompt_revalidation::parse_lifecycle_envelope(&queued.prompt);
        let (summary, mut message) = undelivered_relay_operator_alert(
            &queued,
            envelope.as_ref(),
            supervisor_name,
            supervisor_harness,
            now,
        );
        if held_by_draft {
            message.push_str(" An unsent draft is holding this update. Send or clear the draft in the supervisor pane.");
        } else if let Some(detail) = queue
            .message_delivery_report(queued.id)
            .ok()
            .flatten()
            .and_then(|report| report.pending_detail)
        {
            message.push_str(&format!(" Current delivery hold: {detail}."));
        }
        let payload = match serde_json::to_string(&crate::factory::OperatorReplyPayload {
            answered_ids: Vec::new(),
            schema_version: 2,
            reply_to: None,
            message,
            summary: summary.clone(),
            device_id: "*".to_string(),
            operator_label: None,
            kind: crate::factory::OperatorTurnKind::Blocker,
            options: Vec::new(),
            attachments: Vec::new(),
            reply_to_session: None,
            task_id: None,
        }) {
            Ok(payload) => payload,
            Err(error) => {
                tracing::warn!(prompt_id = queued.id, %error, "GH #894: failed to encode operator alert");
                continue;
            }
        };
        match queue.record_operator_turn(&cas_store::OperatorTurn {
            source: "relay-watchdog",
            target: "operator",
            prompt: &payload,
            factory_session: Some(factory_session),
            metadata: cas_store::OperatorTurnMetadata {
                summary: Some(summary.as_str()),
                priority: Some(cas_store::NotificationPriority::High),
                origin: Some(&cas_store::QueueOrigin::Daemon),
                kind: Some("blocker"),
                dedupe_key: Some(&format!(
                    "{}{}",
                    cas_store::RELAY_OPERATOR_ESCALATION_DEDUPE_PREFIX,
                    queued.id
                )),
                ..Default::default()
            },
        }) {
            Ok(cas_store::EnqueueOutcome::Created(alert_id)) => {
                alerts.push(RelayOperatorAlert {
                    relay_id: queued.id,
                    alert_id,
                    summary,
                });
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(
                prompt_id = queued.id,
                %error,
                "GH #894: failed to queue operator alert for an undelivered supervisor relay"
            ),
        }
    }
    alerts
}

pub(super) fn delivery_stalled_threshold_i64(configured_secs: u64) -> i64 {
    i64::try_from(configured_secs).unwrap_or(i64::MAX)
}

/// cas-b5ad: how long before the delivery deadline a stalled message's
/// sender is told at the latest.
const DELIVERY_STALLED_DEADLINE_MARGIN_SECS: i64 = 3 * 60;

/// cas-b5ad: a configured stall threshold, capped so the sender hears of an
/// unread message before the queue abandons it. The default normal threshold
/// (30 minutes) outlasted the 15-minute abandonment deadline, so a
/// supervisor's decision to a busy worker could be dropped without its
/// sender ever being told.
pub fn delivery_stalled_threshold_before_abandonment(configured_secs: u64) -> i64 {
    delivery_stalled_threshold_i64(configured_secs)
        .min(cas_store::PROMPT_RETRY_MAX_AGE_SECS - DELIVERY_STALLED_DEADLINE_MARGIN_SECS)
}

impl FactoryDaemon {
    /// The complete poison-sweep step; cadence is owned by queue delivery.
    pub(super) async fn run_prompt_poison_sweep(
        &mut self,
        queue: &dyn cas_store::PromptQueueStore,
        valid_targets: &[String],
    ) {
        self.fallback_unsurfaced_teams_pointers(queue).await;
        self.enqueue_delivery_stalled_bounces(queue);
        self.relay_idle_unacked_messages(queue);
        self.escalate_undelivered_supervisor_relays();
        // cas-7456 (GH #1302 B): an expired verification dispatch wakes the
        // supervisor instead of lapsing silently; store work, off the loop.
        let dispatch_dir = self.app.cas_dir().to_path_buf();
        self.relay_jobs.submit_write(&mut self.queue_jobs, "expired-verification-dispatches", None, move || {
            super::super::lifecycle::escalate_expired_verification_dispatches(&dispatch_dir, chrono::Utc::now());
            super::super::relay_jobs::RelayOutput::ProbeWritten
        });
        // cas-0e5bcabf: reviews that outlived the daemon image waiting on them,
        // and cas-5f88: launches whose requesting MCP exited; off the writer.
        let (launch_dir, launch_session) = (self.app.cas_dir().to_path_buf(), self.session_name.clone());
        self.relay_jobs.submit_verifier_launch_retry(&mut self.queue_jobs, move || {
            let _budget = cas_store::wait_budget::bound_waits_for(
                cas_review_facts::verdict::VERIFIER_FACTORY_STORE_BUDGET,
            );
            if let Err(error) = mcp().record_ended_reviews(&launch_dir, &launch_session) {
                tracing::warn!(%error, "ended reviews not recorded; the next sweep retries");
            }
            super::super::lifecycle::launch_unlaunched_verification_dispatches(&launch_dir, &launch_session, chrono::Utc::now());
            super::super::relay_jobs::RelayOutput::ProbeWritten
        });
        self.submit_progress_watchdog();
        // cas-786a6 (H3): the two pure-store sweeps run on the store
        // worker, off the loop.
        let cas_dir = self.app.cas_dir().to_path_buf();
        let session = self.session_name.clone();
        let targets: Vec<String> = valid_targets.to_vec();
        // gate[W-36 watchdog]: Stale prompt quarantine (poison-store sweep)
        self.relay_jobs.submit_write(&mut self.queue_jobs, "poison-store-sweep", None, move || {
            let Ok(queue) = super::super::prompt_queue_jobs::job_thread_prompt_queue(&cas_dir) else { return super::super::relay_jobs::RelayOutput::ProbeWritten; };
            let targets: Vec<&str> = targets.iter().map(String::as_str).collect();
            if let Ok(expired) = queue.abandon_ineligible_session_targets(
                &targets,
                &session,
                cas_store::PROMPT_RETRY_MAX_AGE_SECS,
            ) {
                if expired > 0 {
                    tracing::warn!(
                        expired,
                        factory_session = %session,
                        "abandoned aged prompt_queue rows for targets outside the live session"
                    );
                }
            }

            // cas-d047 (GH #69): the sweep above only covers rows tagged with
            // THIS session whose target left the roster. The item that was
            // actually delivered months late was neither — an untagged
            // (NULL-session) row addressed to a worker name that a later
            // session happened to reuse. Age is the property that makes such a
            // row undeliverable, so bound it directly and name every row that
            // gets quarantined.
            match queue.expire_stale_pending(cas_store::PROMPT_QUEUE_STALE_TTL_SECS) {
                Ok(stale) => {
                    for row in &stale {
                        tracing::warn!(
                            prompt_id = row.id,
                            source = %row.source,
                            target = %row.target,
                            created_at = %row.created_at.to_rfc3339(),
                            age_secs = (chrono::Utc::now() - row.created_at).num_seconds(),
                            factory_session = ?row.factory_session,
                            "cas-d047: quarantined stale prompt_queue item instead of delivering \
                             it — it was queued more than the staleness TTL ago and never \
                             consumed by any recipient"
                        );
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        %error,
                        "cas-d047: stale prompt_queue sweep failed; stale rows stay withheld \
                         from delivery by the selection guard"
                    );
                }
            }
            super::super::relay_jobs::RelayOutput::ProbeWritten
        });
        self.drain_relay_jobs();
    }

    /// cas-1f0c: the time fallback for a Claude Teams pointer copy. The
    /// pointer names a row whose body the CAS hooks show; when no hook or
    /// `inbox_poll` has shown it to a recipient within
    /// [`TEAMS_POINTER_FALLBACK_AFTER_SECS`] (a failed or absent hook, or a
    /// teammate turn that never reached a tool call), the daemon writes the
    /// full body to that recipient's Teams inbox once. Direct rows and each
    /// peer of a broadcast are handled alike. From the claim on, no hook drain
    /// renders the row for that recipient, and the teammate turn that carries
    /// the body records it (cas-7bfa).
    ///
    /// Only rows this daemon wrote a pointer for qualify: a non-urgent row to
    /// a Claude Teams recipient whose body a hook can show. The store claims
    /// each fallback once, durably; a failed write releases the claim so a
    /// later sweep retries. (A crash between claim and write leaves the claim
    /// held: the row is then read by `inbox_poll`, which the pointer names.)
    pub(in super::super) async fn fallback_unsurfaced_teams_pointers(
        &mut self, _queue: &dyn cas_store::PromptQueueStore,
    ) {
        use super::super::relay_jobs::{Relay, RelayOutput};
        if self.teams.is_none() { return; }
        self.drain_relay_jobs();
        let recipients = self.teams_pointer_recipients();
        let cas_dir = self.app.cas_dir().to_path_buf();
        let session = self.session_name.clone();
        let generation = self.queue_jobs.poison_jobs.generation;
        self.relay_jobs.submit_read(&mut self.queue_jobs, Relay::TeamsPointers, move || {
            RelayOutput::PointerRead { generation,
                rows: super::super::poison_sweep_jobs::read_pointers(&cas_dir, &session, &recipients) }
        });
        self.drain_relay_jobs();
    }

    fn teams_pointer_recipients(&self) -> Vec<String> {
        // GH #1231: supervisor events now carry their body in the sole PTY
        // wake (or wait for a hook). Oversized bodies already travel whole.
        // The timed Teams-pointer fallback belongs only to worker pointers;
        // treating an inline handoff as a pointer would append a second body.
        self.app.worker_names().iter()
            .filter(|name| !self.dead_workers.contains(*name))
            .filter(|name| self.app.harness_for(name) == cas_mux::SupervisorCli::Claude)
            .cloned().collect()
    }

    pub(super) fn decide_pointer_read(&mut self, generation: u64, rows: Vec<(cas_store::QueuedPrompt, String)>) {
        use super::super::poison_sweep_jobs::{PendingPointer, PointerPhase, PointerWork};
        if self.queue_jobs.poison_jobs.stopping || generation != self.queue_jobs.poison_jobs.generation { return; }
        let Some(primary) = self.teams.as_ref().map(|team| Arc::new(team.snapshot())) else { return; };
        let recipients = self.teams_pointer_recipients();
        let workers = self.app.worker_names().to_vec();
        let supervisor = self.app.supervisor_name().to_string();
        for (row, recipient) in rows {
            if !recipients.contains(&recipient) || !cas_store::fits_hook_surface(&row.prompt) { continue; }
            let key = format!("teams-fallback:{}:{recipient}", row.id);
            if self.queue_jobs.poison_jobs.pointers.contains_key(&key) { continue; }
            // Failed phases remain owned until they settle; cap admission, not retries.
            if self.queue_jobs.poison_jobs.pointers.len() >= 60 { break; }
            let pane = if recipient == "supervisor" { &supervisor } else { &recipient };
            let config_dir = (pane != &supervisor).then(|| {
                let spec = self.app.mux.effective_worker_spec(pane, None);
                super::super::delivery::recipient_config_dir(&spec)
            }).flatten();
            let source = self.inbox_source_name(&row.source, &workers, &supervisor);
            let live = self.queue_jobs.poison_jobs.epoch(pane);
            self.queue_jobs.poison_jobs.pointers.insert(key, PendingPointer {
                work: PointerWork { cas_dir: self.app.cas_dir().to_path_buf(), row,
                    inbox_target: if pane == &supervisor { "supervisor".into() } else { recipient.clone() },
                    recipient, source, primary: primary.clone(), config_dir, live },
                phase: PointerPhase::Claim, retry_at: Instant::now(),
            });
        }
    }

    /// Shutdown is outside the control loop. Cancel unsent bodies and settle
    /// claim/file/release completions before closing the shared job lanes.
    pub(in super::super) fn finish_pointer_jobs_for_shutdown(&mut self, timeout: Duration) -> bool {
        self.queue_jobs.poison_jobs.stop();
        let deadline = Instant::now() + timeout;
        while !self.queue_jobs.poison_jobs.pointers.is_empty() {
            self.drain_relay_jobs();
            if self.queue_jobs.poison_jobs.pointers.is_empty() { return true; }
            if Instant::now() >= deadline {
                tracing::warn!(pending = self.queue_jobs.poison_jobs.pointers.len(),
                    "Teams pointer phases still pending at shutdown");
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }

    pub(super) fn advance_pointer_jobs(&mut self) {
        use super::super::poison_sweep_jobs::{self as pointer, PointerPhase};
        use super::super::relay_jobs::RelayOutput;
        let pending: Vec<_> = self.queue_jobs.poison_jobs.pointers.iter()
            .filter(|(_, pending)| pending.retry_at <= Instant::now())
            .map(|(key, pending)| (key.clone(), pending.phase, pending.work.clone())).collect();
        for (key, phase, work) in pending {
            let pending_key = key.clone();
            match phase {
                PointerPhase::Claim => {
                    let job_key = format!("{key}:claim");
                    self.relay_jobs.submit_write(&mut self.queue_jobs, &job_key, None, move ||
                        RelayOutput::PointerClaimed { key: key.clone(), claimed: pointer::claim_pointer(&work) })
                }
                PointerPhase::File => {
                    let job_key = format!("{key}:file");
                    self.relay_jobs.submit_blocking_write(&mut self.queue_jobs, &job_key, move ||
                        RelayOutput::PointerFiled { key: key.clone(), delivered: pointer::file_pointer(&work) })
                }
                PointerPhase::Release => {
                    let job_key = format!("{key}:release");
                    self.relay_jobs.submit_write(&mut self.queue_jobs, &job_key, None, move ||
                        RelayOutput::PointerReleased { key: key.clone(), released: pointer::release_pointer(&work) })
                }
            };
            // A held phase refuses the duplicate key. Back off that attempt
            // too, instead of cloning every pending body on every drain.
            if let Some(pending) = self.queue_jobs.poison_jobs.pointers.get_mut(&pending_key) {
                pending.retry_at = Instant::now() + Duration::from_secs(1);
            }
        }
    }

    /// Bounce aged direct messages to their original sender. The prompt store
    /// owns the read/ack race and one-shot marker; this daemon layer adds the
    /// live recipient harness and the authoritative delivery-state context.
    pub(super) fn enqueue_delivery_stalled_bounces(&mut self, _queue: &dyn cas_store::PromptQueueStore) {
        use super::super::relay_jobs::{Relay, RelayOutput};
        self.drain_relay_jobs();
        let context = message_attention::AttentionInputs::from_daemon(self);
        let generation = self.queue_jobs.poison_jobs.generation;
        let mut harnesses = HashMap::new();
        for name in self.app.worker_names().iter().chain(std::iter::once(&self.app.supervisor_name().to_string())) {
            harnesses.insert(name.clone(), self.app.harness_for(name));
        }
        harnesses.insert("supervisor".into(), self.app.harness_for(self.app.supervisor_name()));
        let default = self.app.mux.effective_worker_spec("", None).cli;
        self.relay_jobs.submit_read(&mut self.queue_jobs, Relay::StalledBounces, move || {
            let rows = super::super::poison_sweep_jobs::read_bounces(&context, &harnesses, default);
            RelayOutput::BouncesRead { context, generation, rows }
        });
        self.drain_relay_jobs();
    }

    pub(super) fn decide_bounces(&mut self, context: message_attention::AttentionInputs, generation: u64,
        rows: Vec<super::super::poison_sweep_jobs::BounceCandidate>)
    {
        use super::super::relay_jobs::RelayOutput;
        if generation != self.queue_jobs.poison_jobs.generation
            || context != message_attention::AttentionInputs::from_daemon(self) { return; }
        let mut names: std::collections::HashSet<String> = self.app.worker_names().iter().cloned().collect();
        names.extend(rows.iter().map(|candidate| candidate.row.target.clone()));
        names.extend(self.normal_delivery_probes.values().map(|probe| probe.pane.clone()));
        names.insert("supervisor".into());
        names.insert(self.app.supervisor_name().to_string());
        self.queue_jobs.poison_jobs.prune_epochs(&names);
        let supervisor = self.app.supervisor_name().to_string();
        let unread: Vec<_> = rows.iter().filter(|candidate| !candidate.consumed && candidate.row.target.eq_ignore_ascii_case(&supervisor)
            && !mcp().is_lifecycle_wake_source(&candidate.row.source))
            .map(|candidate| candidate.row.clone()).collect();
        // gate[W-32 watchdog]: Supervisor unread backlog (supervisor_unread)
        if !unread.is_empty() {
            let cas_dir = context.cas_dir.clone();
            let live = self.queue_jobs.poison_jobs.epoch(&supervisor);
            let key = format!("supervisor-unread:{}", unread.iter().map(|row| row.id).min().unwrap());
            self.relay_jobs.submit_write(&mut self.queue_jobs, &key, None, move || {
                if live.load(Ordering::Acquire) {
                    if let Ok(queue) = crate::store::open_prompt_queue_store(&cas_dir) {
                        let unread: Vec<_> = unread.iter().filter(|row| super::super::poison_sweep_jobs::still_unread(queue.as_ref(), row) == Some(true)).collect();
                        if let Some(oldest) = unread.iter().min_by_key(|row| row.id) {
                            let outcome = super::super::lifecycle::enqueue_supervisor_unread_relay(&cas_dir, &oldest.source, oldest.id, unread.len());
                            if let super::super::lifecycle::WorkerAttentionRelayOutcome::Persisted { notification_id } = outcome {
                                tracing::warn!(target: "cas::coordination", stage = "supervisor_unread_backlog", notification_id,
                                    unread = unread.len(), oldest_message_id = oldest.id, "supervisor has unread delivered messages");
                            }
                        }
                    }
                }
                RelayOutput::ProbeWritten
            });
        }
        for candidate in rows {
            let live = self.queue_jobs.poison_jobs.epoch(&candidate.row.target);
            let key = format!("sender-bounce:{}", candidate.row.id);
            let context = context.clone();
            self.relay_jobs.submit_write(&mut self.queue_jobs, &key, None, move || {
                super::super::poison_sweep_jobs::write_bounce(&context, candidate, live);
                RelayOutput::ProbeWritten
            });
        }
    }

    /// cas-e829: tell Commander once when a relay-watchdog notice it showed is
    /// over, so its attention item retires instead of waiting for a dismissal.
    /// Broadcast the open operator notices the escalation read found
    /// resolved (cas-4491f: read off the loop with the escalation scan).
    ///
    /// Only the notices the read asked about (`asked`) can be resolved by it:
    /// one opened while the read was in flight is not in its answer, and is
    /// not resolved (cas-4491f review M1).
    pub(in super::super) fn announce_resolved_operator_notices(
        &mut self,
        asked: &[i64],
        states: Vec<cas_store::RelayAlertState>,
    ) {
        let open: std::collections::HashSet<i64> = states
            .iter()
            .filter(|state| !state.resolved)
            .map(|state| state.alert_id)
            .collect();
        let resolved: Vec<(i64, i64)> = asked
            .iter()
            .filter(|alert_id| !open.contains(alert_id))
            .filter_map(|alert_id| {
                self.open_operator_notices
                    .get(alert_id)
                    .map(|subject| (*alert_id, *subject))
            })
            .collect();
        for (alert_id, subject) in resolved {
            self.open_operator_notices.remove(&alert_id);
            self.ws_broadcast(&crate::factory::DaemonMessage::OperatorNoticeResolved {
                notification_id: alert_id,
                subject: Some(subject),
            });
        }
    }

    /// cas-913c: tell the supervisor, once per message, when a worker has sat
    /// idle for [`IDLE_UNACKED_RELAY_AFTER`] with a direct message it never
    /// read or acknowledged. Notification 3539008 sat 22 minutes on an idle
    /// worker; the sender bounce waits 30 minutes for a normal message and
    /// cannot tell an idle recipient from a busy one.
    pub(super) fn relay_idle_unacked_messages(&mut self, _queue: &dyn cas_store::PromptQueueStore) {
        use super::super::relay_jobs::{Relay, RelayOutput};
        self.drain_relay_jobs();
        let context = message_attention::AttentionInputs::from_daemon(self);
        let supervisor = self.app.supervisor_name().to_string();
        let generation = self.queue_jobs.poison_jobs.generation;
        self.relay_jobs.submit_read(&mut self.queue_jobs, Relay::IdleUnread, move || {
            let candidates = super::super::delivery_probe_jobs::read_idle_unread(&context, &supervisor);
            RelayOutput::IdleUnreadRead { candidates, generation }
        });
        self.drain_relay_jobs();
    }

    pub(super) fn decide_idle_unread_probe(&mut self, context: message_attention::AttentionInputs,
        candidates: Vec<super::super::delivery_probe_jobs::IdleCandidate>)
    {
        let current: std::collections::HashSet<_> = candidates.iter().map(|candidate| candidate.row.id).collect();
        self.queue_jobs.poison_jobs.idle_relayed.retain(|id| current.contains(id));
        for candidate in candidates {
            let row = &candidate.row;
            if self.queue_jobs.poison_jobs.idle_relayed.contains(&row.id)
                || !idle_unacked_relay_due(chrono::Utc::now(), row.created_at, candidate.completion,
                    self.pane_silent_since.get(&row.target).map(|since| since.elapsed())) { continue; }
            let key = format!("idle-check:{}", row.id);
            if self.relay_jobs.writing(&format!("idle-unacked:{}", row.id)) { continue; }
            let live = self.queue_jobs.poison_jobs.epoch(&row.target);
            let context = context.clone();
            let generation = self.queue_jobs.poison_jobs.generation;
            self.relay_jobs.submit_blocking_write(&mut self.queue_jobs, &key, move || {
                let candidate = if live.load(Ordering::Acquire) {
                    super::super::delivery_probe_jobs::validate_idle_unread(&context, candidate)
                } else { None };
                super::super::relay_jobs::RelayOutput::IdleValidated { context, generation, candidate, live }
            });
        }
    }

    /// GH #894: tell the operator about supervisor lifecycle relays that have
    /// not reached the supervisor after [`RELAY_OPERATOR_ESCALATION_AFTER_SECS`].
    /// See [`escalate_undelivered_supervisor_relays`]; this adds the desktop
    /// notification (when enabled) and the coordination log line.
    ///
    /// cas-4491f: the notice states and the candidates are read by a
    /// `RelayRead` job, and the alerts are written on the store worker; the
    /// notifications and the log line follow on the loop.
    pub(in super::super) fn escalate_undelivered_supervisor_relays(&mut self) {
        use super::super::relay_jobs::{Relay, RelayOutput};
        self.drain_relay_jobs();
        let cas_dir = self.app.cas_dir().to_path_buf();
        let session = self.session_name.clone();
        let supervisor_name = self.app.supervisor_name().to_string();
        let supervisor_draft = self.app.mux.pane_composer_dirty(&supervisor_name);
        let notice_ids: Vec<i64> = self.open_operator_notices.keys().copied().collect();
        self.relay_jobs.submit_read(&mut self.queue_jobs, Relay::Escalation, move || {
            let queue = match crate::store::open_prompt_queue_store(&cas_dir) {
                Ok(queue) => queue,
                Err(error) => {
                    tracing::warn!(%error, "GH #894: prompt queue unavailable for the relay escalation scan");
                    return RelayOutput::EscalationRead {
                        notice_ids,
                        notice_states: None,
                        candidates: Vec::new(),
                    };
                }
            };
            let notice_states = (!notice_ids.is_empty()).then(|| {
                queue
                    .relay_alert_states(&session, &notice_ids, notice_ids.len())
                    .map_err(|error| tracing::warn!(%error, "cas-e829: failed to read relay alert states"))
                    .ok()
            });
            RelayOutput::EscalationRead {
                notice_ids,
                notice_states: notice_states.flatten(),
                candidates: undelivered_supervisor_relay_candidates(
                    &cas_dir,
                    queue.as_ref(),
                    &session,
                    &supervisor_name,
                    supervisor_draft,
                ),
            }
        });
        self.drain_relay_jobs();
    }

    /// Decide on an escalation read (cas-4491f).
    pub(in super::super) fn decide_undelivered_supervisor_relays(
        &mut self,
        basis: u64,
        notice_ids: Vec<i64>,
        notice_states: Option<Vec<cas_store::RelayAlertState>>,
        candidates: Vec<cas_store::QueuedPrompt>,
    ) {
        if let Some(states) = notice_states {
            self.announce_resolved_operator_notices(&notice_ids, states);
        }
        if candidates.is_empty() {
            return;
        }
        let cas_dir = self.app.cas_dir().to_path_buf();
        let session = self.session_name.clone();
        let supervisor_name = self.app.supervisor_name().to_string();
        let harness = format!("{:?}", self.app.harness_for(&supervisor_name));
        let supervisor_draft = self.app.mux.pane_composer_dirty(&supervisor_name);
        self.relay_jobs
            .submit_write(&mut self.queue_jobs, "escalation", Some(basis), move || {
                let alerts = match crate::store::open_prompt_queue_store(&cas_dir) {
                    Ok(queue) => {
                        // Review L5: a relay delivered (or whose task moved
                        // on) since the read is not escalated; each candidate
                        // is re-checked under the write.
                        let candidates = still_undelivered_relays(&cas_dir, queue.as_ref(), candidates);
                        record_undelivered_relay_alerts(
                            queue.as_ref(),
                            &session,
                            &supervisor_name,
                            &harness,
                            chrono::Utc::now(),
                            candidates,
                            supervisor_draft,
                        )
                    }
                    Err(error) => {
                        tracing::warn!(%error, "GH #894: prompt queue unavailable for operator alerts");
                        Vec::new()
                    }
                };
                super::super::relay_jobs::RelayOutput::EscalationWritten(alerts)
            });
    }
}
