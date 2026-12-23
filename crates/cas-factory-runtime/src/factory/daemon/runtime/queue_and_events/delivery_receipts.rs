use super::{
    BUSY_RECIPIENT_RECHECK_INTERVAL,
    COMPOSER_HOLD_DETAIL,
    InboxDeferredWrite,
    NormalDeliveryProbe,
    SUPERVISOR_STARTUP_SOURCE,
    ToolCallEvidence,
    URGENT_TOOL_CALL_DETAIL,
    URGENT_TOOL_CALL_RECHECK,
    WakeDecision,
    WakeSender,
};
use crate::factory::daemon::FactoryDaemon;
use std::time::{Duration, Instant};

/// cas-366b: the `supervisor_injected` status for a pass whose transport
/// reported `Delivered`.
///
/// A pending teams-inbox row is re-offered on its cadence while the recipient
/// is busy. If our copy was still unread (`prior_copy_unread`, so the write was
/// a content-dedup no-op), or the pass only nudged (`nudge_only`), and no PTY
/// wake fired, then nothing reached the recipient on this pass. Recording `ok`
/// there made one message look delivered ~20 times on 2026-10-05. Such a pass
/// is `reoffered`. Claude startup overrides this transport status with
/// `awaiting_turn` until native evidence confirms its first turn.
///
/// cas-f7b0 (communication contract v2, P1.2): a first write whose wake the
/// gate deferred (`wake_deferred`, the recipient is busy) put the copy in the
/// inbox but woke nobody. The row stays gated until the recipient's next turn
/// boundary. Logging that pass `ok` is how 229 gated rows in one session came
/// to read as injected. It is `deferred`.
pub(in super::super) fn injection_event_status(
    prior_copy_unread: bool,
    nudge_only: bool,
    wake_deferred: bool,
    wake: cas_store::WakeAttempt,
) -> &'static str {
    if (prior_copy_unread || nudge_only) && wake != cas_store::WakeAttempt::Fired {
        "reoffered"
    } else if wake_deferred && wake != cas_store::WakeAttempt::Fired {
        "deferred"
    } else {
        "ok"
    }
}

/// Whether a `supervisor_injected` status means the body reached the
/// recipient's transport, the condition `--wait-ack` style waiters poll for.
/// A gate-deferred first write counts (cas-f7b0): the copy is in the inbox,
/// which is all those waiters require. `awaiting_turn` also proves transport,
/// while explicitly withholding startup's turn acceptance.
pub fn injection_status_reached_transport(status: &str) -> bool {
    matches!(status, "ok" | "deferred" | "awaiting_turn")
}

/// cas-d5ab (spec P2.3): the worker activity a wake-gate decline is evidence
/// of, if any.
///
/// Only an observed tool call in flight counts. A pane that has not gone quiet
/// is not evidence: a spinner redraws every second, so a worker hung on an
/// API stream or a retry loop never looks silent (review H1). An operator
/// draft, an unready pane or a taken wake slot say nothing about the worker
/// either.
pub fn gate_decline_activity(
    decision: WakeDecision,
    tool_call: ToolCallEvidence,
) -> Option<&'static str> {
    (!decision.allowed && tool_call == ToolCallEvidence::InFlight).then_some("tool call in flight")
}

/// cas-d5ab: the least spacing of gate-decline activity events per worker.
/// The stall threshold is minutes, so one event a minute keeps the detector
/// current without writing an event on every declined pass.
const GATE_ACTIVITY_MIN_INTERVAL: Duration = Duration::from_secs(60);

pub(super) const SUPERVISOR_DRAFT_HOLD_AFTER_SECS: i64 = 2 * 60;

impl FactoryDaemon {
    /// Bound both store-error retries and warnings for one nudge incident.
    /// Record a `SupervisorInjected` event for a queued prompt's delivery
    /// (external ack waiters, the activity feed). cas-786a6: the write runs
    /// on the store worker, never the loop; a busy store retries it there.
    pub(in super::super) fn record_injection_event(
        &self,
        prompt_id: i64,
        queue_source: &str,
        queue_target: &str,
        actual_target: &str,
        status: &str,
        error: Option<String>,
    ) {
        use cas_types::{Event, EventEntityType, EventType};
        // cas-e193: an identical retry of an outcome already recorded adds
        // nothing for the ack waiters or the feed. Dedupe is scoped to the
        // store it writes.
        let scope = self.app.cas_dir().to_path_buf();
        if !super::super::injection_events::should_record_injection(
            &scope,
            prompt_id,
            actual_target,
            status,
            error.as_deref(),
        ) {
            return;
        }
        let mut meta = serde_json::json!({
            "prompt_id": prompt_id,
            "queue_source": queue_source,
            "queue_target": queue_target,
            "actual_target": actual_target,
            "status": status,
        });
        if let Some(err) = error {
            meta["error"] = serde_json::Value::String(err);
        }
        let summary = format!("Injected queued prompt {prompt_id} to {actual_target} ({status})");
        let ev = Event::new(
            EventType::SupervisorInjected,
            EventEntityType::Agent,
            actual_target,
            summary,
        )
        .with_metadata(meta);
        // GH #1165: a busy store defers the audit row, never drops it.
        super::super::store_worker::submit_write("record injection", move || {
            crate::store::open_event_store(&scope)
                .map_err(|error| error.to_string())?
                .record(&ev)
                .map(drop)
                .map_err(|error| error.to_string())
        });
    }

