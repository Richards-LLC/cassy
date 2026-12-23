use super::{
    BUSY_RECIPIENT_RECHECK_INTERVAL,
    CLAUDE_REDELIVERY_MAX_ATTEMPTS,
    COMPOSER_HOLD_DETAIL,
    ClaudeRedelivery,
    DeferredInboxOutcome,
    LIFECYCLE_MAX_RENUDGE_ATTEMPTS,
    LifecycleRedelivery,
    LifecycleTaskRead,
    SILENCE_FOR_ACTIVE_RECIPIENT_WAKE,
    StallNudgeRead,
    SupervisorWakeClass,
    ToolCallEvidence,
    TurnAwareRetry,
    URGENT_TOOL_CALL_DETAIL,
    URGENT_TOOL_CALL_NOTICE,
    URGENT_TOOL_CALL_RECHECK,
    UrgentToolCallHold,
    WakeDecision,
    WakeOutcome,
    WakeSender,
    claude_redelivery_decision_after_turn,
    claude_turn_aware_retry_with_evidence,
    declined_wake_recheck,
    lifecycle_redelivery_decision,
    row_needs_renudge_cadence,
    run_queue_select,
    self_addressed_reminder,
    urgent_wake_is_unresolved,
    wake_retry_due_to_turn_end,
};
use super::delivery_attention::{
    prompt_poison_sweep_due,
    prompt_poison_sweep_targets,
    registered_prompt_sweep_agents,
};
use super::delivery_wakes::{
    DECLINED_WAKE_RECHECK_MAX,
    LIFECYCLE_RENUDGE_INTERVAL,
    MAX_CONSECUTIVE_WAKE_GATE_DECLINES,
    SILENCE_FOR_IDLE_RECIPIENT_WAKE,
};
use super::queue_selection::{batch_member_body, worker_recipient_shut_down};
use crate::factory::daemon::{FactoryDaemon, hooks, PendingSpawn};
use std::collections::HashMap;
use std::time::{Duration, Instant};

impl FactoryDaemon {
    fn opencode_dialog_open(&self, pane_id: &str) -> bool {
        use super::super::supervisor_commands::{opencode_dialog, screen};
        self.app.harness_for(pane_id) == cas_mux::SupervisorCli::OpenCode
            && self.app.mux.get(pane_id).is_some_and(|pane| opencode_dialog(&screen(pane)))
    }

    fn hold_for_native_input(&mut self, queued: &cas_store::QueuedPrompt) {
        self.queue_jobs.stamp(
            self.app.cas_dir(), queued.id, &queued.target,
            super::super::prompt_queue_jobs::QueueStamp::PendingReason {
                reason: cas_store::PendingReason::GatedNotReady,
                detail: Some("harness has no safe native input boundary yet".into()),
            },
        );
    }

    /// Re-offer a parked inline or composer-held row when the pane becomes input-ready
    /// or a newer turn completion arrives. No queue/store work is repeated
    /// on the 100ms busy polls; ParkBusy's existing deadline survives restart.
    fn retry_ready_inline_rows(&mut self) {
        let now = chrono::Utc::now();
        let recheck = chrono::Duration::from_std(BUSY_RECIPIENT_RECHECK_INTERVAL).unwrap();
        let ready: Vec<_> = self.queue_jobs.inline_parked.iter().filter_map(|(id, (row, declined))| {
            if row.target == "supervisor"
                && self.standby_denies(&self.wake_sender_for(row.origin.as_ref()), &row.source, &row.prompt) {
                return None;
            }
            if now - *declined >= recheck {
                return Some((*id, row.target.clone(), false)); // durable recheck is due
            }
            let pane = if row.target == "supervisor" { self.app.supervisor_name() } else { &row.target };
            if self.app.mux.pane_inject_busy(pane)
                || self.app.mux.get(pane).is_none_or(|pane| pane.is_composer_dirty()) {
                return None;
            }
            let state = self.prepared_pane_wake_state(pane);
            let turn_ended = wake_retry_due_to_turn_end(Some(*declined), self.prepared_turn_completion_after(pane, *declined));
            let typed_worker_row = row.target != "supervisor" && !row.urgent
                && super::super::delivery::choose_channel(self.app.harness_for(pane), self.teams.is_some())
                    == super::super::delivery::DeliveryChannel::TeamsInbox;
            let wake = typed_worker_row.then(|| self.turn_ended_wake(pane, state)).flatten().unwrap_or_else(|| Self::delivery_wake_decision(
                self.app.director_data(), pane, self.app.supervisor_name(),
                &self.wake_sender_for(row.origin.as_ref()), &row.source, &row.prompt, state, now,
            ));
            (turn_ended || wake.allowed).then(|| (*id, row.target.clone(), true))
        }).collect();
        for (id, target, reoffer) in ready {
            self.queue_jobs.inline_parked.remove(&id);
            if reoffer {
                self.queue_jobs.stamp(self.app.cas_dir(), id, &target,
                    super::super::prompt_queue_jobs::QueueStamp::ParkBusy {
                        detail: "recipient became input-ready; rechecking parked inline wake".into(),
                        recheck_at: now,
                    });
            }
        }
    }

    /// Process prompt queue
    pub async fn process_prompt_queue(&mut self) -> anyhow::Result<()> {
        // cas-786a6: urgent injects whose pane has settled type their payload
        // and apply their outcome; none is awaited inline.
        self.advance_urgent_injects().await;
        self.refresh_pane_quiet_samples();
        self.retry_ready_inline_rows();
        let Some(selection) = self.next_queue_selection() else {
            return Ok(());
        };
        let result = self.deliver_queue_selection(selection).await;
        // cas-d2a2 (spec §4.5): queue the settling stamp of every inject this
        // pass made; it lands after that row's other stamps.
        let cas_dir = self.app.cas_dir().to_path_buf();
        self.queue_jobs.settle_injects(&cas_dir);
        self.queue_jobs.apply_completions();
        self.forward_operator_message_updates();
        result
    }

    /// Factory loop v2 C3 (cas-d2a2): the finished `QueueSelect`, or submit
    /// the next one. On the daemon's lanes the selection lands on a later
    /// call (the job's ready flag wakes the loop); inline it lands at once.
    fn next_queue_selection(&mut self) -> Option<super::super::prompt_queue_jobs::QueueSelection> {
        let cas_dir = self.app.cas_dir().to_path_buf();
        self.queue_jobs.settle_injects(&cas_dir);
        self.queue_jobs.apply_completions();
        self.forward_operator_message_updates();
        // A live mux command still owns its physical receipt. Only orphaned
        // commands use the existing missing-outcome timeout/retry path.
        self.queue_jobs.retain_owned_injects(Instant::now(), |row| self.urgent_injects.holds_row(row));
        self.queue_jobs.expire_injects(&cas_dir, Instant::now());
        self.queue_jobs.expire_claims(&cas_dir, Instant::now());
        let raw = if self.queue_jobs.prompt_preparation.has_pending() {
            None
        } else {
            self.next_unprepared_queue_selection()
        };
        let mut preparation = std::mem::take(&mut self.queue_jobs.prompt_preparation);
        let ready = preparation.advance(
            &mut self.queue_jobs,
            raw,
            self.app.cas_dir().to_path_buf(),
            self.app.supervisor_name().to_string(),
            self.app.worker_names().to_vec(),
            Instant::now(),
        );
        self.queue_jobs.prompt_preparation = preparation;
        ready
    }

    pub(super) fn pending_worker_replacements(&self) -> std::collections::HashSet<String> {
        let mut names = self.pending_spawns.iter().filter_map(|pending| match pending {
            PendingSpawn::Named { name, .. } | PendingSpawn::Recycle { name, .. }
                | PendingSpawn::Respawn(name) => Some(name.clone()),
            _ => None,
        }).collect::<std::collections::HashSet<_>>();
        if let Some((name, ..)) = &self.spawn_task {
            names.insert(name.clone());
        }
        names.extend(self.spawn_verifications.iter()
            .filter(|(_, verification)| verification.registered_at.is_none())
            .map(|(name, _)| name.clone()));
        names
    }

    fn next_unprepared_queue_selection(
        &mut self,
    ) -> Option<super::super::prompt_queue_jobs::QueueSelection> {
        let cas_dir = self.app.cas_dir().to_path_buf();
        if let Some(selection) = self.queue_jobs.take_selection() {
            return Some(selection);
        }
        if self.queue_jobs.select_in_flight() {
            return None;
        }
        let request = super::super::prompt_queue_jobs::QueueSelectRequest {
            cas_dir,
            session_name: self.session_name.clone(),
            supervisor_name: self.app.supervisor_name().to_string(),
            supervisor_cli: self.app.harness_for(self.app.supervisor_name()),
            worker_names: self.app.worker_names().to_vec(),
            dead_workers: self.dead_workers.clone(),
            replacement_workers: self.pending_worker_replacements(),
            limit: 10,
            operator_replies: !self.ws_clients.is_empty(),
            deferred_operator_replies: self.deferred_operator_replies(),
            adopt_operator_notices: !self.shutdown.load(std::sync::atomic::Ordering::SeqCst),
        };
        self.queue_jobs
            .submit_select(request, |request, generation| {
                let selection = run_queue_select(request, generation);
                if selection.is_err() {
                    // A broken handle is reopened on the next selection.
                    super::super::prompt_queue_jobs::forget_job_thread_stores(&request.cas_dir);
                }
                selection
            });
        self.queue_jobs.apply_completions();
        self.queue_jobs.take_selection()
    }