    /// Record what a direct (non-broadcast) delivery did: its wake attempt,
    /// claim release, transport stamps, event row and probes. cas-786a6: run
    /// inline after a normal delivery, and on a later pass for an urgent
    /// inject once its payload is typed. Every write is a job.
    pub fn finish_direct_delivery(
        &mut self,
        delivery: super::super::inject_commands::DirectDelivery,
        inject_result: anyhow::Result<super::super::delivery::NudgeReport>,
    ) {
        let super::super::inject_commands::DirectDelivery {
            message_batch, message_senders,
            queued,
            pane_target,
            generation: inject_generation,
            mut wake_deferred,
            prior_copy_unread,
            nudge_only,
            renudge_granted,
            urgent_wake_probe_opened,
            delivery_started_at_utc,
        } = delivery;
        // A safety deferral is not a transport attempt. The in-flight owner
        // prevents duplicate attempts until completion, including urgent
        // settles where the operator starts a draft after the turn break.
        if renudge_granted && !inject_result.as_ref().is_ok_and(|report|
            report.outcome == cas_mux::InjectOutcome::DeferredComposerDirty)
        {
            self.reserve_renudge_attempt(queued.id);
        }
        if inject_result.as_ref().is_ok_and(|report| report.outcome == cas_mux::InjectOutcome::Delivered)
            && !wake_deferred && !message_senders.is_empty() {
            self.queue_jobs.stamp(self.app.cas_dir(),queued.id,&queued.target,
                super::super::prompt_queue_jobs::QueueStamp::DirectedWake { cas_dir: self.app.cas_dir().to_path_buf(),
                    recipient: pane_target.clone(), senders: message_senders, created_at: queued.created_at,
                    injected_at: chrono::Utc::now() });
        }
        for (member, generation) in message_batch {
            let report = inject_result.as_ref().map(|report| {
                let mut report=report.clone();
                report.wake=cas_store::WakeAttempt::NotAttempted;
                report.wake_detail=Some(format!("coalesced into supervisor wake #{}",queued.id));
                report
            }).map_err(|error| anyhow::anyhow!("{error}"));
            self.finish_direct_delivery(super::super::inject_commands::DirectDelivery {
                queued: member, pane_target: pane_target.clone(), generation,
                message_batch: Vec::new(), message_senders: Vec::new(), wake_deferred,
                prior_copy_unread, nudge_only, renudge_granted: false, urgent_wake_probe_opened: false, delivery_started_at_utc,
            },report);
        }
        let target = &queued.target;
        let claude_startup = queued.source == SUPERVISOR_STARTUP_SOURCE
            && pane_target == self.app.supervisor_name()
            && self.app.harness_for(&pane_target) == cas_mux::SupervisorCli::Claude;
        let mut success = false;
        // cas-7a01 (GH #155): persist what the wake nudge actually did
        // BEFORE branching on transport, so the record survives every
        // arm below — including the failure arms, which are exactly the
        // ones an operator debugging a silent worker needs to read.
        // Best-effort: a delivery is never failed over observability.
        self.queue_jobs
            .record_outcome(queued.id, &queued.target, inject_generation);
        if let Ok(ref report) = inject_result {
            // cas-1ba0: a configured Teams inbox may have fallen back to PTY
            // on ENOENT. Only an actual Teams copy can be held for a tool
            // boundary; never re-stamp a PTY delivery as deferred.
            wake_deferred &= report.channel == super::super::delivery::DeliveryChannel::TeamsInbox;
            self.queue_jobs.stamp(
                self.app.cas_dir(),
                queued.id,
                &queued.target,
                super::super::prompt_queue_jobs::QueueStamp::WakeAttempt {
                    attempt: report.wake,
                    detail: report.wake_detail.clone(),
                },
            );
        }
        let pass_wake = inject_result
            .as_ref()
            .map(|report| report.wake)
            .unwrap_or_default();
        let typed = inject_result.as_ref()
            .is_ok_and(|report| report.channel == super::super::delivery::DeliveryChannel::Pty);
        let inject_result = inject_result.map(|report| report.outcome);
        if !matches!(&inject_result, Ok(cas_mux::InjectOutcome::Delivered)) {
            self.queue_jobs.release_inject_claim(
                self.app.cas_dir(),
                queued.id,
                &queued.target,
            );
        }
        match inject_result {
            Ok(cas_mux::InjectOutcome::Delivered) => {
                success = true;
                // cas-f9e8 telemetry: end-to-end delivery latency
                // measured from the sender-assigned `created_at` to
                // the moment the daemon completed the inbox write.
                // This is the number the P99 SLO tracks.
                let deliver_ms =
                    (chrono::Utc::now() - queued.created_at).num_milliseconds();
                // cas-7787 (GH #160): tell the truth about what just
                // happened. This arm fires for an inbox WRITE, which
                // for a wake-deferred row is not a delivery: the row
                // keeps `transport_delivered_at` NULL and is written
                // again on every cadence tick. Labelling that
                // `stage="delivered"` (with a deliver_ms!) is why the
                // reported storms resisted diagnosis — message 7070
                // logged "delivered" 55,868 times while its row ended
                // `abandoned`, never transported. A log line that
                // contradicts the row it describes is worse than no
                // log line, so the deferred case now says so.
                if wake_deferred {
                    tracing::info!(
                        target: "cas::coordination",
                        stage = "inbox_write_pending_turn",
                        channel = "prompt_queue",
                        message_id = queued.id,
                        source = %queued.source,
                        target_agent = %pane_target,
                        written_ms = deliver_ms,
                        "prompt_queue payload written to inbox; NOT yet delivered — \
                         row stays pending until the recipient takes a turn"
                    );
                } else {
                    tracing::info!(
                        target: "cas::coordination",
                        stage = "delivered",
                        channel = "prompt_queue",
                        message_id = queued.id,
                        source = %queued.source,
                        target_agent = %pane_target,
                        deliver_ms,
                        "prompt_queue message delivered to inbox"
                    );
                }
                {
                    self.record_injection_event(
                        queued.id,
                        &queued.source,
                        &queued.target,
                        &pane_target,
                        if claude_startup && !wake_deferred { "awaiting_turn" } else { injection_event_status(
                            prior_copy_unread,
                            nudge_only,
                            wake_deferred,
                            pass_wake,
                        ) },
                        None,
                    );
                }
            }
            Ok(cas_mux::InjectOutcome::DeferredComposerDirty) => {
                tracing::info!(
                    target: "cas::coordination",
                    stage = "composer_inject_deferred",
                    message_id = queued.id,
                    target_agent = %pane_target,
                    "prompt_queue message remains durable pending a clean composer"
                );
                let detail = if self.app.mux.pane_composer_dirty(&pane_target) {
                    COMPOSER_HOLD_DETAIL
                } else if self.app.mux.pane_submit_pending(&pane_target) {
                    "composer protected: pending submit for an earlier payload"
                } else if self.app.mux.inject_pending(&pane_target) {
                    if self.urgent_injects.owners.values().any(|owner| matches!(owner,
                        super::super::inject_commands::UrgentInject::NormalRow { delivery, .. }
                            if delivery.pane_target == pane_target)) {
                        "composer protected: pending payload write completion"
                    } else {
                        "composer protected: urgent inject is still settling"
                    }
                } else {
                    "composer protected: input readiness changed during delivery; rechecking"
                };
                if detail == COMPOSER_HOLD_DETAIL {
                    self.note_supervisor_draft_hold(&queued, &pane_target);
                }
                self.queue_jobs.inline_parked.insert(queued.id, (queued.clone(), chrono::Utc::now()));
                self.queue_jobs.stamp(
                    self.app.cas_dir(),
                    queued.id,
                    &queued.target,
                    // GH #1400: nothing reached the transport. A protected
                    // draft (or a prior submit still settling) must not spend
                    // the failure budget and become terminal after 900s.
                    // Park durably; the independent relay watchdog still
                    // alerts the operator while this pane cannot accept input.
                    super::super::prompt_queue_jobs::QueueStamp::ParkBusy {
                        detail: detail.into(),
                        recheck_at: chrono::Utc::now()
                            + chrono::Duration::from_std(BUSY_RECIPIENT_RECHECK_INTERVAL).unwrap(),
                    },
                );
                {
                    self.record_injection_event(
                        queued.id,
                        &queued.source,
                        &queued.target,
                        &pane_target,
                        "deferred",
                        Some(detail.to_string()),
                    );
                }
            }
            Err(e) => {
                // cas-6257 + cas-2c5f: centralised bookkeeping via
                // classify_queued_delivery — a FAILED handoff is never
                // marked processed/transport-delivered. It is retryable
                // while the target is a live/known session member
                // (transient inbox/PTY failure, or the pane is still
                // spawning), and abandoned only when the target is not a
                // pane in this session and not a current worker/supervisor.
                // `success` stays false in the retry cases so the row is
                // left pending (processed_at not advanced). The structured
                // cas-2c5f status (pending reason / abandoned) is stamped
                // alongside so message_status stays truthful about *why* a
                // row is still pending.
                let pane_known = self.app.mux.get(&pane_target).is_some();
                // GH #1731 §1: between recycle shutdown and relaunch the name
                // is off the roster and has no pane, but its successor is
                // coming. The shutdown gate already keeps this mail; so must
                // a failed inject.
                let target_is_current =
                    self.app.worker_names().contains(&pane_target.to_string())
                        || pane_target == self.app.supervisor_name()
                        || self.pending_worker_replacements().contains(&pane_target);
                match super::super::delivery::classify_queued_delivery(
                    false,
                    pane_known,
                    target_is_current,
                ) {
                    super::super::delivery::QueuedDeliveryOutcome::MarkProcessed => {
                        // Unreachable for delivered_ok=false, but handle
                        // defensively: leave the row pending rather than
                        // falsely advancing processed_at on a failed write.
                    }
                    super::super::delivery::QueuedDeliveryOutcome::Retry => {
                        if pane_known {
                            // Pane exists — transient adapter failure;
                            // record it and leave the row pending for the
                            // next tick.
                            tracing::error!("Failed to inject to '{}': {}", pane_target, e);
                            // cas-2c5f: adapter failure leaves row pending for retry.
                            self.queue_jobs.stamp(
                                self.app.cas_dir(),
                                queued.id,
                                &queued.target,
                                super::super::prompt_queue_jobs::QueueStamp::Retry { reason: cas_store::PendingReason::AdapterRetryable, detail: (Some(&e.to_string())).map(|detail| detail.to_string()) },
                            );
                            {
                                self.record_injection_event(
                                    queued.id,
                                    &queued.source,
                                    &queued.target,
                                    &pane_target,
                                    "error",
                                    Some(e.to_string()),
                                );
                            }
                        } else {
                            // Pane missing but the target is still a current
                            // session member (mid-spawn) — bare retry.
                            // cas-2c5f: known target still spawning — retryable unavail.
                            self.queue_jobs.stamp(
                                self.app.cas_dir(),
                                queued.id,
                                &queued.target,
                                super::super::prompt_queue_jobs::QueueStamp::Retry { reason: cas_store::PendingReason::TargetUnavailable, detail: (Some("pane missing; target is current session member")).map(|detail| detail.to_string()) },
                            );
                        }
                    }
                    super::super::delivery::QueuedDeliveryOutcome::Abandon => {
                        // Pane not found and not a current worker/supervisor.
                        // Stale messages for workers from previous sessions
                        // would otherwise block the queue forever (peek_all
                        // has a limit), so consume the row and re-route its
                        // content to the supervisor.
                        tracing::warn!(
                            prompt_id = queued.id,
                            target = pane_target,
                            source = %queued.source,
                            "Abandoning queued prompt for unknown target — \
                             message will not be delivered"
                        );
                        // cas-2c5f: not transport delivery — structured stage=abandoned.
                        self.queue_jobs.stamp(
                            self.app.cas_dir(),
                            queued.id,
                            &queued.target,
                            super::super::prompt_queue_jobs::QueueStamp::Abandoned { detail: (Some(&format!(
                                "target '{pane_target}' not found in current session"
                            ))).map(|detail| detail.to_string()) },
                        );
                        // cas-ceae: terminal row — drop its clocks.
                        // cas-ac7e (GH #130): go through the helper
                        // rather than open-coding the map removals.
                        // This branch listed two of the daemon's
                        // per-row maps by hand; once a third existed
                        // (urgent_wake_probes) the copy became a leak
                        // with teeth — an abandoned urgent row whose
                        // probe survived would be resolved on the next
                        // poll and stamped transport-delivered, i.e.
                        // resurrected out of a terminal stage.
                        self.forget_row_delivery_state(queued.id);

                        // Record the drop and notify the supervisor so the
                        // message isn't silently lost.
                        {
                            self.record_injection_event(
                                queued.id,
                                &queued.source,
                                &queued.target,
                                &pane_target,
                                "abandoned",
                                Some(format!(
                                    "Target '{}' not found in current session",
                                    pane_target
                                )),
                            );
                        }

                        // Re-queue to supervisor so the message content isn't
                        // lost. The supervisor can then re-assign or re-send.
                        let notice = format!(
                            "<system-notice>\n\
                             Undelivered message from '{}' to '{}' (target not in session):\n\n\
                             {}\n\
                             </system-notice>",
                            queued.source, pane_target, &queued.prompt
                        );
                        // cas-786a6: enqueued by the store worker, off the loop.
                        let cas_dir = self.app.cas_dir().to_path_buf();
                        let supervisor = self.app.supervisor_name().to_string();
                        let session = self.session_name.clone();
                        super::super::store_worker::submit_write(
                            "re-queue undelivered message notice",
                            move || {
                                crate::store::open_prompt_queue_store(&cas_dir)
                                    .map_err(|error| error.to_string())?
                                    .enqueue_with_session(
                                        super::super::teams::DIRECTOR_AGENT_NAME,
                                        &supervisor,
                                        &notice,
                                        &session,
                                    )
                                    .map_err(|error| error.to_string())?;
                                super::super::delivery::wake_daemon_after_enqueue(&cas_dir);
                                Ok::<(), String>(())
                            },
                        );
                    }
                }
            }
        }

        if success && urgent_wake_probe_opened {
            // cas-ac7e (GH #130): the redirect is in the pane's input, but
            // nothing yet shows the pane reacted. Stamping Delivered here
            // is what made notification 7206 terminal — no redelivery, no
            // undelivered clock — while its recipient idled straight
            // through the interrupt. Hold the row pending; the probe
            // resolves it on a later poll, and the re-nudge cadence gate
            // bounds any re-interrupt to one per interval.
            self.queue_jobs.stamp(
                self.app.cas_dir(),
                queued.id,
                &queued.target,
                super::super::prompt_queue_jobs::QueueStamp::PendingReason { reason: cas_store::PendingReason::GatedNotReady, detail: (Some(
                    "urgent redirect typed into the pane; awaiting evidence the \
                     interrupt granted a turn",
                )).map(|detail| detail.to_string()) },
            );
            self.lifecycle_redelivery_attempts
                .entry(queued.id)
                .or_insert_with(std::time::Instant::now);
            tracing::info!(
                target: "cas::coordination",
                stage = "urgent_wake_probe_opened",
                channel = "prompt_queue",
                message_id = queued.id,
                target_agent = %queued.target,
                "cas-ac7e: urgent row stays pending until the pane shows it took the turn"
            );
        } else if success && wake_deferred {
            // cas-f02b (GH #101): the inbox write landed, but this row's
            // whole purpose is to WAKE the supervisor — consuming it now
            // reproduces the reported silent stall (fleet parked, signal
            // sitting in a file nobody is polling). Leave it pending so a
            // later tick, with a clean composer / quiescent pane / free
            // wake slot, can actually deliver the turn. The repeat inbox
            // write is content-deduped, so this cannot double-post.
            self.queue_jobs.stamp(
                self.app.cas_dir(),
                queued.id,
                &queued.target,
                super::super::prompt_queue_jobs::QueueStamp::PendingReason { reason: cas_store::PendingReason::GatedNotReady, detail: (Some(
                    "wake deferred — pane busy, tool call in flight, operator composing, \
                     or wake slot taken",
                )).map(|detail| detail.to_string()) },
            );
            tracing::info!(
                target: "cas::coordination",
                stage = "wake_deferred",
                channel = "prompt_queue",
                message_id = queued.id,
                target_agent = %queued.target,
                "wake deferred; row stays pending so a later poll can grant the turn"
            );
            // cas-ceae (GH #124): remember that a copy of this row's payload
            // is now sitting in the recipient's inbox. The next poll checks
            // whether the harness took it (consume) instead of blindly
            // appending another copy, and the cadence gate above starts
            // ticking from this delivery rather than from the poll after it.
            //
            // cas-ef14 (GH #139): record the pane's output byte count NOW,
            // so a later poll can tell "the recipient surfaced it" (pane
            // spoke) from "the harness merely filed it" (pane silent). The
            // entry is only created once per row — a re-observed write must
            // not restart the observation window, or a pane that never
            // speaks would look freshly-probed forever.
            let deferred_pane = if target == "supervisor" {
                self.app.supervisor_name().to_string()
            } else {
                target.to_string()
            };
            let bytes_at_write = self
                .app
                .mux
                .pane_bytes_received(&deferred_pane)
                .unwrap_or(0);
            self.inbox_deferred_writes
                .entry(queued.id)
                .or_insert_with(|| InboxDeferredWrite {
                    pane: deferred_pane,
                    bytes_at_write,
                    written_at: std::time::Instant::now(),
                    delivered_at: chrono::Utc::now(),
                });
            // GH #751: persist the successful write after the transport
            // returned. A restarted daemon must recover this row as a
            // pending handoff, not append a new Claude inbox copy.
            // cas-786a6: a QueueStamp on the writer, never the loop.
            self.queue_jobs.stamp(
                self.app.cas_dir(),
                queued.id,
                &queued.target,
                super::super::prompt_queue_jobs::QueueStamp::DeferredInbox {
                    pane_bytes: bytes_at_write,
                    // cas-1ba0: if the marker cannot be recorded, the
                    // supervisor is told once per row.
                    warn_supervisor: self.app.supervisor_name().to_string(),
                    session: self.session_name.clone(),
                    claim_token: self.queue_jobs.inject_claim_token(queued.id, &queued.target),
                },
            );
            // cas-dd2e: the Teams write completed, but the turn is still
            // owed. Keeping this reservation makes NOT_ALREADY_CONSUMED_SQL
            // hide the row from every later selection, so readiness can
            // never grant its deferred wake. Persist the held-copy marker
            // first, and release only if that write succeeds; retry dedup
            // and hook recovery continue to use it. The token-scoped release
            // cannot erase a recipient's newer receipt.
            self.lifecycle_redelivery_attempts
                .entry(queued.id)
                .or_insert_with(std::time::Instant::now);
        } else if success {
            // cas-d732: the row is consumed — its re-nudge clock is dead
            // weight now, and leaving it would leak one entry per row.
            self.forget_row_delivery_state(queued.id);
            // cas-6e76 (GH #224): a successful normal PTY write only
            // proves transport.  Preserve its output baseline after
            // retiring prior row state so this fresh watchdog probe is not
            // immediately forgotten.
            // A detached check's completion typed whole into a pane needs no
            // second wake. A Claude Teams worker got a pointer, so a lost
            // submit must still be noticed (cas-02e81c1a).
            let check_body_typed = queued.origin == Some(cas_store::QueueOrigin::Daemon)
                && queued.source == "worker-check"
                && super::super::delivery::choose_channel(
                    self.app.harness_for(&pane_target), self.teams.is_some(),
                ) == super::super::delivery::DeliveryChannel::Pty;
            if claude_startup || (!queued.urgent && !check_body_typed) {
                let normal_delivery_pane = if queued.target == "supervisor" {
                    self.app.supervisor_name().to_string()
                } else {
                    queued.target.clone()
                };
                let bytes_at_delivery = self
                    .app
                    .mux
                    .pane_bytes_received(&normal_delivery_pane)
                    .unwrap_or(0);
                self.normal_delivery_probes.insert(
                    queued.id,
                    NormalDeliveryProbe {
                        source: queued.source.clone(),
                        pane: normal_delivery_pane,
                        target: queued.target.clone(),
                        bytes_at_delivery,
                        delivered_at: std::time::Instant::now(),
                        delivered_at_utc: delivery_started_at_utc,
                        prompt: queued.prompt.clone(),
                        nudge_sent_at: None,
                        nudges: 0,
                        next_check_at: claude_startup.then(|| Instant::now() + Duration::from_secs(1)),
                        startup_pane: claude_startup.then(|| self.app.mux.get(&pane_target).unwrap().spawned_at()),
                        typed,
                    },
                );
            }
            // cas-b8ce (GH #176): reaching this arm means the delivery was
            // NOT wake-deferred and NOT awaiting an urgent wake probe — the
            // content went into the recipient's turn over Cassy's transport.
            // Record the receipt against the ADDRESSED target (the key the
            // recipient's own poll joins on), not the pane name, or the
            // supervisor's `supervisor`/pane alias split leaves the row
            // unread under the very alias that would fetch it.
            //
            // TRADE-OFF, stated deliberately: for a `TeamsInbox` recipient
            // this arm's evidence is "the inbox write landed and the wake
            // fired", not "the harness surfaced it" — so the receipt costs
            // `inbox_poll` as a recovery path if the harness silently drops
            // the copy. That is accepted for three reasons. (1) The bug this
            // pairs against is OBSERVED (rows 8210/8215/8217 and
            // 8221/8223/8225/8229/8241 re-served in full after being read,
            // acted on and replied to); the recovery it costs is
            // hypothetical. (2) Not writing the receipt here would leave the
            // reported Claude-worker case unfixed, since that is precisely
            // the channel those rows travelled. (3) The drop case keeps its
            // own, stronger safety net: `message_status` still reports the
            // row `delivered` with `confirmed_at` NULL and its undelivered
            // clock running, and cas-ef14's drained-awaiting-wake machinery
            // plus the re-nudge cadence still cover the deferred path. The
            // recipient's unread view was never the right place to hide a
            // delivery failure.
            // cas-d2a2: both stamps are QueueStamp jobs on the writer, in
            // order on this row's key. cas-2c5f: authoritative transport
            // handoff only. GH #1165: the bytes are already in the pane,
            // so the writer retries a busy store instead of losing it.
            self.queue_jobs.stamp(
                self.app.cas_dir(),
                queued.id,
                &queued.target,
                super::super::prompt_queue_jobs::QueueStamp::TransportReceipt,
            );
            self.queue_jobs.stamp(
                self.app.cas_dir(),
                queued.id,
                &queued.target,
                super::super::prompt_queue_jobs::QueueStamp::TransportDelivered,
            );
        }
    }

    /// Apply one all-workers member's inject outcome to its broadcast's
    /// tally (cas-2c5f truthful counts). cas-786a6: inline for a normal
    /// broadcast, on a later pass for an urgent member.
    pub fn tally_broadcast_member(
        &mut self,
        tally: &mut super::super::inject_commands::BroadcastTally,
        name: &str,
        claim_token: cas_store::ClaimToken,
        inject_result: anyhow::Result<cas_mux::InjectOutcome>,
    ) {
        let row = tally.queued.id;
        if !matches!(&inject_result, Ok(cas_mux::InjectOutcome::Delivered)) {
            self.queue_jobs.stamp(
                self.app.cas_dir(),
                row,
                name,
                super::super::prompt_queue_jobs::QueueStamp::ReleaseClaim { claim_token },
            );
        }
        let (source, target) = (tally.queued.source.clone(), tally.queued.target.clone());
        match inject_result {
            Ok(cas_mux::InjectOutcome::Delivered) => {
                tally.succeeded += 1;
                // cas-b8ce (GH #176): a broadcast's read state is
                // per-recipient by construction — `all_workers` is exempt
                // from every row-level ack filter (NOT_ALREADY_CONSUMED_SQL),
                // so the receipt table is the ONLY thing that can retire it
                // for a worker that already received it. Without this write,
                // one broadcast is re-served to every worker on every
                // `inbox_poll`, forever. cas-786a6: a QueueStamp.
                self.queue_jobs.stamp(
                    self.app.cas_dir(),
                    row,
                    name,
                    super::super::prompt_queue_jobs::QueueStamp::TransportReceipt,
                );
                tracing::info!("Injected to worker '{}'", name);
                self.record_injection_event(row, &source, &target, name, "ok", None);
            }
            Ok(cas_mux::InjectOutcome::DeferredComposerDirty) => {
                tally.failed += 1;
                tally.notes.push(format!("{name}: operator composer is dirty"));
                tracing::info!(
                    target: "cas::coordination",
                    stage = "composer_inject_deferred",
                    message_id = row,
                    target_agent = %name,
                    "broadcast recipient deferred before any PTY write"
                );
                self.record_injection_event(
                    row,
                    &source,
                    &target,
                    name,
                    "deferred",
                    Some("operator composer is dirty".to_string()),
                );
            }
            Err(e) => {
                tally.failed += 1;
                tally.notes.push(format!("{name}: {e}"));
                tracing::error!("Failed to inject to '{}': {}", name, e);
                self.record_injection_event(row, &source, &target, name, "error", Some(e.to_string()));
            }
        }
    }