    /// Deliver one selected batch. Store reads that used to run here on
    /// every pass (roster, retargeting, selection, claims) arrive with the
    /// selection; wake and gate decisions stay on control.
    pub(super) async fn deliver_queue_selection(
        &mut self,
        selection: super::super::prompt_queue_jobs::QueueSelection,
    ) -> anyhow::Result<()> {
        super::super::loop_watchdog::mark(super::super::loop_watchdog::Step::prompt_queue("prompt queue: roster"));
        let queue = self.queue_jobs.store(self.app.cas_dir())?;
        let super::super::prompt_queue_jobs::QueueSelection {
            generation,
            submitted_at: selection_submitted_at,
            registered_agents,
            retargeted_rows,
            shut_down_recipients,
            mut replacement_workers,
            native_agents,
            rows: prompts,
            facts: row_facts,
            operator_replies,
            supervisor_state,
        } = selection;
        replacement_workers.extend(self.pending_worker_replacements());
        if !self.app.mux.pane_composer_dirty(self.app.supervisor_name()) {
            self.app.operator_draft_hold = false;
            self.app.wake_draft_hold = false;
        }
        // Reuse the hook's message-class seam for inline operator/peer labels.
        // The roster arrived from QueueSelect; there is no loop-thread read.
        let supervisor_senders: HashMap<String, String> = registered_agents.iter()
            .filter(|agent| agent.role == cas_types::AgentRole::Supervisor)
            .map(|agent| (agent.id.clone(), agent.name.clone())).collect();
        let supervisor_aliases = vec!["supervisor".to_string(), self.app.supervisor_name().to_string()];
        tracing::trace!(target: "cas::coordination", generation, rows = prompts.len(), "delivering a QueueSelect batch");
        for id in retargeted_rows
            .into_iter()
            .chain(self.queue_jobs.take_claim_retargeted())
        {
            self.forget_row_delivery_state(id);
        }
        // Invalidate scan ownership on the stop transition, not on every
        // selection containing the same stopped worker (cas-cc89 review H).
        self.queue_jobs.poison_jobs.observe_stopped_panes(&shut_down_recipients);
        for name in &shut_down_recipients {
            self.normal_delivery_probes.retain(|_, probe| probe.pane != *name && probe.target != *name);
            self.queue_jobs.normal_probe_jobs.forget_pane(name);
            self.urgent_wake_probes.retain(|_, probe| probe.pane != *name && probe.target != *name);
        }

        // cas-45c4 (GH #102): advance every pane's quiet streak once per poll,
        // before any delivery decision reads it.
        super::super::loop_watchdog::mark(super::super::loop_watchdog::Step::prompt_queue("prompt queue: probes"));
        self.refresh_pane_quiet_samples();

        // cas-ac7e (GH #130): settle urgent wake probes before anything else
        // selects a row, so an urgent row is consumed the moment its pane
        // proves it took the turn — and never before.
        self.resolve_urgent_wake_probes();
        self.resolve_normal_delivery_probes(queue.as_ref()).await;
        super::super::loop_watchdog::mark(super::super::loop_watchdog::Step::prompt_queue("prompt queue: commander mirror"));
        if self.last_commander_mirror_scan.is_none_or(|last| last.elapsed() >= Duration::from_secs(1)) {
            self.last_commander_mirror_scan = Some(std::time::Instant::now());
            // cas-d2a2: transcript reads and mirror writes run as a job.
            let cas_dir = self.app.cas_dir().to_path_buf();
            let project_path = self.app.project_path().to_path_buf();
            let session_name = self.session_name.clone();
            let agents = registered_agents.clone();
            self.queue_jobs.submit_mirror_scan(move |state| {
                match super::super::prompt_queue_jobs::job_thread_prompt_queue(&cas_dir) {
                    Ok(queue) => super::super::commander_mirror::scan_supervisor_replies(
                        &cas_dir,
                        &project_path,
                        &session_name,
                        queue.as_ref(),
                        &agents,
                        state,
                    ),
                    Err(error) => tracing::debug!(%error, "commander mirror scan skipped: queue store unavailable"),
                }
            });
        }
        super::super::loop_watchdog::mark(super::super::loop_watchdog::Step::prompt_queue("prompt queue: operator replies"));
        self.forward_operator_replies(operator_replies);

        let registered_session_agents =
            registered_prompt_sweep_agents(&registered_agents, &self.session_name);

        // Build target list: this session's supervisor + workers + "all_workers".
        // This prevents us from consuming messages meant for a different factory
        // session running in the same project directory.
        let supervisor_name = self.app.supervisor_name().to_string();
        if let Some(supervisor) = registered_agents
            .iter()
            .filter(|agent| {
                (agent.name == supervisor_name || agent.id == supervisor_name)
                    && agent.role == cas_types::AgentRole::Supervisor
                    && agent.factory_session.as_deref() == Some(self.session_name.as_str())
            })
            .max_by_key(|agent| (agent.status == cas_types::AgentStatus::Active, agent.registered_at))
        {
            self.app.sync_supervisor_launch_from_agent(supervisor);
        }
        let worker_names = self.app.worker_names().to_vec();
        let valid_target_names = prompt_poison_sweep_targets(
            &supervisor_name,
            &worker_names,
            &registered_session_agents,
        );


        // Aged session-scoped rows for agents no longer in the roster are
        // terminal poison, not work for another tick. Fresh unknown targets
        // retain the registration grace promised by action=message. Constructors
        // seed the timer so a restarted daemon cannot sweep before its first
        // worker roster has had a full interval to populate.
        let now = Instant::now();
        super::super::loop_watchdog::mark(super::super::loop_watchdog::Step::prompt_queue("prompt queue: poison sweep"));
        if prompt_poison_sweep_due(self.last_prompt_poison_sweep, now) {
            self.last_prompt_poison_sweep = Some(now);
            self.run_prompt_poison_sweep(queue.as_ref(), &valid_target_names.iter().cloned().collect::<Vec<_>>()).await;
        }

        if !prompts.is_empty() {
            tracing::info!("Processing {} prompts from queue", prompts.len());

            // cas-f9e8 telemetry: record the wait each message spent in the
            // queue before the daemon picked it up. The gap between `now`
            // and `queued.created_at` is the queue→deliver latency, which
            // is what the P99 SLO targets. Logged at debug; enable via
            // `RUST_LOG=cas::coordination=debug`. QueueSelect already stamped
            // selected_at (cas-2c5f) in the selecting transaction.
            let now = chrono::Utc::now();
            for queued in &prompts {
                let wait_ms = (now - queued.created_at).num_milliseconds();
                tracing::debug!(
                    target: "cas::coordination",
                    stage = "daemon_pickup",
                    channel = "prompt_queue",
                    message_id = queued.id,
                    source = %queued.source,
                    target_agent = %queued.target,
                    priority = ?queued.priority,
                    wait_ms,
                    "prompt_queue message picked up by daemon"
                );
            }
        }

        // Best-effort event recording (for external tooling acks, activity feed, playback).
        // cas-f02b (GH #101): one supervisor wake per drain pass — see the
        // wake-slot comment at the decision site.
        let mut supervisor_wake_sent = false;

        self.stall_nudge_gate_checks.retain(|_, (next, _, _)| next.elapsed().as_secs() < 300);
        for selected in prompts {
            super::super::loop_watchdog::mark(super::super::loop_watchdog::Step::prompt_queue("prompt queue: row"));
            // cas-786a6 (H3): the row is decided from the QueueSelect
            // snapshot. The fresh check of review round 1, H2 (QA retarget,
            // re-read, transport claim) runs as the `ClaimForInject` job just
            // before transport, and the row is injected only on a later pass
            // once that claim came back.
            let queued = selected;
            if queued.processed_at.is_some() { continue; }
            if cas_store::project_hold::is_action_relay(&queued.prompt)
                && cas_store::project_hold::is_held(self.app.cas_dir())
            {
                self.queue_jobs.stamp(self.app.cas_dir(), queued.id, &queued.target,
                    super::super::prompt_queue_jobs::QueueStamp::ParkBusy {
                        detail: "Project hold: action relay withheld".into(),
                        recheck_at: chrono::Utc::now() + chrono::Duration::seconds(2),
                    });
                continue;
            }
            let mut facts = row_facts.get(&queued.id).cloned().unwrap_or_default();
            let batch_len = facts.message_batch.len();
            let leader_held = facts.deferred_inbox.is_some()
                || self.inbox_deferred_writes.contains_key(&queued.id);
            facts.message_batch.retain(|member| {
                !leader_held && !self.inbox_deferred_writes.contains_key(&member.id)
                    && row_facts.get(&member.id).is_none_or(|fact| fact.deferred_inbox.is_none())
            });
            if facts.message_batch.len() != batch_len {
                crate::supervisor_message_wakes::retain_batch_senders(
                    &mut facts.message_senders, &queued, &facts.message_batch,
                    self.app.supervisor_name(), &registered_agents,
                );
            }
            if !self.queue_jobs.prompt_preparation.allows_delivery(Instant::now()) {
                // Earlier injects/probes can outlive this batch's evidence.
                // Claimed rows stay owned; unclaimed rows remain selectable.
                self.queue_jobs.carry_claimed_row(queued, facts);
                continue;
            }
            // Spec §4.5 rule 2: a row whose earlier inject has not settled is
            // not delivered again, even if a selection picked it again.
            // cas-4272: a row whose terminal or delivered stamp has not landed
            // is settled already, even if the re-read still shows it pending.
            if self.queue_jobs.in_flight().holds_row(queued.id)
                // cas-786a6: an urgent inject of this row is still settling.
                || self.urgent_injects.holds_row(queued.id)
                || self.queue_jobs.row_settling(queued.id, Instant::now())
                || selection_submitted_at
                    .is_some_and(|since| self.queue_jobs.stamped_since(queued.id, since))
            {
                tracing::debug!(
                    target: "cas::coordination",
                    message_id = queued.id,
                    "row still in flight from an earlier inject; skipped this pass"
                );
                continue;
            }
            if facts.answered_blocker {
                // Keep the committed body and its delivery identity intact.
                // The answer withdraws the wake, not the readable alert.
                self.queue_jobs.stamp(
                    self.app.cas_dir(), queued.id, &queued.target,
                    super::super::prompt_queue_jobs::QueueStamp::ParkBusy {
                        detail: "answered blocker; readable without another supervisor wake".into(),
                        recheck_at: chrono::Utc::now() + chrono::Duration::minutes(1),
                    },
                );
                continue;
            }
            // cas-786a6: the roster QueueSelect read for this batch.
            let current_agents = &registered_agents;
            if worker_recipient_shut_down(&queued.target, &self.dead_workers, self.app.worker_names(), current_agents, &replacement_workers) {
                // cas-786a6 (L4): a QueueStamp on the writer.
                self.queue_jobs.stamp(
                    self.app.cas_dir(),
                    queued.id,
                    &queued.target,
                    super::super::prompt_queue_jobs::QueueStamp::CancelUnreadForShutdown {
                        session: self.session_name.clone(),
                        reason: "wake withdrawn: recipient has shut down".to_string(),
                    },
                );
                self.forget_row_delivery_state(queued.id);
                continue;
            }
            let target = &queued.target;
            // cas-d9a8: resolve the row's server-stamped sender ONCE per row.
            // Every wake question below — is this a wake signal at all, may it
            // fire now, must the row stay pending until it does — is answered
            // from this value, never from `queued.source`, which the caller
            // sets.
            let wake_sender = self.wake_sender_for(queued.origin.as_ref());
            let lifecycle_progress = (queued.target == "supervisor" || queued.target == supervisor_name)
                && Self::supervisor_wake_class(&wake_sender, &supervisor_name, &queued.source, &queued.prompt)
                    == Some(SupervisorWakeClass::LifecycleProgress);

            // cas-dffe (GH #145): a context-reset control command is not a
            // message and must never enter message routing — that is precisely
            // how `/clear` used to end up as inbox text a Claude worker read
            // and ignored. Handle it first, in its own lane: type the harness's
            // own reset command into the pane, or refuse and say why.
            if crate::factory_context_reset::is_context_reset_control(&queued.prompt) {
                let target = target.clone();
                if let Err(outcome) = self.context_reset_preflight(&target) {
                    self.finish_context_reset(queued.id, &queued.target, outcome, None);
                    continue;
                }
                let claim_token = match self.queue_jobs.claim_for_inject(
                    self.app.cas_dir(),
                    &self.session_name,
                    queued.id,
                    &queued.target,
                    &queued.target,
                ) {
                    super::super::prompt_queue_jobs::ClaimStep::Claimed(token) => token,
                    super::super::prompt_queue_jobs::ClaimStep::Waiting => {
                        self.queue_jobs.carry_claimed_row(queued.clone(), facts.clone());
                        continue;
                    }
                    super::super::prompt_queue_jobs::ClaimStep::HandedOff
                    | super::super::prompt_queue_jobs::ClaimStep::NotClaimed => continue,
                };
                match self.deliver_context_reset(&target).await {
                    super::super::delivery::ContextResetDelivery::Started(ticket) => {
                        // cas-786a6: the command is typed after the settle,
                        // on a later pass; its bookkeeping happens then.
                        self.urgent_injects.owners.insert(
                            ticket,
                            super::super::inject_commands::UrgentInject::ContextReset {
                                row: queued.id,
                                target: queued.target.clone(),
                                claim_token,
                            },
                        );
                    }
                    outcome => self.finish_context_reset(
                        queued.id,
                        &queued.target,
                        outcome,
                        Some(claim_token),
                    ),
                }
                continue;
            }

            // cas-bc8c: structured transition prompts are only actionable
            // while the state they describe is still current. Revalidate at
            // the last shared point before inbox/PTY transport, after any
            // queue delay. Ordinary free-form messages have no envelope and
            // deliberately bypass this block unchanged.
            // cas-6eab (GH #61): tags the row so an unread merge request can
            // still be retracted from the supervisor's inbox if the merge
            // lands after this delivery. `None` for every other message.
            let mut merge_request_task: Option<String> = None;
            // cas-e3be (GH #260): the target branch can move while a merge
            // request waits in the durable queue. Keep the worker's prose,
            // but replace the envelope's enqueue-time target tip with the
            // ref resolved at this pop/injection point.
            let mut prompt_with_instructions = queued.prompt.clone();
            // cas-7aca: a body re-rendered below no longer matches the stored
            // copy a wake line points at, so it is delivered whole.
            let mut body_rerendered = false;

            if let Some(ready) = facts.director_ready.as_ref() {
                if let Err(error) = ready {
                    self.queue_jobs.stamp(self.app.cas_dir(), queued.id, &queued.target,
                        super::super::prompt_queue_jobs::QueueStamp::ParkBusy {
                            detail: format!("director prompt state unavailable: {error}"),
                            recheck_at: chrono::Utc::now() + chrono::Duration::minutes(1),
                        });
                    continue;
                }
                let Ok(Some(ready)) = ready else {
                    self.queue_jobs.stamp(self.app.cas_dir(), queued.id, &queued.target,
                        super::super::prompt_queue_jobs::QueueStamp::Superseded {
                            detail: "director prompt withdrawn by live delivery check".into(),
                        });
                    self.forget_row_delivery_state(queued.id);
                    continue;
                };
                merge_request_task = ready.retract_task.clone();
                body_rerendered = super::super::delivery::parse_director_prompt(&queued.target, &queued.prompt)
                    .or_else(|| super::super::delivery::parse_merge_ready_prompt(&queued.target, &queued.prompt))
                    .is_none_or(|stored| stored.text != ready.text);
                prompt_with_instructions = ready.text.clone();
            }

            if let Some(envelope) =
                crate::prompt_revalidation::parse_merge_request_envelope(&queued.prompt)
            {
                use crate::prompt_revalidation::{
                    MergeRequestDecision, MergeRequestDelivery, merge_landed_guidance,
                    merge_request_anchor_invalidated_guidance, merge_request_delivery_decision,
                    merge_request_moot_guidance, merge_request_request_changes_guidance,
                };

                // cas-786a6 (H3): the task and the live git decision were read
                // by QueueSelect for this row (cas-6eab: against the branch the
                // REQUEST names; cas-b17c: the tip resolved live), so control
                // decides without a store or a git call.
                let (task, git) = facts.merge_request.clone().unwrap_or((
                    None,
                    crate::prompt_revalidation::MergeRequestDecision::Unverifiable,
                ));

                let (suppress_detail, guidance, summary) =
                    if let Some(reason) = facts.outcome_hold.as_ref() {
                        (Some(reason.clone()), Some(reason.clone()), "phase outcome unmet — merge withheld")
                    } else { match merge_request_delivery_decision(task.as_ref(), &envelope, &git) {
                        MergeRequestDelivery::Deliver => {
                            if let MergeRequestDecision::Pending { target_tip } = &git
                                && let Some(refreshed) =
                                    crate::prompt_revalidation::refresh_merge_request_target_tip(
                                        &queued.prompt,
                                        target_tip,
                                    )
                            {
                                body_rerendered |= refreshed != queued.prompt;
                                prompt_with_instructions = refreshed;
                            }
                            merge_request_task = Some(envelope.task_id.clone());
                            (None, None, "")
                        }
                        MergeRequestDelivery::SuppressLanded { target_tip } => (
                            Some(
                                "merge request branch tip already integrated into target"
                                    .to_string(),
                            ),
                            Some(merge_landed_guidance(
                                &envelope.task_id,
                                &envelope.branch_tip,
                                &envelope.target_branch,
                                &target_tip,
                            )),
                            "merge already landed — awaiting verdict",
                        ),
                        MergeRequestDelivery::SuppressResolved { status } => (
                            Some(format!(
                                "merge request is moot: task is {status}, not awaiting merge"
                            )),
                            Some(merge_request_moot_guidance(&envelope.task_id, status)),
                            "merge request no longer applies",
                        ),
                        MergeRequestDelivery::SuppressRequestChanges { status } => (
                            Some(
                                "merge request repeats a delivery tip declined by request_changes"
                                    .to_string(),
                            ),
                            Some(merge_request_request_changes_guidance(
                                &envelope.task_id,
                                &envelope.branch_tip,
                                status,
                            )),
                            "reviewed merge request suppressed — fresh corrective tip required",
                        ),
                        MergeRequestDelivery::SuppressInvalidatedAnchor { current_anchor } => (
                            Some("merge request delivery anchor was invalidated".to_string()),
                            Some(merge_request_anchor_invalidated_guidance(
                                &envelope.task_id,
                                &envelope.branch_tip,
                                current_anchor.as_deref(),
                            )),
                            "merge request delivery anchor no longer applies",
                        ),
                    }};

                if let (Some(detail), Some(guidance)) = (suppress_detail, guidance) {
                    tracing::info!(
                        target: "cas::coordination",
                        stage = "suppress_stale_merge_request",
                        prompt_id = queued.id,
                        task_id = %envelope.task_id,
                        detail = %detail,
                        "cas-6eab: withholding a merge request whose premise no longer holds; \
                         notifying the worker instead"
                    );
                    // cas-0147 (GH #167): a withdrawal, not idle-noise
                    // suppression. cas-786a6: one QueueStamp tells the worker
                    // and then supersedes the row; if the guidance cannot be
                    // queued the row stays pending and is decided again.
                    self.queue_jobs.stamp(
                        self.app.cas_dir(),
                        queued.id,
                        &queued.target,
                        super::super::prompt_queue_jobs::QueueStamp::SupersedeWithGuidance {
                            source: queued.source.clone(),
                            session: queued.factory_session.clone(),
                            guidance,
                            summary: summary.to_string(),
                            detail,
                        },
                    );
                    continue;
                }
            }

            if let Some(envelope) =
                crate::prompt_revalidation::parse_lifecycle_envelope(&queued.prompt)
                && let Some(task_read) = facts.lifecycle_task.clone()
            {
                use crate::prompt_revalidation::{
                    LifecyclePromptDecision, LifecycleStaleOutcome, lifecycle_stale_outcome,
                };
                // cas-7787: what counts as "the recipient got it" for a row
                // that is still in the queue. A row the daemon transported is
                // stamped `transport_delivered_at` + `processed_at` by
                // `mark_transport_delivered`, so it is no longer selectable
                // and cannot reach this check at all — every row that does is
                // by construction untransported. The one exception worth
                // honouring is an explicit `message_ack`: the recipient told
                // us it read the notification even though the delivery loop
                // never got to consume the row, and reporting that as a lost
                // relay would be a false alarm.
                let queued_row_was_transported = queued.acked_at.is_some();
                // cas-786a6 (H3): read by QueueSelect for this row.
                let decision = match task_read {
                    LifecycleTaskRead::Found(task) => crate::prompt_revalidation::revalidate_lifecycle_prompt_against_task(
                        &queued.prompt,
                        &task,
                    ),
                    // Missing state cannot prove that the task moved on.
                    LifecycleTaskRead::NotFound => LifecyclePromptDecision::Deliver,
                    LifecycleTaskRead::Unavailable(error) => {
                        tracing::warn!(
                            prompt_id = queued.id,
                            task_id = %envelope.task_id,
                            error = %error,
                            "cas-bc8c: lifecycle state unavailable; retaining prompt for delivery"
                        );
                        LifecyclePromptDecision::Deliver
                    }
                };
                // cas-7787 (GH #160): staleness decides the PAYLOAD's fate;
                // it must not also decide whether a failed delivery is worth
                // mentioning. A wake-eligible relay that expires having never
                // reached the supervisor is the exact silence this fixes.
                match lifecycle_stale_outcome(
                    &decision,
                    Self::row_is_supervisor_wake(
                    &wake_sender,
                    self.app.supervisor_name(),
                    &queued.source,
                    &queued.prompt,
                ),
                    queued_row_was_transported,
                ) {
                    LifecycleStaleOutcome::Deliver => {}
                    LifecycleStaleOutcome::SuppressDelivered { .. } => {
                        // cas-0147 (GH #167): this branch produced ALL 397
                        // `suppressed_idle` rows in the live queue and every
                        // one of them was a supervisor signal, not idle
                        // chatter. The name is now the honest one, and the
                        // detail says which task moved on — a terminal row has
                        // to be answerable for itself.
                        self.queue_jobs.stamp(
                            self.app.cas_dir(),
                            queued.id,
                            &queued.target,
                            super::super::prompt_queue_jobs::QueueStamp::Superseded { detail: (&format!(
                                "withdrawn before transport: {} left the status this \
                                 notification announces",
                                envelope.task_id
                            )).to_string() },
                        );
                        tracing::debug!(
                            prompt_id = queued.id,
                            task_id = %envelope.task_id,
                            "cas-bc8c: suppressed stale task lifecycle prompt before transport"
                        );
                        self.forget_row_delivery_state(queued.id);
                        continue;
                    }
                    LifecycleStaleOutcome::UndeliveredRelayFailure { task_id } => {
                        let notice = crate::prompt_revalidation::undelivered_relay_notice(
                            &task_id,
                            queued.summary.as_deref(),
                        );
                        // Terminate — re-writing an expired premise every
                        // cadence tick is the GH #124 storm — but terminate as
                        // a recorded FAILURE, so `worker_status` / `doctor`
                        // can name it instead of the fleet reading silence as
                        // success.
                        self.queue_jobs.stamp(
                            self.app.cas_dir(),
                            queued.id,
                            &queued.target,
                            super::super::prompt_queue_jobs::QueueStamp::UndeliveredRelay { notice },
                        );
                        tracing::error!(
                            target: "cas::coordination",
                            stage = "lifecycle_relay_undelivered",
                            channel = "prompt_queue",
                            message_id = queued.id,
                            source = %queued.source,
                            target_agent = %queued.target,
                            task_id = %task_id,
                            "cas-7787 (GH #160): a supervisor lifecycle relay expired without \
                             ever being transported — the supervisor was never told this lane \
                             was waiting on them"
                        );
                        self.forget_row_delivery_state(queued.id);
                        continue;
                    }
                }
            }

            // cas-8aee/cas-7c1a (GH #336/#756): assignment and spawn-intro
            // prompts carry a `task start` imperative. They can wait in the
            // durable queue while the task moves through InProgress,
            // AwaitingMerge, or a terminal state, so inspect live task state at
            // this final shared transport boundary instead of injecting stale
            // work. Unreadable/missing tasks fail open.
            // cas-786a6 (H3): read by QueueSelect for this row.
            if let Some((task_id, status)) = facts.assignment_stale.clone() {
                let detail = format!(
                    "withdrawn before transport: assignment for {task_id} is stale because the task is {}",
                    status
                );
                self.queue_jobs.stamp(
                    self.app.cas_dir(),
                    queued.id,
                    &queued.target,
                    super::super::prompt_queue_jobs::QueueStamp::Superseded { detail: (&detail).to_string() },
                );
                self.forget_row_delivery_state(queued.id);
                tracing::info!(
                    target: "cas::coordination",
                    stage = "suppress_terminal_assignment",
                    prompt_id = queued.id,
                    task_id = %task_id,
                    status = %status,
                    "cas-8aee: suppressed a queued assignment/start instruction for a terminal task"
                );
                continue;
            }

            // Routine alarms stay on the daemon lane until their premise and
            // pane are eligible. Cheap pane transitions bypass the probe cadence.
            if queued.kind.as_deref() == Some("worker_stall_nudge")
                && queued.origin == Some(cas_store::QueueOrigin::Daemon)
            {
                let now = Instant::now();
                let signature = (
                    self.app.mux.pane_composer_dirty(&queued.target),
                    self.app.mux.pane_ready_for_injection(&queued.target),
                    self.pane_silent_since.get(&queued.target)
                        .is_some_and(|at| at.elapsed() >= SILENCE_FOR_ACTIVE_RECIPIENT_WAKE),
                );
                // A row whose claim is out delivers on this pass: the claim
                // expires before the cadence would let the row back in.
                if !self.queue_jobs.has_claim(queued.id, &queued.target)
                    && self.stall_nudge_gate_checks.get(&queued.id)
                    .is_some_and(|(next, prior, _)| now < *next && signature == *prior) {
                    continue;
                }
                // Task validity precedes the busy hold: closed/reassigned work
                // withdraws its alarm instead of spending and parking a wake budget.
                // cas-786a6 (H3): both premise checks were read by QueueSelect;
                // a withdrawal is a QueueStamp.
                let nudge_read = facts.stall_nudge.clone().unwrap_or(StallNudgeRead {
                    stale_task: Ok(false),
                    resumed: Ok(false),
                });
                match nudge_read.stale_task {
                    Ok(true) => {
                        self.queue_jobs.stamp(
                            self.app.cas_dir(),
                            queued.id,
                            &queued.target,
                            super::super::prompt_queue_jobs::QueueStamp::Superseded {
                                detail: "worker no longer holds the stalled task".to_string(),
                            },
                        );
                        self.forget_row_delivery_state(queued.id);
                        continue;
                    }
                    Ok(false) => {}
                    Err(error) => {
                        self.defer_stall_nudge_error(queued.id, signature, &error);
                        continue;
                    }
                }
                let pane = self.prepared_pane_wake_state(&queued.target);
                if let Some(reason) = pane.veto_for_active_looking_recipient() {
                    // cas-d5ab review H1: the stall nudge's own decline is never
                    // activity, or the nudge would withdraw itself.
                    // cas-786a6 (L4): QueueStamps; the count comes from the
                    // selection snapshot.
                    self.queue_jobs.stamp(
                        self.app.cas_dir(),
                        queued.id,
                        &queued.target,
                        super::super::prompt_queue_jobs::QueueStamp::PendingReason {
                            reason: cas_store::PendingReason::GatedNotReady,
                            detail: Some(reason.to_string()),
                        },
                    );
                    let decline: anyhow::Result<Option<u32>> = Ok(self.stamp_worker_wake_decline(
                        queued.id,
                        &queued.target,
                        facts.wake_gate,
                        WakeDecision::deny(reason),
                        pane.tool_call,
                    ));
                    match decline {
                        Ok(declines) => {
                            let delay = declines.map(|n| 5u64.saturating_mul(1u64 << n.min(3))).unwrap_or(15);
                            self.stall_nudge_gate_checks.insert(queued.id, (now + Duration::from_secs(delay), signature, 0));
                            if let Some(n) = declines.filter(|n| *n >= MAX_CONSECUTIVE_WAKE_GATE_DECLINES) {
                                let claude_inbox_target = self.teams.is_some()
                                    && self.app.harness_for(&queued.target) == cas_mux::SupervisorCli::Claude
                                    && super::super::delivery::choose_channel(self.app.harness_for(&queued.target), true)
                                        == super::super::delivery::DeliveryChannel::TeamsInbox;
                                self.park_wake_starved_row(&queued, &queued.target, n, claude_inbox_target);
                            }
                        }
                        Err(error) => self.defer_stall_nudge_error(queued.id, signature, &error),
                    }
                    continue;
                }
                match nudge_read.resumed {
                    Ok(true) => {
                        self.queue_jobs.stamp(
                            self.app.cas_dir(),
                            queued.id,
                            &queued.target,
                            super::super::prompt_queue_jobs::QueueStamp::Superseded {
                                detail: "worker activity resumed while the stall nudge was held".to_string(),
                            },
                        );
                        self.forget_row_delivery_state(queued.id);
                        continue;
                    }
                    // Keep the cadence if a downstream delivery/wake declines.
                    // A successful transport removes this entry with the row.
                    Ok(false) => {
                        self.stall_nudge_gate_checks.insert(queued.id, (now + Duration::from_secs(5), signature, 0));
                    }
                    Err(error) => {
                        self.defer_stall_nudge_error(queued.id, signature, &error);
                        continue;
                    }
                }
            }

            // Resolve the queue source to a valid team member name for inbox writes.
            // The source must be a registered team member name for Claude Code to
            // accept it. The supervisor's team name is "supervisor" (not the generated
            // pane name), so we also accept the pane name and map it.
            let inbox_source =
                self.inbox_source_name(&queued.source, &worker_names, &supervisor_name);

            // cas-4a27 (GH #334): preserve the durable queue facts at the
            // last shared delivery boundary. In particular, a task brief that
            // was queued at spawn but reaches the worker after a supervisor
            // reply must read as old spawn boilerplate, not a fresh reassignment.
            let supervisor_label = (target == "supervisor" || target == self.app.supervisor_name())
                .then(|| {
                    cas_notices::provenance::inbox_lane(&queued, &supervisor_senders, &supervisor_aliases).label()
                });
            prompt_with_instructions = format!(
                "{}\n{}{}\n{}",
                cas_notices::provenance::first_message_provenance(
                    &queued
                ),
                supervisor_label.unwrap_or_default(),
                cas_notices::provenance::commander_reply_framing(Some(self.app.cas_dir()), &queued)
                .unwrap_or_default()
                .trim_end(),
                prompt_with_instructions,
            );

            // cas-ceae (GH #124 + #123): before doing anything else with a row
            // we already wrote and left pending, ask whether our copy is still
            // there — if the harness drained it, writing again appends a
            // brand-new copy (the 385x worker flood; the same defect, throttled
            // to 60s, is the supervisor's duplicated lifecycle pair).
            //
            // cas-ef14 (GH #139): the drain stops the WRITE, but only pane
            // output proves the recipient took a TURN. A drained-but-silent row
            // is neither re-written nor consumed: it stays pending and retries a
            // PTY-nudge-only wake on the cadence below.
            let mut nudge_only = false;
            // cas-366b: our earlier copy is still unread, so this pass's
            // inbox write is a content-dedup no-op.
            let mut prior_copy_unread = false;
            // cas-5c50 (GH #166): set when this pass observed the row as
            // drained-but-unsurfaced; the log line is emitted only if the
            // re-nudge cadence gate then actually grants a re-offer, so the
            // line count is O(retries) and not O(poll ticks).
            let mut announce_drain_unsurfaced = false;
            // cas-979e: a re-nudge Deliver grant, spent at transport admission.
            let mut renudge_granted = false;
            let pane_target = if target == "supervisor" {
                self.app.supervisor_name()
            } else {
                target
            };
            let claude_inbox_target = self.teams.is_some()
                && self.app.harness_for(pane_target) == cas_mux::SupervisorCli::Claude
                && super::super::delivery::choose_channel(
                    self.app.harness_for(pane_target),
                    true,
                ) == super::super::delivery::DeliveryChannel::TeamsInbox;
            // GH #1231: bounded supervisor events have one delivery path.
            // Preserve already-held legacy copies until their recovery settles.
            let batch_body = facts.message_batch.iter().fold(prompt_with_instructions.clone(), |mut body, member| {
                body.push_str(&batch_member_body(member));
                body
            });
            // cas-7aca: a Claude or Codex supervisor pane gets one wake line
            // per row (Codex: plus the snapshot) in place of non-operator,
            // non-blocker bodies, which stay readable by handle.
            let supervisor_wake = supervisor_label.is_some()
                && matches!(
                    self.app.harness_for(pane_target),
                    cas_mux::SupervisorCli::Claude | cas_mux::SupervisorCli::Codex
                )
                && !body_rerendered
                && !crate::state_snapshot::shown_whole(&queued)
                && !facts.message_batch.iter().any(crate::state_snapshot::shown_whole);
            let inline_supervisor_body = (!facts.message_senders.is_empty() || claude_inbox_target)
                && (target == "supervisor" || target == self.app.supervisor_name())
                && (wake_sender == WakeSender::Operator
                    || supervisor_wake
                    || cas_store::fits_hook_surface(&batch_body))
                && facts.deferred_inbox.is_none()
                && !self.inbox_deferred_writes.contains_key(&queued.id);
            // cas-aa152: a PTY body starts/submits harness input even when it
            // has no registered sender or exceeds the inline budget. Both
            // quiet-row and busy-turn gates must protect that delivery too.
            let supervisor_pty_delivery = pane_target == self.app.supervisor_name()
                && super::super::delivery::choose_channel(
                    self.app.harness_for(pane_target), self.teams.is_some(),
                ) == super::super::delivery::DeliveryChannel::Pty;
            // cas-786a6 (H3): the durable marker, read by QueueSelect.
            let durable_deferred_inbox = claude_inbox_target && facts.deferred_inbox.is_some();
            let deferred_inbox_recorded =
                self.inbox_deferred_writes.contains_key(&queued.id) || durable_deferred_inbox;
            // A wake decline protects the current turn, but must not make the
            // pending row wait for the full re-nudge interval once that turn
            // has ended. The timestamp is durable, so this also works after a
            // daemon restart and remains bounded by each redelivery budget.
            super::super::loop_watchdog::mark(super::super::loop_watchdog::Step::prompt_queue("prompt queue: wake gate"));
            // cas-02e81c1a: a directed Claude Teams worker row has one input,
            // typed into its pane. A Teams copy beside it is a second prompt
            // for the same id. A row that already has a copy (an earlier
            // daemon's) settles through that copy.
            let worker_pane_only = claude_inbox_target
                && pane_target != self.app.supervisor_name()
                && !queued.urgent
                && !deferred_inbox_recorded;
            let retry_at_turn_end = facts
                .wake_gate
                .and_then(|(_, last_attempt)| last_attempt)
                .and_then(|attempt| {
                    let completed_at = self.prepared_turn_completion_after(pane_target, attempt);
                    wake_retry_due_to_turn_end(Some(attempt), completed_at).then_some(())
                })
                .is_some();
            // cas-1f0c: probe for the pointer this daemon actually wrote to
            // the Claude Teams inbox, not the body the hook shows.
            let teams_inbox_text = super::super::delivery::claude_teams_inbox_text(
                &prompt_with_instructions,
                &queued.prompt,
                &inbox_source,
                queued.id,
            );
            match self.deferred_inbox_outcome_for(
                facts.deferred_inbox,
                queued.id,
                target,
                &inbox_source,
                &teams_inbox_text,
            ) {
                DeferredInboxOutcome::HarnessConsumed => {
                    self.forget_row_delivery_state(queued.id);
                    // cas-b8ce (GH #176): this arm is Cassy's strongest evidence
                    // that a NON-Cassy transport surfaced the content — the
                    // harness took our inbox copy AND the pane then produced
                    // output. Record the strong observed-wake receipt so the
                    // consumed row does not reappear in inbox_poll.
                    // cas-786a6: QueueStamps in order on the row's key.
                    self.queue_jobs.stamp(
                        self.app.cas_dir(),
                        queued.id,
                        &queued.target,
                        super::super::prompt_queue_jobs::QueueStamp::ObservedWakeReceipt,
                    );
                    self.queue_jobs.stamp(
                        self.app.cas_dir(),
                        queued.id,
                        &queued.target,
                        super::super::prompt_queue_jobs::QueueStamp::TransportDelivered,
                    );
                    tracing::info!(
                        target: "cas::coordination",
                        stage = "inbox_drained",
                        channel = "prompt_queue",
                        message_id = queued.id,
                        source = %queued.source,
                        target_agent = %target,
                        "cas-ceae/cas-ef14: harness took the inbox copy and the pane then \
                         spoke — row consumed instead of re-written"
                    );
                    continue;
                }
                DeferredInboxOutcome::StillPending => {
                    prior_copy_unread = true;
                    // Our copy is unread in the inbox: the repeat write below
                    // is a content-dedup no-op, so this pass costs nothing and
                    // still lets the pane wake fire if the recipient has since
                    // gone idle (the silent stall cas-f02b/cas-45c4 fixed). The
                    // re-nudge cadence gate immediately below bounds how often
                    // that retry may happen.
                    tracing::debug!(
                        target: "cas::coordination",
                        stage = "inbox_copy_pending",
                        prompt_id = queued.id,
                        target_agent = %target,
                        "cas-ceae: written copy is still unread — retry is dedup-guarded"
                    );
                }
                DeferredInboxOutcome::DrainedProbing => {
                    // cas-ef14: the harness filed our copy but the pane has not
                    // spoken yet and the window is still open. Writing again
                    // would duplicate; consuming would repeat the silent stall.
                    // cas-d2a2: a QueueStamp on the writer; the pass moves on.
                    let pending_detail: Option<&str> =
                        Some(
                            "inbox copy drained by the harness; awaiting evidence the recipient \
                             surfaced it as a turn",
                        );
                    self.queue_jobs.stamp(
                        self.app.cas_dir(),
                        queued.id,
                        &queued.target,
                        super::super::prompt_queue_jobs::QueueStamp::PendingReason {
                            reason: cas_store::PendingReason::GatedNotReady,
                            detail: pending_detail.map(str::to_string),
                        },
                    );
                    tracing::debug!(
                        target: "cas::coordination",
                        stage = "inbox_drain_probing",
                        prompt_id = queued.id,
                        target_agent = %target,
                        "cas-ef14: drained copy, pane still silent inside the observation window"
                    );
                    continue;
                }
                DeferredInboxOutcome::DrainedAwaitingWake => {
                    // cas-ef14 (GH #139): the harness ingested the message into
                    // its own queue and never surfaced it. This is the reported
                    // bug's exact state. Suppress the re-write (no storm) and
                    // fall through so the cadence gate and the wake decision can
                    // try a PTY nudge — the only channel that creates a turn for
                    // a Claude teammate parked at its prompt.
                    nudge_only = true;
                    // cas-5c50 (GH #166): the announcement is DEFERRED to the
                    // cadence gate below rather than emitted here. This arm is
                    // re-entered on every ~100ms poll for as long as the row
                    // stays drained-but-unsurfaced, so logging at this point
                    // describes a poll tick, not a re-nudge — and the gate
                    // immediately below usually declines the re-nudge. Message
                    // 7953 wrote 16,604 identical lines in 30 flat minutes
                    // (~9.2/s, terminated only by daemon shutdown) that way.
                    // It is emitted on the gate's `LifecycleRedelivery::Deliver`
                    // arm instead — grep `announce_drain_unsurfaced`.
                    announce_drain_unsurfaced = true;
                }
                DeferredInboxOutcome::Deliver => {}
            }

            // GH #751: Claude inbox retries use the durable per-message wake
            // budget and exponential spacing. The older lifecycle cadence is
            // intentionally left in place for lifecycle relays and other
            // harnesses, but must not govern this Claude failure path.
            let claude_redelivery_applies = claude_inbox_target && deferred_inbox_recorded;
            if claude_redelivery_applies {
                let (attempts, last_attempt) = facts.wake_gate.unwrap_or((0, None));
                // cas-913c: a declined wake waits for the busy turn to END
                // instead of spending its bounded budget on re-offers the
                // still-busy pane is certain to refuse. Three such refusals
                // used to mark the row undelivered, so a worker in a long turn
                // never got the message at all.
                // cas-5129: a busy or still-booting recipient keeps the
                // budget; only a silent long turn or an unreachable worker
                // spends it and reaches the supervisor.
                let turn_aware = if self.prepared_tool_call_evidence(pane_target) == ToolCallEvidence::InFlight {
                    TurnAwareRetry::Wait
                } else {
                    claude_turn_aware_retry_with_evidence(
                    attempts,
                    self.prepared_mid_turn(pane_target),
                    self.prepared_pane_wake_state(pane_target)
                        .silent_for
                        .is_some_and(|silent| silent >= SILENCE_FOR_IDLE_RECIPIENT_WAKE),
                    last_attempt,
                    chrono::Utc::now(),
                    self.prepared_wake_evidence(pane_target),
                    )
                };
                if retry_at_turn_end {
                    tracing::debug!(
                        target: "cas::coordination",
                        stage = "turn_end_retry",
                        message_id = queued.id,
                        target_agent = %pane_target,
                        "wake gate retry granted by the recipient's completed turn"
                    );
                }
                let decision = match turn_aware {
                    // cas-d1659: a spent budget stays parked whatever the
                    // turn state. Without this a busy recipient's recheck
                    // fell into the cooldown below, which re-labels the row
                    // and re-polls it every tick instead of waiting for the
                    // recipient's next turn.
                    _ if queued.acked_at.is_none()
                        && attempts >= CLAUDE_REDELIVERY_MAX_ATTEMPTS =>
                    {
                        ClaudeRedelivery::StopUndelivered
                    }
                    TurnAwareRetry::Wait if queued.acked_at.is_none() => ClaudeRedelivery::Cooldown,
                    TurnAwareRetry::OfferNow => claude_redelivery_decision_after_turn(
                        queued.acked_at.is_some(),
                        attempts,
                        last_attempt,
                        chrono::Utc::now(),
                        true,
                    ),
                    _ => claude_redelivery_decision_after_turn(
                        queued.acked_at.is_some(),
                        attempts,
                        last_attempt,
                        chrono::Utc::now(),
                        retry_at_turn_end,
                    ),
                };
                match decision {
                    ClaudeRedelivery::Deliver => {}
                    ClaudeRedelivery::Cooldown => {
                        // cas-d2a2: a QueueStamp on the writer; the pass moves on.
                        let pending_detail: Option<&str> =
                            Some(
                                "Claude inbox redelivery cooldown — exponential spacing protects the worker context",
                            );
                        self.queue_jobs.stamp(
                            self.app.cas_dir(),
                            queued.id,
                            &queued.target,
                            super::super::prompt_queue_jobs::QueueStamp::PendingReason {
                                reason: cas_store::PendingReason::GatedNotReady,
                                detail: pending_detail.map(str::to_string),
                            },
                        );
                        continue;
                    }
                    ClaudeRedelivery::StopAcknowledged => {
                        self.queue_jobs.stamp(
                            self.app.cas_dir(),
                            queued.id,
                            &queued.target,
                            super::super::prompt_queue_jobs::QueueStamp::Suppressed { detail: (Some("Claude inbox notification already acknowledged by the recipient")).map(|detail| detail.to_string()) },
                        );
                        self.forget_row_delivery_state(queued.id);
                        continue;
                    }
                    ClaudeRedelivery::StopUndelivered => {
                        // cas-d1659: stop waking, keep the message.
                        let pane_target = pane_target.to_string();
                        self.park_wake_starved_row(
                                    &queued,
                            &pane_target,
                            attempts,
                            true,
                        );
                        continue;
                    }
                }
            }

            // cas-d732 (GH #119): a lifecycle row is deliberately not consumed
            // until it wakes the pane (cas-f02b), so on a 100ms poll it would
            // otherwise be re-written and re-nudged ten times a second — the
            // reported storm of byte-identical blocks. Rate-limit the RETRY of
            // one unanswered transition, and stop it entirely once the
            // recipient has acknowledged the notification.
            //
            // cas-ceae (GH #124): the gate used to cover supervisor lifecycle
            // wake rows ONLY, which is precisely why the worker side stormed at
            // 10Hz while the supervisor side merely double-posted. Any row this
            // daemon has written to an inbox and left pending now carries the
            // same cadence contract: one delivery per nudge interval, ack and
            // consume terminal.
            if !claude_redelivery_applies
                && !retry_at_turn_end
                && row_needs_renudge_cadence(
                    Self::row_is_supervisor_wake(
                        &wake_sender,
                        self.app.supervisor_name(),
                        &queued.source,
                        &queued.prompt,
                    ),
                    deferred_inbox_recorded,
                    urgent_wake_is_unresolved(
                        queued.urgent,
                        self.lifecycle_redelivery_attempts.contains_key(&queued.id),
                    ),
                )
            {
                match lifecycle_redelivery_decision(
                    queued.acked_at.is_some(),
                    self.lifecycle_redelivery_attempts.get(&queued.id).copied(),
                    std::time::Instant::now(),
                    LIFECYCLE_RENUDGE_INTERVAL,
                    self.lifecycle_redelivery_counts
                        .get(&queued.id)
                        .copied()
                        .unwrap_or(0),
                ) {
                    LifecycleRedelivery::Deliver => {
                        // cas-5c50 (GH #166): a real re-offer is happening, so
                        // now the cas-ef14 line describes something that
                        // actually occurred. Bounded by construction — the gate
                        // grants at most one Deliver per
                        // LIFECYCLE_RENUDGE_INTERVAL and at most
                        // LIFECYCLE_MAX_RENUDGE_ATTEMPTS of them in total.
                        if announce_drain_unsurfaced {
                            tracing::info!(
                                target: "cas::coordination",
                                stage = "inbox_drain_unsurfaced",
                                channel = "prompt_queue",
                                message_id = queued.id,
                                source = %queued.source,
                                target_agent = %target,
                                attempt = self
                                    .lifecycle_redelivery_counts
                                    .get(&queued.id)
                                    .copied()
                                    .unwrap_or(0)
                                    + 1,
                                max_attempts = LIFECYCLE_MAX_RENUDGE_ATTEMPTS,
                                "cas-ef14: harness filed the inbox copy without taking a turn — \
                                 retrying as a pane nudge"
                            );
                        }
                        // cas-6e355: inline supervisor rows have not reached
                        // any transport yet. Reserve their cadence only after
                        // the wake gate allows the body-bearing PTY attempt.
                        // cas-979e: a single-target row's first pass only
                        // submits its claim; reserving here put the pass that
                        // injects into Cooldown, every interval, forever.
                        if !inline_supervisor_body || queued.urgent {
                            if target == "all_workers" {
                                self.reserve_renudge_attempt(queued.id);
                            } else {
                                renudge_granted = true;
                            }
                        }
                    }
                    LifecycleRedelivery::Cooldown => {
                        // GatedNotReady: withheld by policy, not a failed
                        // attempt — it must not burn the row's retry budget.
                        // cas-d2a2: a QueueStamp on the writer; the pass moves on.
                        let pending_detail: Option<&str> =
                            // cas-9e81: cas-ceae widened this cadence from
                            // supervisor lifecycle rows to ANY row already
                            // written to an inbox, but the operator-facing
                            // detail kept cas-d732's lifecycle-only wording —
                            // so a plain assignment message reported itself as
                            // gated by a "lifecycle" cooldown it had nothing
                            // to do with. Same rule, honest label.
                            Some(
                                "re-nudge cooldown — this row was already delivered this interval",
                            );
                        self.queue_jobs.stamp(
                            self.app.cas_dir(),
                            queued.id,
                            &queued.target,
                            super::super::prompt_queue_jobs::QueueStamp::PendingReason {
                                reason: cas_store::PendingReason::GatedNotReady,
                                detail: pending_detail.map(str::to_string),
                            },
                        );
                        tracing::debug!(
                            target: "cas::coordination",
                            stage = "lifecycle_renudge_cooldown",
                            prompt_id = queued.id,
                            source = %queued.source,
                            "cas-d732: held back a repeat delivery of an unanswered lifecycle row"
                        );
                        continue;
                    }
                    LifecycleRedelivery::StopAcknowledged => {
                        self.queue_jobs.stamp(
                            self.app.cas_dir(),
                            queued.id,
                            &queued.target,
                            super::super::prompt_queue_jobs::QueueStamp::Suppressed { detail: (Some("lifecycle notification already acknowledged by the recipient")).map(|detail| detail.to_string()) },
                        );
                        self.forget_row_delivery_state(queued.id);
                        tracing::info!(
                            target: "cas::coordination",
                            stage = "lifecycle_redelivery_stopped",
                            prompt_id = queued.id,
                            source = %queued.source,
                            "cas-d732: stopped redelivering an acknowledged lifecycle transition"
                        );
                        continue;
                    }
                    LifecycleRedelivery::StopUndelivered => {
                        if self_addressed_reminder(&queued) {
                            let pane = pane_target.to_string();
                            self.park_wake_starved_row(
                                &queued, &pane, LIFECYCLE_MAX_RENUDGE_ATTEMPTS, false,
                            );
                            continue;
                        }
                        // cas-af23 / GH #1241: the earlier premise checks are
                        // the only authority to withdraw an obsolete task
                        // message. A spent wake budget says nothing about the
                        // task; keep its body available to hooks and inbox_poll.
                        // Preserve the dedicated worker-death failure report.
                        // gate[W-35 watchdog]: Undelivered worker-death notice
                        if Self::row_is_supervisor_wake(
                            &wake_sender,
                            self.app.supervisor_name(),
                            &queued.source,
                            &queued.prompt,
                        ) && let Some(envelope) =
                            crate::prompt_revalidation::parse_worker_died_envelope(&queued.prompt)
                        {
                            let notice = crate::prompt_revalidation::undelivered_worker_died_notice(
                                &envelope.worker_name,
                            );
                            self.queue_jobs.stamp(
                                self.app.cas_dir(),
                                queued.id,
                                &queued.target,
                                super::super::prompt_queue_jobs::QueueStamp::UndeliveredRelay { notice },
                            );
                        } else {
                            // Stop re-nudging; a live or unknown premise stays
                            // queued for the recipient's next turn.
                            let pane_target = pane_target.to_string();
                            self.park_wake_starved_row(
                                &queued,
                                &pane_target,
                                LIFECYCLE_MAX_RENUDGE_ATTEMPTS,
                                false,
                            );
                            continue;
                        }
                        self.forget_row_delivery_state(queued.id);
                        tracing::error!(
                            target: "cas::coordination",
                            stage = "lifecycle_relay_undelivered",
                            channel = "prompt_queue",
                            message_id = queued.id,
                            source = %queued.source,
                            target_agent = %queued.target,
                            attempts = LIFECYCLE_MAX_RENUDGE_ATTEMPTS,
                            "bounded wake retries exhausted without a recipient turn; row was \
                             terminally flagged instead of waiting forever for pane silence"
                        );
                        continue;
                    }
                }
            }

            // Suppress messages from workers that have been shut down or crashed.
            // These workers are no longer in the session and their messages (especially
            // idle notifications) would just add noise to the supervisor context.
            if self.is_dead_worker_source(&queued.source) {
                tracing::debug!(
                    prompt_id = queued.id,
                    source = %queued.source,
                    target = %queued.target,
                    "Dropping message from dead worker"
                );
                // cas-2c5f: not transport delivery — structured stage=dropped.
                self.queue_jobs.stamp(
                    self.app.cas_dir(),
                    queued.id,
                    &queued.target,
                    super::super::prompt_queue_jobs::QueueStamp::Dropped { detail: (Some("source worker is dead/shut down")).map(|detail| detail.to_string()) },
                );
                continue;
            }

            // Dedup idle-like messages from the same worker (max 1 per 5 minutes).
            // Workers often send repeated "standing by", "ready", "idle" messages
            // that flood the supervisor context without adding information.
            // Urgent (interrupt-and-redirect) messages are never deduped — the
            // supervisor sent them precisely to break the recipient's turn.
            if !queued.urgent && Self::is_idle_message(&queued.prompt) {
                let now = std::time::Instant::now();
                let dominated = self
                    .last_idle_message_times
                    .get(&queued.source)
                    .is_some_and(|last| {
                        now.duration_since(*last) < std::time::Duration::from_secs(300)
                    });
                if dominated {
                    tracing::debug!(
                        prompt_id = queued.id,
                        source = %queued.source,
                        "Suppressing duplicate idle message (rate-limited to 5min)"
                    );
                    // cas-2c5f: not transport delivery — structured stage=suppressed.
                    self.queue_jobs.stamp(
                        self.app.cas_dir(),
                        queued.id,
                        &queued.target,
                        super::super::prompt_queue_jobs::QueueStamp::Suppressed { detail: (Some("duplicate idle message rate-limited (5min)")).map(|detail| detail.to_string()) },
                    );
                    continue;
                }
                self.last_idle_message_times
                    .insert(queued.source.clone(), now);
            }

            if (inline_supervisor_body || supervisor_pty_delivery) && !queued.urgent
                && !Self::row_is_supervisor_wake(
                    &wake_sender, self.app.supervisor_name(), &queued.source, &queued.prompt,
                )
            {
                // FYI is read on the recipient's
                // next tool/turn boundary. Park it out of daemon selection so
                // a full batch of quiet rows cannot starve later action rows.
                self.queue_jobs.stamp(
                    self.app.cas_dir(), queued.id, &queued.target,
                    super::super::prompt_queue_jobs::QueueStamp::ParkBusy {
                        detail: "quiet supervisor event; awaiting the recipient's next hook or inbox_poll".into(),
                        recheck_at: chrono::Utc::now() + chrono::Duration::minutes(1),
                    },
                );
                continue;
            }

            // Skip PTY injection for native extension agents that use plain PTY mode —
            // they poll the queue and deliver messages via their own extension API.
            //
            // cas-7210 AC4: this used to be a bare `continue` — the row stayed
            // `processed_at IS NULL` (correctly, since this daemon isn't the
            // one delivering it) but left no forensic trail explaining why, so
            // `message_status` on such a row looked identical to a message
            // stuck for an unknown/unexplained reason. Record the (accurate,
            // non-blocking) reason so the distinction is visible without
            // changing the retry/ownership semantics at all.
            if target != "all_workers" && native_agents.contains(target.as_str()) {
                // cas-d2a2: a QueueStamp on the writer; the pass moves on.
                let pending_detail: Option<&str> =
                    Some("native extension agent — delivered via its own polling API, not daemon PTY/inbox");
                self.queue_jobs.stamp(
                    self.app.cas_dir(),
                    queued.id,
                    &queued.target,
                    super::super::prompt_queue_jobs::QueueStamp::PendingReason {
                        reason: cas_store::PendingReason::AwaitingDelivery,
                        detail: pending_detail.map(str::to_string),
                    },
                );
                continue;
            }

            // Gate PTY injection on pane readiness: harnesses flush the PTY input
            // buffer during startup, so text written before readline initialization
            // is silently lost. Wait for output + a grace period before injecting.
            //
            // The gate applies to any PTY-delivered recipient. Originally this was
            // `self.teams.is_none()` (everyone PTY-delivered in a non-teams factory).
            // cas-b68a note b adds the missing case: a Codex recipient is PTY-delivered
            // even under a Claude teams supervisor, and its *first* message was being
            // dropped because the gate was skipped whenever `teams.is_some()`.
            //
            // cas-c931: an urgent message always takes the PTY interrupt-and-redirect
            // path (even for a Claude recipient under teams), so it needs a ready pane
            // too. `all_workers` is not a single pane, so harness/readiness can't be
            // resolved for it — it keeps the original `teams.is_none()` semantics
            // exactly (the per-worker loop below resolves each worker, urgent included,
            // individually). Claude inbox writes need no gate (plain file write).
            {
                let pane_target = if target == "supervisor" {
                    self.app.supervisor_name()
                } else {
                    target.as_str()
                };
                let pty_delivered = self.teams.is_none()
                    || (target != "all_workers"
                        && (queued.urgent
                            || super::super::delivery::requires_pty_readiness_gate(
                                self.app.harness_for(pane_target),
                                true,
                            )));
                // Operator and lifecycle input keep their native readiness checks.
                // An OpenCode dialog intercepts every PTY send, regardless of sender.
                if ((wake_sender == WakeSender::Operator || lifecycle_progress)
                    && !self.native_input_ready(pane_target))
                    || (pty_delivered && self.opencode_dialog_open(pane_target))
                {
                    self.hold_for_native_input(&queued);
                    continue;
                }
                if pty_delivered && !self.app.mux.pane_ready_for_injection(pane_target) {
                    // Readiness is a precondition, not a failed delivery
                    // attempt: the daemon has not touched the transport yet.
                    // Keep the forensic reason without consuming the bounded
                    // retry budget or starting its age clock.
                    // cas-d2a2: a QueueStamp on the writer; the pass moves on.
                    let pending_detail: Option<&str> =
                        Some("pane not ready for injection");
                    self.queue_jobs.stamp(
                        self.app.cas_dir(),
                        queued.id,
                        &queued.target,
                        super::super::prompt_queue_jobs::QueueStamp::PendingReason {
                            reason: cas_store::PendingReason::GatedNotReady,
                            detail: pending_detail.map(str::to_string),
                        },
                    );
                    continue;
                }
                // GH #2128, cas-6527: a Codex or agy worker's first wake can arrive before its Cassy MCP
                // server has listed its tools, so `task` and `coordination` do not exist
                // yet. Hold the row until the worker's server reports it listed them.
                if self.worker_awaits_cassy_tools(pane_target) {
                    self.queue_jobs.stamp(
                        self.app.cas_dir(),
                        queued.id,
                        &queued.target,
                        super::super::prompt_queue_jobs::QueueStamp::PendingReason {
                            reason: cas_store::PendingReason::GatedNotReady,
                            detail: Some(format!(
                                "the worker's Cassy tools are not listed yet; a launch that never lists is released {} minutes after it started, while a worker that listed and then lost its MCP connection stays held until MCP recovers. Check the worker's MCP configuration with `cas factory doctor`",
                                crate::factory_tools_ready::LISTING_DEADLINE.as_secs() / 60,
                            )),
                        },
                    );
                    continue;
                }
            }


            // cas-ac97 (GH #1153): wall-clock floor for the normal delivery
            // watchdog's transcript evidence, taken before any byte is typed so
            // the turn the delivery starts can never predate it.
            let delivery_started_at_utc = chrono::Utc::now();
            // cas-f02b: set when this row is a supervisor wake that did not
            // actually wake the pane this pass — see the stamp guard below.
            let mut wake_deferred = false;
            if target == "all_workers" {
                // cas-2c5f: truthful broadcast outcomes — never stamp full
                // Delivered on any_success. Count intended/succeeded/failed.
                let workers: Vec<String> = self
                    .app
                    .worker_names()
                    .iter()
                    .filter(|name| {
                        // Skip native extension agents (they self-serve via extension polling).
                        !native_agents.contains(name.as_str())
                            && !worker_recipient_shut_down(name, &self.dead_workers,
                                self.app.worker_names(), &current_agents, &replacement_workers)
                    })
                    .cloned()
                    .collect();
                tracing::info!("all_workers target, workers: {:?}", workers);
                // Hold before taking any claims so this broadcast can still reach every recipient.
                if workers.iter().any(|name| self.opencode_dialog_open(name)) {
                    self.hold_for_native_input(&queued);
                    continue;
                }
                let attempted = workers.len() as u32;
                if attempted == 0 {
                    self.queue_jobs.stamp(
                        self.app.cas_dir(),
                        queued.id,
                        &queued.target,
                        super::super::prompt_queue_jobs::QueueStamp::BroadcastOutcome { attempted: 0, succeeded: 0, failed: 0, detail: (Some("no non-native workers for all_workers broadcast")).map(|detail| detail.to_string()) },
                    );
                    self.queue_jobs.stamp(
                        self.app.cas_dir(),
                        queued.id,
                        &queued.target,
                        super::super::prompt_queue_jobs::QueueStamp::Retry { reason: cas_store::PendingReason::TargetUnavailable, detail: (Some("all_workers broadcast has no non-native recipients")).map(|detail| detail.to_string()) },
                    );
                    continue;
                }
                // cas-786a6: the tally outlives this pass while urgent
                // members settle; it is finished when the last one reports.
                // cas-786a6 (H3): every member's claim is taken by a
                // `ClaimForInject` job first; the broadcast injects on the
                // pass where all of them have come back.
                let mut claims_back = true;
                for name in &workers {
                    if queued.urgent && !self.app.mux.pane_ready_for_injection(name) {
                        continue;
                    }
                    claims_back &= self.queue_jobs.claim_resolved(
                        self.app.cas_dir(),
                        &self.session_name,
                        queued.id,
                        name,
                        &queued.target,
                    );
                }
                if !claims_back {
                    self.queue_jobs.carry_claimed_row(queued.clone(), facts.clone());
                    continue;
                }
                let mut tally =
                    super::super::inject_commands::BroadcastTally::new(queued.clone(), attempted);
                for name in &workers {
                    // For urgent broadcasts, skip workers whose pane isn't ready
                    // yet — count as failed for this tick (not full delivery).
                    if queued.urgent && !self.app.mux.pane_ready_for_injection(name) {
                        tally.failed += 1;
                        tally.notes.push(format!("{name}: pane not ready"));
                        continue;
                    }
                    // GH #2128: the broadcast waits for a Codex or agy worker's tools like a wake does.
                    if self.worker_awaits_cassy_tools(name) {
                        tally.failed += 1;
                        tally.notes.push(format!("{name}: Cassy tools not listed yet"));
                        continue;
                    }
                    // The claim is taken just before the handoff, as before C3;
                    // its token lets the release drop only this claim.
                    let claim_token = match self.queue_jobs.claim_for_inject(
                        self.app.cas_dir(),
                        &self.session_name,
                        queued.id,
                        name,
                        &queued.target,
                    ) {
                        super::super::prompt_queue_jobs::ClaimStep::Claimed(token) => token,
                        // The worker already has it: delivered earlier, or
                        // taken by its hook or poll.
                        super::super::prompt_queue_jobs::ClaimStep::HandedOff => {
                            tally.succeeded += 1;
                            continue;
                        }
                        // Review M2: a bare claim is not a delivery.
                        super::super::prompt_queue_jobs::ClaimStep::NotClaimed => {
                            tally.failed += 1;
                            tally.notes.push(format!("{name}: transport claim held; not handed off"));
                            continue;
                        }
                        // A member whose pane just became ready: next pass.
                        super::super::prompt_queue_jobs::ClaimStep::Waiting => {
                            tally.failed += 1;
                            tally.notes.push(format!("{name}: transport claim pending"));
                            continue;
                        }
                    };
                    // cas-922d: the cas-73f7 in-flight hold, per member. The
                    // released claim lets this worker's hook surface the
                    // broadcast when its call ends; cas-99b5: the row stays
                    // open for it (see `finish_broadcast`).
                    let hold = self.urgent_tool_call_hold(&queued, name);
                    if hold == Some(UrgentToolCallHold::Wait) {
                        self.queue_jobs.stamp(self.app.cas_dir(), queued.id, name,
                            super::super::prompt_queue_jobs::QueueStamp::ReleaseClaim { claim_token });
                        tally.held += 1;
                        tally.notes.push(format!("{name}: {URGENT_TOOL_CALL_DETAIL}"));
                        continue;
                    }
                    tracing::info!(stage = "prompt_inject_attempt", message_id = queued.id,
                        target_agent = %name, "Attempting prompt injection to '{}': {}", name,
                        queued.prompt.chars().take(50).collect::<String>());
                    super::super::loop_watchdog::mark(super::super::loop_watchdog::Step::prompt_queue("prompt queue: transport"));
                    let inject_result: anyhow::Result<cas_mux::InjectOutcome> = if queued.urgent
                        || super::super::delivery::choose_channel(self.app.harness_for(name), self.teams.is_some())
                            == super::super::delivery::DeliveryChannel::Pty {
                        // cas-ab80: urgent Codex recipients still need the shared
                        // `Message from <sender>:` framing (same contract as
                        // normal `deliver_to_worker`); Claude/Grok stay bare.
                        let harness = self.app.harness_for(name);
                        let member_prompt = if hold == Some(UrgentToolCallHold::Interrupt) {
                            format!("{URGENT_TOOL_CALL_NOTICE}{prompt_with_instructions}")
                        } else {
                            prompt_with_instructions.clone()
                        };
                        let payload = super::super::delivery::prepare_pty_machine_delivery(
                            self.app.cas_dir(),
                            name,
                            harness,
                            &inbox_source,
                            &member_prompt,
                            Some(queued.id),
                        );
                        let settle = self.urgent_settle_duration(name);
                        let started = if queued.urgent {
                            self.app.mux.begin_interrupt_and_inject(name, &payload, settle, true).await
                        } else {
                            self.app.mux.begin_inject(name, &payload)
                        };
                        match started {
                            Ok(cas_mux::InjectStart::Started(ticket)) => {
                                self.urgent_injects.owners.insert(
                                    ticket,
                                    super::super::inject_commands::UrgentInject::BroadcastMember {
                                        row: queued.id,
                                        worker: name.clone(),
                                        claim_token,
                                    },
                                );
                                tally.pending += 1;
                                continue;
                            }
                            Ok(cas_mux::InjectStart::Deferred) => {
                                Ok(cas_mux::InjectOutcome::DeferredComposerDirty)
                            }
                            Err(error) => Err(error.into()),
                        }
                    } else {
                        // Recipient-aware routing (cas-b68a): each worker may run a
                        // different harness, so resolve per-worker inside the loop.
                        // color=None: peer/supervisor senders; team manager resolves
                        // configured color from the sender's team record.
                        self.deliver_queued_to_worker(
                            name,
                            &inbox_source,
                            &prompt_with_instructions,
                            queued.summary.as_deref(),
                            queued.id,
                            &queued.prompt,
                        )
                        .await
                    };
                    self.tally_broadcast_member(&mut tally, name, claim_token, inject_result);
                }
                if tally.pending == 0 {
                    self.finish_broadcast(tally);
                } else {
                    self.urgent_injects.broadcasts.insert(queued.id, tally);
                }
                // Do not fall through to mark_transport_delivered — outcome already stamped.
                continue;
            } else {
                // Resolve the pane name for diagnostics / event records. Delivery
                // itself (channel selection + name normalisation) is handled by the
                // recipient-aware helper (cas-b68a).
                // Owned (not `&str` borrowed from `self.app`): cas-4208's
                // `interrupt_and_inject` now takes `&mut self.app.mux` to
                // actively drain during its quiescence poll, so this name
                // must not keep `self.app` immutably borrowed across that
                // call.
                let pane_target = if target == "supervisor" {
                    self.app.supervisor_name().to_string()
                } else {
                    target.clone()
                };
                // cas-d2a2 (spec §4.5 rule 2; review round 1, H2): the claim is
                // taken here, just before the handoff, as before C3. It is the
                // fresh check: not claimed means a hook/poll, or an earlier
                // handoff that keeps its claim, holds the row. From here the
                // row is in flight, holding the claim's token, until its
                // stamps land.
                // cas-786a6 (H3): two phases. The claim is taken by a
                // `ClaimForInject` job on the writer (QA retarget, re-read,
                // compare-and-set claim); this pass submits it and moves on,
                // and the row's next pass injects once the claim came back.
                // Resolve every claim before taking any token. Taking the leader
                // first would drop its carry while member jobs are still pending.
                if !facts.message_batch.is_empty() {
                    let mut ready=self.queue_jobs.claim_resolved(self.app.cas_dir(),&self.session_name,
                        queued.id,&queued.target,&queued.target);
                    for member in &facts.message_batch {
                        ready &= self.queue_jobs.claim_resolved(self.app.cas_dir(),&self.session_name,
                            member.id,&member.target,&member.target);
                    }
                    if !ready {
                        self.queue_jobs.carry_claimed_row(queued.clone(),facts.clone());
                        continue;
                    }
                }
                let claim_token = match self.queue_jobs.claim_for_inject(
                    self.app.cas_dir(),
                    &self.session_name,
                    queued.id,
                    &queued.target,
                    &queued.target,
                ) {
                    super::super::prompt_queue_jobs::ClaimStep::Claimed(token) => token,
                    super::super::prompt_queue_jobs::ClaimStep::Waiting => {
                        // A claimed row is not selectable again; its next
                        // pass comes from the carry once the claim is back.
                        self.queue_jobs.carry_claimed_row(queued.clone(), facts.clone());
                        continue;
                    }
                    super::super::prompt_queue_jobs::ClaimStep::HandedOff
                    | super::super::prompt_queue_jobs::ClaimStep::NotClaimed => {
                        for member in &facts.message_batch {
                            self.queue_jobs.cancel_unadmitted_claim(self.app.cas_dir(),member.id,&member.target);
                        }
                        continue;
                    },
                };
                let mut batch_claims = Vec::new();
                let mut waiting_for_batch = false;
                for member in &facts.message_batch {
                    match self.queue_jobs.claim_for_inject(self.app.cas_dir(), &self.session_name,
                        member.id, &member.target, &member.target) {
                        super::super::prompt_queue_jobs::ClaimStep::Claimed(token) => batch_claims.push((member.clone(),token)),
                        super::super::prompt_queue_jobs::ClaimStep::Waiting => waiting_for_batch = true,
                        super::super::prompt_queue_jobs::ClaimStep::HandedOff | super::super::prompt_queue_jobs::ClaimStep::NotClaimed => {},
                    }
                }
                if waiting_for_batch {
                    self.queue_jobs.carry_claimed_row(queued.clone(), facts.clone());
                    continue;
                }
                let standby_denied = !queued.urgent && pane_target == self.app.supervisor_name()
                    && self.standby_denies(&wake_sender, &queued.source, &queued.prompt);
                let normal_wake = if !queued.urgent {
                    let is_supervisor_target = pane_target == self.app.supervisor_name();
                    // cas-45c4: every recipient's pane is sampled now — the
                    // worker path needs the same turn evidence the supervisor
                    // wake introduced (cas-f02b).
                    let pane_state = self.prepared_pane_wake_state(&pane_target);
                    // cas-f02b: at most one supervisor wake per drain pass. The
                    // supervisor is the single convergence point for every
                    // worker's lifecycle traffic, so an epic drain can park
                    // several tasks in the same tick; without this the pane
                    // would take a burst of back-to-back injects. The rows that
                    // lose the race stay pending and wake on later ticks.
                    let wake_slot_available = !supervisor_wake_sent;
                    // cas-9e81: keep the REASON, not just the verdict — it is
                    // persisted as the row's wake_attempt_detail below.
                    let wake_decision = if standby_denied {
                        WakeDecision::deny("supervisor is on standby: only the operator and CAS lifecycle events wake it")
                    } else if inline_supervisor_body
                        && (self.app.mux.pane_inject_busy(&pane_target)
                            || self.app.mux.get(&pane_target).is_some_and(|pane| pane.is_composer_dirty())) {
                        WakeDecision::deny("inline pane has an active composer or prior inject")
                    } else if wake_slot_available {
                        // cas-f84d: a decision from this factory's supervisor
                        // to a worker parked on it wakes promptly; everything
                        // else keeps the ordinary policy.
                        let supervisor_decision = if is_supervisor_target {
                            // cas-c0d0 (GH #1246): the supervisor's own fired reminder.
                            // cas-73f7: and every other supervisor wake row (peer
                            // ask, directed message, lifecycle). An idle Claude
                            // supervisor with a background task repaints, so the
                            // 2 s silence bar held peer ask 4226945 for 76 s.
                            // Verified operator text keeps its own path.
                            (self_addressed_reminder(&queued)
                                || (wake_sender != WakeSender::Operator
                                    && Self::row_is_supervisor_wake(
                                        &wake_sender,
                                        self.app.supervisor_name(),
                                        &queued.source,
                                        &queued.prompt,
                                    )))
                                .then(|| {
                                    Self::supervisor_self_reminder_wake(
                                        &pane_target,
                                        self.app.supervisor_name(),
                                        self.prepared_turn_completed(&pane_target),
                                        pane_state,
                                    )
                                })
                                .flatten()
                        } else if let Some(ended) = worker_pane_only
                            .then(|| self.turn_ended_wake(&pane_target, pane_state)).flatten() {
                            Some(ended)
                        } else if self_addressed_reminder(&queued) {
                            // cas-901f: the worker's own fired reminder.
                            self.queue_jobs
                                .prompt_preparation
                                .recipient(&pane_target)
                                .and_then(|inputs| {
                                    Self::self_reminder_wake(
                                        &pane_target,
                                        self.app.supervisor_name(),
                                        inputs.wait,
                                        pane_state,
                                    )
                                })
                        } else {
                            self.worker_wait_state_for(&wake_sender, &pane_target)
                                .and_then(|wait| {
                                    Self::supervisor_decision_wake(
                                        &pane_target,
                                        self.app.supervisor_name(),
                                        &wake_sender,
                                        wait,
                                        pane_state,
                                    )
                                })
                        };
                        supervisor_decision.unwrap_or_else(|| {
                            Self::delivery_wake_decision(
                                self.app.director_data(),
                                &pane_target,
                                self.app.supervisor_name(),
                                &wake_sender,
                                &queued.source,
                                &queued.prompt,
                                pane_state,
                                chrono::Utc::now(),
                            )
                        })
                    } else {
                        WakeDecision::deny(
                            "no wake slot left this pass (a supervisor wake already fired)",
                        )
                    };
                    let worker_is_idle = wake_decision.allowed;
                    Some((is_supervisor_target, pane_state, wake_decision, worker_is_idle))
                } else { None };
                if (inline_supervisor_body || supervisor_pty_delivery)
                    && let Some((_, pane_state, wake_decision, false)) = normal_wake {
                    // Keep the actionable draft explanation that PTY transport
                    // deferral used before this gate moved ahead of admission.
                    let pending_detail = if pane_state.composer_dirty && !standby_denied {
                        self.note_supervisor_draft_hold(&queued, &pane_target);
                        COMPOSER_HOLD_DETAIL.to_string()
                    } else {
                        wake_decision.status_detail()
                    };
                    // cas-73f7: the in-memory re-offer below decides on the
                    // transcript snapshot taken at this decline, so it never
                    // sees the turn end. A declined wake comes back to fresh
                    // selection on a short backoff; a draft waits for the
                    // composer to clear, as before.
                    let recheck = if wake_decision.kind == WakeOutcome::DeclinedByPolicy
                        && !pane_state.composer_dirty
                    {
                        declined_wake_recheck(facts.wake_gate.map_or(0, |(declines, _)| declines))
                    } else {
                        BUSY_RECIPIENT_RECHECK_INTERVAL
                    };
                    let recheck_at = chrono::Utc::now() + chrono::Duration::from_std(recheck).unwrap();
                    for (member, token) in &batch_claims {
                        self.queue_jobs.stamp(self.app.cas_dir(),member.id,&member.target,
                            super::super::prompt_queue_jobs::QueueStamp::ReleaseClaim { claim_token: *token });
                        self.queue_jobs.stamp(self.app.cas_dir(),member.id,&member.target,
                            super::super::prompt_queue_jobs::QueueStamp::ParkBusy { detail: pending_detail.clone(),
                                recheck_at });
                        self.queue_jobs.inline_parked.insert(member.id,(member.clone(),chrono::Utc::now()));
                    }
                    // No transport admission, cadence spend or attempt: keep the
                    // body surfaceable by the next hook and stop 100ms selection.
                    self.queue_jobs.stamp(self.app.cas_dir(), queued.id, &queued.target,
                        super::super::prompt_queue_jobs::QueueStamp::ReleaseClaim { claim_token });
                    self.queue_jobs.stamp(self.app.cas_dir(), queued.id, &queued.target,
                        super::super::prompt_queue_jobs::QueueStamp::WakeDecline { detail: wake_decision.status_detail() });
                    self.queue_jobs.stamp(self.app.cas_dir(), queued.id, &queued.target,
                        super::super::prompt_queue_jobs::QueueStamp::ParkBusy {
                            detail: pending_detail,
                            recheck_at,
                        });
                    self.queue_jobs.inline_parked.insert(queued.id, (queued.clone(), chrono::Utc::now()));
                    tracing::info!(target: "cas::coordination", stage = "inline_wake_parked",
                        message_id = queued.id, target_agent = %pane_target, reason = wake_decision.reason,
                        "inline body parked until recipient turn end or bounded recheck");
                    continue;
                }
                // cas-73f7: an urgent break (Esc) into an in-flight tool call
                // reads to Claude as the operator rejecting it. Hold the row,
                // claim released, so the recipient's hook surfaces it when
                // the call ends; past the bound, interrupt and say who did.
                let hold = self.urgent_tool_call_hold(&queued, &pane_target);
                if hold == Some(UrgentToolCallHold::Wait) {
                    let recheck_at = chrono::Utc::now()
                        + chrono::Duration::from_std(URGENT_TOOL_CALL_RECHECK).unwrap();
                    for (member, token) in batch_claims.iter().map(|(member, token)| (member.clone(), *token))
                        .chain(std::iter::once((queued.clone(), claim_token)))
                    {
                        self.queue_jobs.stamp(self.app.cas_dir(), member.id, &member.target,
                            super::super::prompt_queue_jobs::QueueStamp::ReleaseClaim { claim_token: token });
                        self.queue_jobs.stamp(self.app.cas_dir(), member.id, &member.target,
                            super::super::prompt_queue_jobs::QueueStamp::ParkBusy {
                                detail: URGENT_TOOL_CALL_DETAIL.into(),
                                recheck_at,
                            });
                    }
                    continue;
                }
                if hold == Some(UrgentToolCallHold::Interrupt) {
                    prompt_with_instructions.insert_str(0, URGENT_TOOL_CALL_NOTICE);
                }
                let inject_generation = match self.queue_jobs.admit_claimed(
                    self.app.cas_dir(),
                    queued.id,
                    &queued.target,
                    claim_token,
                    Instant::now(),
                ) {
                    super::super::prompt_queue_jobs::Admission::Inject { generation } => generation,
                    super::super::prompt_queue_jobs::Admission::InFlight
                    | super::super::prompt_queue_jobs::Admission::NotClaimed => continue,
                };
                let mut message_batch = Vec::new();
                for (member, token) in batch_claims {
                    match self.queue_jobs.admit_claimed(self.app.cas_dir(),member.id,&member.target,token,Instant::now()) {
                        super::super::prompt_queue_jobs::Admission::Inject { generation } => {
                            prompt_with_instructions.push_str(&batch_member_body(&member));
                            message_batch.push((member,generation));
                        },
                        super::super::prompt_queue_jobs::Admission::InFlight | super::super::prompt_queue_jobs::Admission::NotClaimed => {},
                    }
                }
                tracing::info!(stage = "prompt_inject_attempt", message_id = queued.id,
                    target_agent = %pane_target, "Attempting prompt injection to '{}': {}", target,
                    queued.prompt.chars().take(50).collect::<String>());
                let inject_result: anyhow::Result<super::super::delivery::NudgeReport> = if queued.urgent {
                    // Urgent: interrupt-and-redirect by name via the PTY,
                    // bypassing the inbox even in teams mode. An attached
                    // operator draft is a hard boundary (cas-eacc): leave the
                    // urgent row pending, with its priority intact, until the
                    // human submits or clears. Only then break the agent turn
                    // (Esc), let the pane settle, and inject.
                    // cas-ab80: apply shared Codex framing before inject so
                    // urgent direct delivery matches normal PTY framing.
                    let harness = self.app.harness_for(&pane_target);
                    let payload = super::super::delivery::prepare_pty_machine_delivery(
                        self.app.cas_dir(),
                        &pane_target,
                        harness,
                        &inbox_source,
                        &prompt_with_instructions,
                        Some(queued.id),
                    );
                    let settle = self.urgent_settle_duration(&pane_target);
                    tracing::info!(
                        target: "cas::coordination",
                        stage = "urgent_interrupt",
                        message_id = queued.id,
                        target_agent = %pane_target,
                        settle_ms = settle.as_millis() as u64,
                        "urgent message: breaking turn then injecting"
                    );
                    // cas-ac7e (GH #130): sample the pane's output counter
                    // BEFORE the interrupt so the probe has a floor to compare
                    // against. The inject itself proves only that bytes were
                    // typed.
                    let bytes_at_inject =
                        self.app.mux.pane_bytes_received(&pane_target).unwrap_or(0);
                    super::super::loop_watchdog::mark(super::super::loop_watchdog::Step::prompt_queue("prompt queue: urgent inject"));
                    // cas-786a6 (factory loop v2 C4a): the turn break goes out
                    // now and the settle is a per-pane state in the mux; the
                    // payload and this row's bookkeeping follow on a later
                    // pass (`advance_urgent_injects`). The row stays in flight
                    // under its claim until then.
                    match self
                        .app
                        .mux
                        .begin_interrupt_and_inject(&pane_target, &payload, settle, true)
                        .await
                    {
                        Ok(cas_mux::InjectStart::Started(ticket)) => {
                            self.urgent_injects.owners.insert(
                                ticket,
                                super::super::inject_commands::UrgentInject::Row {
                                    delivery: Box::new(super::super::inject_commands::DirectDelivery {
                                        message_batch: Vec::new(), message_senders: Vec::new(),
                                        queued: queued.clone(),
                                        pane_target: pane_target.clone(),
                                        generation: inject_generation,
                                        wake_deferred: false,
                                        prior_copy_unread,
                                        nudge_only,
                                        renudge_granted,
                                        urgent_wake_probe_opened: false,
                                        delivery_started_at_utc,
                                    }),
                                    bytes_at_inject,
                                },
                            );
                            continue;
                        }
                        // cas-7a01 (GH #155) / cas-eacc: a human draft means no
                        // Esc and no payload bytes, so report NotAttempted and
                        // let the durable row retry.
                        Ok(cas_mux::InjectStart::Deferred) => Ok(super::super::delivery::NudgeReport::not_attempted(
                            cas_mux::InjectOutcome::DeferredComposerDirty,
                            super::super::delivery::DeliveryChannel::Pty,
                            "urgent delivery retained until the operator composer is clean",
                        )),
                        Err(error) => Err(error.into()),
                    }
                } else {
                    // Recipient-aware routing (cas-b68a): delivery channel +
                    // name normalisation handled inside the helper.
                    // color=None: peer/supervisor senders; team manager resolves
                    // configured color from the sender's team record.
                    //
                    // cas-893c: when the target is a worker (not the
                    // supervisor) and looks genuinely idle right now, also
                    // PTY-nudge the teams-inbox write so it isn't left
                    // sitting in a file nobody is polling.
                    // cas-f02b (GH #101): the same seam now also carries the
                    // supervisor wake for lifecycle rows that park a worker
                    // behind supervisor action. Everything else addressed to
                    // the supervisor stays inbox-only (cas-dab2).
                    let (is_supervisor_target, pane_state, wake_decision, worker_is_idle) = normal_wake.unwrap();
                    if !worker_is_idle {
                        tracing::debug!(
                            target: "cas::coordination",
                            stage = "wake_gate_declined",
                            message_id = queued.id,
                            target_agent = %pane_target,
                            reason = wake_decision.reason,
                            outcome = wake_decision.kind.as_str(),
                            "cas-9e81: wake gate declined this pass"
                        );
                    }
                    // cas-f02b: a wake-eligible row that did NOT wake the pane
                    // must not be consumed — the inbox write alone is precisely
                    // the silent-stall this task fixes. Repeat inbox writes are
                    // content-deduped (`TeamsManager::write_to_inbox`), so
                    // leaving the row pending costs nothing and the next tick
                    // retries. `GatedNotReady` keeps it out of the retry budget.
                    // cas-f02b: a supervisor wake row is not consumed until it
                    // wakes the pane. cas-45c4 (GH #102) extends the same rule
                    // to worker rows: the nudge decision is one instant's view
                    // of a pane, and if it vetoes, the message is exactly as
                    // stranded as the bug this task fixes. Retrying is safe
                    // because the inbox write is content-deduped and the row is
                    // consumed the moment the recipient is actually woken —
                    // or immediately, if no wake was warranted.
                    let wake_was_required = if is_supervisor_target {
                        Self::row_is_supervisor_wake(
                            &wake_sender,
                            self.app.supervisor_name(),
                            &queued.source,
                            &queued.prompt,
                        )
                    } else {
                        // Only rows whose recipient reads an inbox can be left
                        // unwoken; a PTY recipient's delivery IS a turn.
                        super::super::delivery::choose_channel(
                            self.app.harness_for(&pane_target),
                            self.teams.is_some(),
                        ) == super::super::delivery::DeliveryChannel::TeamsInbox
                    };
                    wake_deferred = wake_was_required && !worker_is_idle;
                    if wake_deferred
                        && !Self::row_is_supervisor_wake(
                            &wake_sender,
                            self.app.supervisor_name(),
                            &queued.source,
                            &queued.prompt,
                        )
                    {
                        // cas-d5ab: a busy recipient is a working one.
                        self.record_gate_decline_activity(
                            queued.id,
                            &pane_target,
                            wake_decision,
                            pane_state.tool_call,
                            current_agents,
                        );
                        // cas-d9a8: persist the OUTCOME KIND alongside the
                        // reason so `message_status` separates "this was never
                        // a wake" from "this was eligible and refused".
                        let declines: anyhow::Result<Option<u32>> = Ok(self.stamp_worker_wake_decline(
                            queued.id,
                            &queued.target,
                            facts.wake_gate,
                            wake_decision,
                            pane_state.tool_call,
                        ));
                        match declines
                        {
                            Ok(Some(declines)) if declines >= MAX_CONSECUTIVE_WAKE_GATE_DECLINES => {
                                // cas-d1659: a busy recipient keeps the row;
                                // only a silent Claude recipient escalates.
                                let pane = pane_target.to_string();
                                self.park_wake_starved_row(
                                    &queued,
                                    &pane,
                                    declines,
                                    claude_inbox_target,
                                );
                                if worker_pane_only {
                                    self.queue_jobs.inline_parked.insert(queued.id, (queued.clone(), chrono::Utc::now()));
                                }
                                self.queue_jobs.release_inject_claim(
                                    self.app.cas_dir(),
                                    queued.id,
                                    &queued.target,
                                );
                                // Nothing was sent: the inject's outcome is
                                // that it never happened.
                                self.queue_jobs.record_outcome(
                                    queued.id,
                                    &queued.target,
                                    inject_generation,
                                );
                                continue;
                            }
                            Ok(_) => {}
                            Err(error) => tracing::warn!(
                                target: "cas::coordination",
                                message_id = queued.id,
                                %error,
                                "cas-dcf2: could not persist wake-gate decline; row remains pending"
                            ),
                        }
                    }
                    if worker_pane_only && !worker_is_idle {
                        // Nothing is written: the released row stays readable
                        // by the worker's next hook, and a turn end or the
                        // durable recheck offers the pane input again.
                        // During a tool call the hook that ends it comes first.
                        let recheck = if pane_state.tool_call == ToolCallEvidence::InFlight {
                            DECLINED_WAKE_RECHECK_MAX
                        } else {
                            declined_wake_recheck(facts.wake_gate.map_or(0, |(declines, _)| declines))
                        };
                        self.queue_jobs.stamp(self.app.cas_dir(), queued.id, &queued.target,
                            super::super::prompt_queue_jobs::QueueStamp::WakeAttempt {
                                attempt: cas_store::WakeAttempt::NotAttempted,
                                detail: Some(wake_decision.status_detail()),
                            });
                        self.queue_jobs.stamp(self.app.cas_dir(), queued.id, &queued.target,
                            super::super::prompt_queue_jobs::QueueStamp::ParkBusy {
                                detail: wake_decision.status_detail(),
                                recheck_at: chrono::Utc::now() + chrono::Duration::from_std(recheck).unwrap(),
                            });
                        self.queue_jobs.inline_parked.insert(queued.id, (queued.clone(), chrono::Utc::now()));
                        self.queue_jobs.release_inject_claim(self.app.cas_dir(), queued.id, &queued.target);
                        self.queue_jobs.record_outcome(queued.id, &queued.target, inject_generation);
                        continue;
                    }
                    if worker_is_idle && is_supervisor_target {
                        supervisor_wake_sent = true;
                    }
                    // cas-6eab (GH #61): a merge request that is still live at
                    // this instant can be satisfied while it sits unread in
                    // the supervisor's inbox — Claude Code only polls at its
                    // own turn boundaries. Tagging it with its task id puts it
                    // under the same `prune_stale_merge_alerts` sweep that
                    // already retracts the director's MERGE REQUIRED alerts,
                    // so it withdraws itself once the merge lands instead of
                    // being read later as an outstanding ask.
                    super::super::loop_watchdog::mark(super::super::loop_watchdog::Step::prompt_queue("prompt queue: transport"));
                    if inline_supervisor_body || worker_pane_only || super::super::delivery::choose_channel(
                        self.app.harness_for(&pane_target), self.teams.is_some(),
                    ) == super::super::delivery::DeliveryChannel::Pty {
                        let harness = self.app.harness_for(&pane_target);
                        let payload = if supervisor_wake {
                            // The wake line names its sender, so it is typed
                            // unframed; provenance is still registered.
                            let mut text = std::iter::once(&queued)
                                .chain(message_batch.iter().map(|(member, _)| member))
                                .map(crate::state_snapshot::wake_line)
                                .collect::<Vec<_>>()
                                .join("\n");
                            if harness == cas_mux::SupervisorCli::Codex
                                && let Some(state) = &supervisor_state
                            {
                                text = format!("{text}\n{state}");
                            }
                            super::super::delivery::register_pty_machine_payload(
                                self.app.cas_dir(), &pane_target, &text, &inbox_source, Some(queued.id),
                            );
                            text
                        } else {
                            // The hook expands a pointer; a body too long for
                            // any hook is typed whole.
                            let pointer = (worker_pane_only && cas_store::fits_hook_surface(&queued.prompt))
                                .then(|| super::super::delivery::pointer_wake_payload(&inbox_source, Some(queued.id)));
                            super::super::delivery::prepare_pty_machine_delivery(
                                self.app.cas_dir(), &pane_target, harness, &inbox_source,
                                pointer.as_deref().unwrap_or(&prompt_with_instructions), Some(queued.id),
                            )
                        };
                        match self.app.mux.begin_inject(&pane_target, &payload) {
                            Ok(cas_mux::InjectStart::Started(ticket)) => {
                                self.urgent_injects.owners.insert(ticket,
                                    super::super::inject_commands::UrgentInject::NormalRow {
                                        delivery: Box::new(super::super::inject_commands::DirectDelivery {
                                            message_batch, message_senders: facts.message_senders.clone(),
                                            queued: queued.clone(), pane_target: pane_target.clone(),
                                            generation: inject_generation, wake_deferred: false,
                                            prior_copy_unread, nudge_only, renudge_granted: renudge_granted || inline_supervisor_body, urgent_wake_probe_opened: false,
                                            delivery_started_at_utc,
                                        }),
                                    });
                                continue;
                            }
                            Ok(cas_mux::InjectStart::Deferred) => Ok(super::super::delivery::NudgeReport::not_attempted(
                                cas_mux::InjectOutcome::DeferredComposerDirty,
                                super::super::delivery::DeliveryChannel::Pty,
                                "PTY body retained until composer and prior submit are ready",
                            )),
                            Err(error) => Err(error.into()),
                        }
                    } else if nudge_only {
                        // cas-ef14 (GH #139): the recipient's harness already
                        // holds this payload — re-writing the inbox is the
                        // GH #124 storm. Only the pane nudge is left to try.
                        self.nudge_pane_only(
                            target,
                            &inbox_source,
                            Some(queued.id),
                            wake_decision,
                        )
                        .await
                    } else {
                        self.deliver_to_worker_with_idle_nudge(
                            target,
                            &inbox_source,
                            &prompt_with_instructions,
                            queued.summary.as_deref(),
                            None,
                            wake_decision,
                            merge_request_task.as_deref(),
                            Some(queued.id),
                            // A new oversized supervisor event must carry its
                            // whole text, even if only the framing pushed it
                            // over the inline cap. Held legacy copies keep
                            // their pointer so their dedup probe still matches.
                            if is_supervisor_target && !deferred_inbox_recorded {
                                None
                            } else { Some(&queued.prompt) },
                        )
                        .await
                    }
                };
                self.finish_direct_delivery(
                    super::super::inject_commands::DirectDelivery {
                        message_batch, message_senders: facts.message_senders.clone(),
                        queued: queued.clone(),
                        pane_target: pane_target.clone(),
                        generation: inject_generation,
                        wake_deferred,
                        prior_copy_unread,
                        nudge_only,
                        renudge_granted,
                        urgent_wake_probe_opened: false,
                        delivery_started_at_utc,
                    },
                    inject_result,
                );
            }
        }

        Ok(())
    }
}