    /// Stamp a finished broadcast's outcome. cas-786a6 (L4): a QueueStamp;
    /// GH #1165: the broadcast already reached its panes, so the writer
    /// retries a busy store rather than losing it.
    pub fn finish_broadcast(&mut self, tally: super::super::inject_commands::BroadcastTally) {
        let detail = if tally.notes.is_empty() {
            None
        } else {
            Some(tally.notes.join("; "))
        };
        // cas-99b5: a member held for its in-flight tool call still needs
        // this row, for its hook or its bounded interrupt. Keep the row open
        // and come back; members already handed it count as handed off.
        if tally.held > 0 {
            self.queue_jobs.stamp(
                self.app.cas_dir(),
                tally.queued.id,
                &tally.queued.target,
                super::super::prompt_queue_jobs::QueueStamp::ParkBusy {
                    detail: detail.unwrap_or_else(|| URGENT_TOOL_CALL_DETAIL.to_string()),
                    recheck_at: chrono::Utc::now()
                        + chrono::Duration::from_std(URGENT_TOOL_CALL_RECHECK).unwrap(),
                },
            );
            return;
        }
        self.queue_jobs.stamp(
            self.app.cas_dir(),
            tally.queued.id,
            &tally.queued.target,
            super::super::prompt_queue_jobs::QueueStamp::BroadcastOutcome {
                attempted: tally.attempted,
                succeeded: tally.succeeded,
                failed: tally.failed,
                detail: detail.clone(),
            },
        );
        if tally.succeeded == 0 {
            self.queue_jobs.stamp(
                self.app.cas_dir(),
                tally.queued.id,
                &tally.queued.target,
                super::super::prompt_queue_jobs::QueueStamp::Retry {
                    reason: cas_store::PendingReason::AdapterRetryable,
                    detail: Some(
                        detail.unwrap_or_else(|| "all_workers broadcast reached zero recipients".to_string()),
                    ),
                },
            );
        }
    }

    /// Persist a declined worker wake unless an observed open call pauses its
    /// budget, and return the row's consecutive decline count. cas-786a6
    /// (L4): the write is a QueueStamp and the count is the selection
    /// snapshot's plus this one (selection waits for the row's stamps, so
    /// the snapshot includes every earlier decline).
    pub(super) fn stamp_worker_wake_decline(
        &mut self,
        row: i64,
        recipient: &str,
        prior: Option<(u32, Option<chrono::DateTime<chrono::Utc>>)>,
        decision: WakeDecision,
        tool_call: ToolCallEvidence,
    ) -> Option<u32> {
        if tool_call == ToolCallEvidence::InFlight {
            self.queue_jobs.stamp(
                self.app.cas_dir(),
                row,
                recipient,
                super::super::prompt_queue_jobs::QueueStamp::PendingReason {
                    reason: cas_store::PendingReason::GatedNotReady,
                    detail: Some(
                        "wake budget paused while the recipient has a tool call in flight".to_string(),
                    ),
                },
            );
            return None;
        }
        self.queue_jobs.stamp(
            self.app.cas_dir(),
            row,
            recipient,
            super::super::prompt_queue_jobs::QueueStamp::WakeDecline {
                detail: decision.status_detail(),
            },
        );
        Some(prior.map_or(0, |(declines, _)| declines).saturating_add(1))
    }

    /// cas-dffe bookkeeping for a context-reset command's outcome (cas-786a6:
    /// applied when its inject finishes, which may be a later pass).
    pub(in super::super) fn finish_context_reset(
        &mut self,
        row: i64,
        target: &str,
        outcome: super::super::delivery::ContextResetDelivery,
        claim_token: Option<cas_store::ClaimToken>,
    ) {
        if let Some(claim_token) = claim_token
            && !matches!(
                outcome,
                super::super::delivery::ContextResetDelivery::Injected
                    | super::super::delivery::ContextResetDelivery::Started(_)
            )
        {
            self.queue_jobs.stamp(
                self.app.cas_dir(),
                row,
                target,
                super::super::prompt_queue_jobs::QueueStamp::ReleaseClaim { claim_token },
            );
        }
        match outcome {
            super::super::delivery::ContextResetDelivery::Injected => {
                // cas-786a6: a QueueStamp on the writer, never the loop.
                self.queue_jobs.stamp(
                    self.app.cas_dir(),
                    row,
                    target,
                    super::super::prompt_queue_jobs::QueueStamp::TransportDelivered,
                );
                self.queue_jobs.stamp(
                    self.app.cas_dir(),
                    row,
                    target,
                    super::super::prompt_queue_jobs::QueueStamp::TransportReceipt,
                );
                tracing::info!(
                    target: "cas::coordination",
                    stage = "context_reset_delivered",
                    message_id = row,
                    target_agent = %target,
                    "cas-dffe: context-reset command typed into the pane; the requester \
                     confirms the reset from the recipient's new session transcript"
                );
            }
            super::super::delivery::ContextResetDelivery::Started(ticket) => {
                tracing::warn!(
                    target: "cas::coordination",
                    message_id = row,
                    ticket = ticket.get(),
                    "a started context reset is not an outcome"
                );
            }
            super::super::delivery::ContextResetDelivery::NotReady => {
                self.queue_jobs.stamp(
                    self.app.cas_dir(),
                    row,
                    target,
                    super::super::prompt_queue_jobs::QueueStamp::PendingReason { reason: cas_store::PendingReason::GatedNotReady, detail: (Some("pane not ready for injection — context reset retries next tick")).map(|detail| detail.to_string()) },
                );
            }
            super::super::delivery::ContextResetDelivery::Unsupported { detail } => {
                // Terminal: retrying cannot make an unsupported harness
                // resettable, and leaving the row pending would wedge
                // the queue behind an impossible command.
                self.queue_jobs.stamp(
                    self.app.cas_dir(),
                    row,
                    target,
                    super::super::prompt_queue_jobs::QueueStamp::Dropped { detail: (Some(&detail)).map(|detail| detail.to_string()) },
                );
                tracing::warn!(
                    target: "cas::coordination",
                    stage = "context_reset_unsupported",
                    message_id = row,
                    target_agent = %target,
                    detail = %detail,
                    "cas-dffe: refused a context reset instead of pretending it happened"
                );
            }
            super::super::delivery::ContextResetDelivery::Failed { detail } => {
                self.queue_jobs.stamp(
                    self.app.cas_dir(),
                    row,
                    target,
                    super::super::prompt_queue_jobs::QueueStamp::Retry { reason: cas_store::PendingReason::AdapterRetryable, detail: (Some(&detail)).map(|detail| detail.to_string()) },
                );
            }
        }
    }

    pub(super) fn defer_stall_nudge_error(
        &mut self,
        id: i64,
        signature: (bool, bool, bool),
        error: impl std::fmt::Display,
    ) {
        let attempts = self.stall_nudge_gate_checks.get(&id)
            .map(|(_, _, attempts)| *attempts).unwrap_or(0).saturating_add(1);
        let delay = (5u64 << attempts.saturating_sub(1).min(6)).min(300);
        self.stall_nudge_gate_checks.insert(id,
            (Instant::now() + Duration::from_secs(delay), signature, attempts));
        // Three warnings per continuous incident; retries remain queryable in
        // debug logs. A successful check resets the incident counter.
        if attempts <= 3 {
            tracing::warn!(message_id = id, attempts, delay_secs = delay, %error,
                "stall nudge revalidation failed; deferring row");
        } else {
            tracing::debug!(message_id = id, attempts, delay_secs = delay, %error,
                "stall nudge revalidation still unavailable; warning budget spent");
        }
    }

    /// cas-d5ab (spec P2.3): record a wake-gate decline for a tool call in
    /// flight as the worker's activity, through cas-7156's per-worker
    /// recorder, so the stall detector does not call a working worker
    /// stalled. The write is a queue-job stamp, never inline on the loop.
    pub(super) fn record_gate_decline_activity(
        &mut self,
        row: i64,
        target: &str,
        decision: WakeDecision,
        tool_call: ToolCallEvidence,
        agents: &[cas_types::Agent],
    ) {
        let Some(reason) = gate_decline_activity(decision, tool_call) else {
            return;
        };
        if self
            .gate_activity_recorded_at
            .get(target)
            .is_some_and(|at| at.elapsed() < GATE_ACTIVITY_MIN_INTERVAL)
        {
            return;
        }
        let Some(worker) = agents
            .iter()
            .filter(|agent| {
                agent.name == target
                    && agent.role == cas_types::AgentRole::Worker
                    && agent.status != cas_types::AgentStatus::Shutdown
            })
            .max_by_key(|agent| agent.registered_at)
        else {
            return;
        };
        let cas_dir = self.app.cas_dir().to_path_buf();
        self.queue_jobs.stamp(
            &cas_dir,
            row,
            target,
            super::super::prompt_queue_jobs::QueueStamp::WorkerActivity {
                cas_dir: cas_dir.clone(),
                agent_id: worker.id.clone(),
                reason: reason.to_string(),
            },
        );
        self.gate_activity_recorded_at
            .insert(target.to_string(), Instant::now());
    }

    pub(super) fn note_supervisor_draft_hold(&mut self, queued: &cas_store::QueuedPrompt, pane_target: &str) {
        if pane_target != self.app.supervisor_name() {
            return;
        }
        let sender = self.wake_sender_for(queued.origin.as_ref());
        if sender == WakeSender::Operator {
            self.app.operator_draft_hold = true;
        } else if !queued.urgent
            && (chrono::Utc::now() - queued.created_at).num_seconds() >= SUPERVISOR_DRAFT_HOLD_AFTER_SECS
            && Self::row_is_supervisor_wake(&sender, pane_target, &queued.source, &queued.prompt)
        {
            self.app.wake_draft_hold = true;
        }
    }
}
