use super::{enqueue_stall_nudge_prompt, relay_delivery_events};
use crate::ui::factory::daemon::{imports::*, runtime};

impl FactoryDaemon {
    /// cas-d2a2: retract stale alerts from the supervisor's Teams inbox as a
    /// job (factory loop v2 §4.3). The decision comes from a fresh read
    /// issued for it on the queue jobs' read connection, never the cached
    /// director snapshot (app/mod.rs:1541–1547); only the exact rows judged
    /// stale are removed, under the inbox lock.
    pub(in super::super) fn submit_supervisor_inbox_retraction(&mut self) {
        let Some(teams) = self.teams.as_ref() else {
            return;
        };
        let repo_root = self
            .app
            .cas_dir()
            .parent()
            .unwrap_or(self.app.cas_dir())
            .to_path_buf();
        let request = self.app.delivery_request(&[]);
        self.queue_jobs.submit_inbox_retraction(
            "supervisor",
            teams.inbox_pruner(),
            repo_root,
            Box::new(move |stores| request.read(stores).into_data()),
        );
    }
}

impl FactoryDaemon {
    /// One loop pass's share of the two-second director refresh (cas-ee9ab).
    /// Returns true when a director read was applied.
    #[cfg(test)]
    pub(in super::super) async fn director_refresh_pass(
        &mut self,
        refresh: &mut runtime::director_refresh::DirectorRefresh,
        due: bool,
        store_worker: &runtime::store_worker::StoreWorker,
        loop_progress: &runtime::loop_watchdog::LoopProgress,
    ) -> bool {
        self.director_refresh_pass_with(refresh, due, store_worker, loop_progress, 0.0)
            .await
    }

    pub(super) async fn director_refresh_pass_with(
        &mut self,
        refresh: &mut runtime::director_refresh::DirectorRefresh,
        due: bool,
        store_worker: &runtime::store_worker::StoreWorker,
        loop_progress: &runtime::loop_watchdog::LoopProgress,
        tick_interval_ms: f64,
    ) -> bool {
        // Dynamic spawns and recycles also change the durable session roster,
        // even when the director has no lifecycle events to deliver.
        self.flush_epic_focus_write(store_worker);
        loop_progress.enter(runtime::loop_watchdog::LoopPhase::RefreshDirector);
        let refresh_started = std::time::Instant::now();
        let cas_dir = self.app.cas_dir().to_path_buf();
        let supervisor_name = self.app.supervisor_name().to_string();
        for completed in refresh.take_merge_alert_inbox(&mut self.queue_jobs) {
            self.finish_merge_alert_inbox(completed).await;
        }
        self.relay_jobs.submit_worker_task_queue_reconciliation(
            &mut self.queue_jobs, self.app.cas_dir().to_path_buf(), self.session_name.clone(),
        );
        self.relay_jobs.submit_external_work_reconciliation(
            &mut self.queue_jobs,
            move || runtime::external_work_reconcile_jobs::reconcile_due(&cas_dir, &supervisor_name),
        );
        // cas-223f: health probes that finished since the last pass feed this
        // pass's stall confirmation.
        let (reports, failed) = refresh.take_health_reports(&mut self.queue_jobs);
        for report in reports {
            self.app.apply_worker_health_report(report);
        }
        for (worker, task) in failed {
            self.app.clear_worker_health_probe(&worker, &task);
        }
        // cas-223f review M1: the git half of the stall evidence arrives from
        // its own job on the external lane.
        if let Some(evidence) = refresh.take_ci_status(&mut self.queue_jobs) {
            self.app.apply_ci_status(evidence);
        }
        // cas-979c: the relay dropped an idle-factory wake after the loop
        // recorded it; forget its key before the next observation.
        if refresh.take_idle_wake_relay_dropped() {
            self.app.release_undelivered_idle_wake();
        }
        let mut refreshed = false;
        // cas-4491f review L1: a finished snapshot is applied before a due one
        // starts, so a pending result does not defer the due one into a
        // second read. Its delivery read, if any, still goes first (the
        // start below waits for it).
        if let Some(load) = refresh.take_director_read(&mut self.queue_jobs) {
            refreshed = true;
            let applied = crate::ui::factory::app::timed_refresh_step("apply director read", || self.app.apply_director_refresh(load));
            // cas-3b16: a changed supervisor-stall tracker is written to the
            // session metadata on the store worker, not on the loop.
            if let Some((path, tracker)) = self.app.take_supervisor_stall_write() {
                store_worker.submit("supervisor stall metric", move || {
                    if let Err(error) =
                        crate::ui::factory::app::persist_session_metadata_supervisor_stall_at(&path, &tracker)
                    {
                        tracing::warn!(%error, "failed to persist supervisor stall metric");
                    }
                });
            }
            // cas-4491f: phantom worker panes' teardown requests are queued on
            // the store worker too.
            if let Some((cas_dir, session, workers)) = self.app.take_phantom_teardowns() {
                store_worker.submit("phantom worker teardown", move || {
                    crate::ui::factory::app::queue_phantom_worker_teardowns(&cas_dir, &session, &workers);
                });
            }
            let requests = self.app.take_worker_health_requests();
            for (worker, task) in refresh.submit_health_probes(&self.app, &mut self.queue_jobs, requests) {
                self.app.clear_worker_health_probe(&worker, &task);
            }
            refresh.start_ci_status(&self.app, &mut self.queue_jobs);
            match applied {
                // cas-627f: an idle tick with zero events never reads the
                // store again; the relays and follow-up still run.
                Ok(events) if events.is_empty() => {
                    self.deliver_director_events(
                        refresh,
                        events,
                        (Vec::new(), Vec::new(), None),
                        refresh_started,
                        tick_interval_ms,
                        store_worker,
                        loop_progress,
                    )
                    .await;
                }
                Ok(events) => {
                    if let Err(events) = refresh.start_delivery_read(&self.app, &mut self.queue_jobs, events) {
                        self.deliver_without_jobs(refresh, events, refresh_started, tick_interval_ms, store_worker, loop_progress)
                            .await;
                    }
                }
                Err(error) => {
                    tracing::debug!(%error, "director refresh read failed; panels keep the last snapshot");
                }
            }
        }
        // cas-4491f (C2b review L4): a refresh deferred behind a busy read
        // or liveness job starts on the first pass they are done.
        if due || refresh.refresh_requested() {
            crate::ui::factory::app::timed_refresh_step("start director read", || refresh.start_director_read(&self.app, &mut self.queue_jobs));
        }
        let mut delivery = refresh.take_delivery_read(&mut self.queue_jobs);
        // cas-223f review round 2, M3: a read without fresh data is retried
        // before its events are delivered unrevalidated; never revalidated
        // against the cache.
        if let Some((events, inputs)) = delivery.take() {
            if inputs.is_fresh() {
                refresh.note_fresh_delivery_read();
                delivery = Some((events, inputs));
            } else if let Some(events) = refresh.retry_stale_delivery(events) {
                delivery = Some((events, inputs));
            }
        }
        if let Some((events, inputs)) = delivery {
            // cas-627f: one unfiltered read, taken after detection, shared by
            // revalidation and prompt generation. See
            // `revalidate_and_prompt_for_delivery` doc comment.
            loop_progress.enter(runtime::loop_watchdog::LoopPhase::RefreshDelivery);
            let delivery = self
                .app
                .revalidate_and_prompt_for_delivery_from(&events, inputs);
            self.deliver_director_events(
                refresh,
                events,
                delivery,
                refresh_started,
                tick_interval_ms,
                store_worker,
                loop_progress,
            )
            .await;
        }
        // Events waiting for a delivery read (detected while one ran, or
        // re-queued after one failed) start on any pass where the slot is
        // free, not only after a successful read (review round 2, M2).
        if let Err(events) = refresh.start_delivery_backlog(&self.app, &mut self.queue_jobs) {
            self.deliver_without_jobs(refresh, events, refresh_started, tick_interval_ms, store_worker, loop_progress)
                .await;
        }
        // cas-223f: prompts whose fresh re-check (`RevalidateFresh`) finished.
        for batch in refresh.take_deliverability(&mut self.queue_jobs) {
            loop_progress.enter(runtime::loop_watchdog::LoopPhase::RefreshInject);
            self.inject_rechecked_batch(batch, store_worker).await;
        }
        refreshed
    }

    /// Last resort when the job runtime could not start its lanes: revalidate
    /// against a read on this pass, as before cas-ee9ab.
    async fn deliver_without_jobs(
        &mut self,
        refresh: &mut runtime::director_refresh::DirectorRefresh,
        events: Vec<crate::ui::factory::director::DirectorEvent>,
        refresh_started: std::time::Instant,
        tick_interval_ms: f64,
        store_worker: &runtime::store_worker::StoreWorker,
        loop_progress: &runtime::loop_watchdog::LoopProgress,
    ) {
        tracing::warn!("factory job runtime unavailable; revalidating on the loop");
        loop_progress.enter(runtime::loop_watchdog::LoopPhase::RefreshDelivery);
        let delivery = self.app.revalidate_and_prompt_for_delivery(&events);
        self.deliver_director_events(
            refresh,
            events,
            delivery,
            refresh_started,
            tick_interval_ms,
            store_worker,
            loop_progress,
        )
        .await;
    }

    /// Record, relay and deliver one batch of revalidated director events,
    /// and run the refresh follow-up (epic transitions, reminders, cloud
    /// state, inbox retraction). Runs once per applied director read.
    #[allow(clippy::type_complexity, clippy::too_many_arguments)]
    pub(in super::super) async fn deliver_director_events(
        &mut self,
        refresh: &mut runtime::director_refresh::DirectorRefresh,
        events: Vec<crate::ui::factory::director::DirectorEvent>,
        delivery: (
            Vec<crate::ui::factory::director::DirectorEvent>,
            Vec<crate::ui::factory::director::Prompt>,
            Option<crate::ui::factory::director::DirectorData>,
        ),
        refresh_started: std::time::Instant,
        tick_interval_ms: f64,
        store_worker: &runtime::store_worker::StoreWorker,
        loop_progress: &runtime::loop_watchdog::LoopProgress,
    ) {
        let (delivery_events, prompts, _unfiltered_data) = delivery;
        // An idle tick carries nothing worth a trace line once a second.
        if !events.is_empty() || !prompts.is_empty() {
            tracing::debug!(
                target: "cas::coordination",
                stage = "director_refresh",
                channel = "director_events",
                event_count = delivery_events.len(),
                stale_event_count = events.len().saturating_sub(delivery_events.len()),
                prompt_count = prompts.len(),
                tick_interval_ms,
                "director refresh tick processed"
            );
        }

        // Record events for export
        loop_progress.enter(runtime::loop_watchdog::LoopPhase::RefreshRelays);
        crate::ui::factory::app::timed_refresh_step("record events", || self.app.record_events(&delivery_events));
        if !delivery_events.is_empty() {
            self.session_summarizer.note_semantic_event();
        }

        // Send notifications for detected events
        crate::ui::factory::app::timed_refresh_step("notify events", || self.app.notify_events(&delivery_events));
        crate::ui::factory::app::timed_refresh_step("worker availability relay", || self.relay_worker_availability());
        // cas-8a55: an account failure kills the worker's first
        // turn while its process keeps heartbeating, so it has to
        // be read from the transcript on the same tick that reads
        // availability rather than waiting for a stall threshold.
        crate::ui::factory::app::timed_refresh_step("auth-failure relay", || self.relay_auth_failed_workers());
        // cas-4143: answer (or surface) teammate permission
        // requests Claude parked for a lead nobody plays.
        crate::ui::factory::app::timed_refresh_step("permission relay", || self.relay_worker_permission_requests());
        // cas-2ffe: simultaneous harness exits are one incident.
        crate::ui::factory::app::timed_refresh_step("correlated deaths relay", || self.relay_correlated_worker_deaths());

        // cas-d4ae: the detector has already emitted exactly one
        // event for this idle/stall episode and the app just
        // revalidated it against current task/worker state. Send
        // the actionable cases through the durable supervisor
        // wake lane before ordinary prompt injection.
        // GH #1165: on the store worker, in event order.
        let blocked_tasks: Vec<_> = self.app.director_data().ready_tasks.iter()
            .filter(|task| task.status == cas_types::TaskStatus::Blocked
                && task.assignee.as_deref().is_some_and(|assignee| {
                    let name = self.app.director_data().agent_id_to_name.get(assignee).map(String::as_str).unwrap_or(assignee);
                    self.app.worker_names().iter().any(|worker| worker == name)
                }))
            .filter(|_| self.app.auto_prompt_enabled() && self.app.auto_prompt_config().on_task_blocked)
            .map(|task| (task.id.clone(), (task.updated_at, task.assignee.clone()))).collect();
        // cas-1be6: only new, changed or recheck-due blocked tasks; each
        // reconcile costs tens of milliseconds on the store writer.
        let blocked_tasks = refresh.blocked_reconciles_due(blocked_tasks, std::time::Instant::now());
        if !delivery_events.is_empty() || !blocked_tasks.is_empty() {
            let cas_dir = self.app.cas_dir().to_path_buf();
            let events = delivery_events
                .iter()
                .map(|event| (event.clone(), self.app.worker_attention_episode_start(event)))
                .collect::<Vec<_>>();
            let dropped_idle_wake = refresh.idle_wake_relay_dropped_flag();
            store_worker.submit("worker attention relays", move || {
                // Reconcile even on a quiet refresh: an owned dispatch can
                // expire without another worker turn or a status transition,
                // so an unchanged blocked task is still rechecked every
                // BLOCKED_RECONCILE_RECHECK.
                for task in &blocked_tasks {
                    if let Err(error) = crate::mcp::tools::core::task::lifecycle::supervisor_push::reconcile_blocked_task_alert(
                        &cas_dir, task, chrono::Utc::now(),
                    ) {
                        tracing::warn!(task_id = %task, %error, "blocked lifecycle reconciliation failed");
                    }
                }
                relay_delivery_events(&cas_dir, &events, &dropped_idle_wake);
            });
        }

        // cas-0098b: the operator's autostaff policy runs when the snapshot
        // that decides staffing changed; the morning line once a local day.
        if !self.app.is_worker_host() {
            let staff = self.autostaff.changed(self.app.unfiltered_director_data());
            let report = self.autostaff.report_due(chrono::Utc::now());
            if staff || report {
                let (cas_dir, session) = (self.app.cas_dir().to_path_buf(), self.session_name.clone());
                store_worker.submit("autostaff", move || {
                    crate::factory_autostaff::run_job(&cas_dir, &session, staff, report);
                });
            }
        }

        // Handle epic state transitions
        loop_progress.enter(runtime::loop_watchdog::LoopPhase::RefreshFollowUp);
        let changes = crate::ui::factory::app::timed_refresh_step("epic events", || self.app.handle_epic_events(&delivery_events));
        // cas-5e72: a focus change's metadata write goes to the store worker,
        // which runs writes in order, so the last focus wins.
        self.flush_epic_focus_write(store_worker);
        for change in changes {
            let _ = self.handle_epic_change(change).await;
        }
        self.flush_epic_focus_write(store_worker);

        // Process reminders (time-based and event-based)
        crate::ui::factory::app::timed_refresh_step("reminders", || self.process_reminders(&delivery_events));

        // Push state and events to cloud (best-effort, no-op if not connected)
        crate::ui::factory::app::timed_refresh_step("cloud push", || {
            self.push_cloud_events(&delivery_events);
            self.push_cloud_state();
        });

        // cas-ed6c: retract stale WorkerIdle-class alerts already
        // queued in the supervisor's inbox — before injecting any
        // NEW prompts this tick — using the SAME live snapshot
        // just loaded for revalidation (no extra DB load). A
        // `WorkerIdle` alert is revalidated against live state
        // only at the instant it's written; if the named worker
        // gained a real assignment before the recipient's next
        // turn boundary (Claude Code only polls its inbox then,
        // and `read` is never flipped by production code — see
        // `InboxMessage::retract_worker` doc), the written row
        // just sits there, stale, with nothing to catch it. This
        // is the live-evidence-quoted-a-superseded-tip class of
        // bug (three workers announced idle/ready ~7 minutes
        // after each had a genuine InProgress assignment).
        //
        // cas-d2a2 (factory loop v2 §4.3): the sweep is a job. The decision
        // comes from a fresh read issued for it (RevalidateFresh, on the
        // queue jobs' read connection), never the cached director snapshot
        // (app/mod.rs:1541–1547). The merge-freshness checks (cas-e48f re-reads
        // the CURRENT epic tip) and the epic-completion check (cas-06ca) then
        // run on the blocking lane, before the inbox lock is taken; missing
        // state preserves every row.
        self.submit_supervisor_inbox_retraction();

        // Inject prompts (config already checked in generate_prompt)
        loop_progress.enter(runtime::loop_watchdog::LoopPhase::RefreshInject);
        // cas-223f: a prompt that must be re-checked right before transport
        // (a retractable alert, or a taskless-worker alert that drops once the
        // worker is assigned) waits for a fresh read as a `RevalidateFresh`
        // job, after this tick's epic merges. The whole batch waits with it
        // so prompts keep their order. cas-3b16 (C2 review round 1, L7): so
        // does a later batch while an earlier one still waits; re-checks
        // share one key and finish in submission order, and a batch with
        // nothing to re-check reads nothing.
        if !prompts.is_empty()
            && (refresh.has_pending_deliverability()
                || prompts
                    .iter()
                    .any(crate::ui::factory::app::prompt_needs_inject_read))
        {
            match refresh.start_deliverability_check(
                &self.app,
                &mut self.queue_jobs,
                prompts,
                delivery_events.clone(),
                refresh_started,
            ) {
                Ok(()) => return,
                Err(prompts) => {
                    // No job lanes: re-check on this pass, as before.
                    for mut prompt in prompts {
                        if !self.app.refresh_prompt_for_delivery(&mut prompt) {
                            log_dropped_stale_prompt(&prompt);
                            continue;
                        }
                        self.inject_director_prompt(prompt, &delivery_events, refresh_started, store_worker, None)
                            .await;
                    }
                    return;
                }
            }
        }
        // cas-4491f: nothing here needs a read; an assignment wake went
        // through the re-check above.
        for prompt in prompts {
            self.inject_director_prompt(
                prompt,
                &delivery_events,
                refresh_started,
                store_worker,
                Some(crate::ui::factory::app::AssignmentRead::NotAssignment),
            )
            .await;
        }
    }

    /// Inject a re-checked prompt batch, in order: a prompt the fresh read
    /// retracted is dropped, and an assignment wake uses the task state the
    /// job read with it (cas-4491f).
    pub(in super::super) async fn inject_rechecked_batch(
        &mut self,
        batch: runtime::factory_jobs::DeliverabilityBatch,
        store_worker: &runtime::store_worker::StoreWorker,
    ) {
        let runtime::factory_jobs::DeliverabilityBatch {
            prompts,
            assignments,
            events,
            refresh_started,
        } = batch;
        let mut assignments = assignments.into_iter();
        for (prompt, deliverable) in prompts {
            let assignment = assignments
                .next()
                .unwrap_or(crate::ui::factory::app::AssignmentRead::Unread);
            if !deliverable {
                log_dropped_stale_prompt(&prompt);
                continue;
            }
            self.inject_director_prompt(prompt, &events, refresh_started, store_worker, Some(assignment))
                .await;
        }
    }

    /// Keep the result owner alive through native completions and fallback
    /// rechecks before closing the external lane and draining store writes.
    pub(in super::super) async fn drain_director_deliveries_for_shutdown(
        &mut self,
        refresh: &mut runtime::director_refresh::DirectorRefresh,
        store_worker: &runtime::store_worker::StoreWorker,
        timeout: Duration,
    ) {
        let (rechecked, unchecked) = refresh
            .drain_deliverability(&mut self.queue_jobs, timeout.min(Duration::from_secs(2)))
            .await;
        for batch in rechecked {
            self.inject_rechecked_batch(batch, store_worker).await;
        }
        for pending in unchecked {
            for mut prompt in pending.prompts {
                if !self.app.refresh_prompt_for_delivery(&mut prompt) {
                    log_dropped_stale_prompt(&prompt);
                    continue;
                }
                self.inject_director_prompt(prompt, &pending.events, pending.refresh_started, store_worker, None)
                    .await;
            }
        }
        let deadline = Instant::now() + timeout;
        loop {
            for completed in refresh.take_merge_alert_inbox(&mut self.queue_jobs) {
                self.finish_merge_alert_inbox(completed).await;
            }
            if !self.queue_jobs.external_kind_pending(runtime::factory_jobs::MERGE_ALERT_INBOX) {
                break;
            }
            if Instant::now() >= deadline {
                tracing::warn!("merge alert jobs still pending at shutdown deadline");
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Shutdown: hand off the last deferred session-metadata write, then let
    /// every queued store write land, each step bounded by `timeout` so a
    /// wedged write cannot hang shutdown (cas-54a2). Returns whether the
    /// store worker went idle.
    pub(in super::super) fn finish_shutdown_writes(
        &mut self,
        store_worker: &runtime::store_worker::StoreWorker,
        timeout: Duration,
    ) -> bool {
        // cas-54a2: a focus change made since the last refresh pass (from the
        // keyboard, say) is still in its slot; it must not be lost.
        self.flush_epic_focus_write(store_worker);
        // cas-d2a2: queue stamps run on the StoreWorker through the queue
        // job lanes; drain the lanes first so no critical stamp is still
        // waiting on a lane while the StoreWorker reports idle (jobs.rs).
        let pointers_idle = self.finish_pointer_jobs_for_shutdown(timeout);
        let queue_cas_dir = self.app.cas_dir().to_path_buf();
        if !self.queue_jobs.drain_for_shutdown(&queue_cas_dir, timeout) {
            tracing::warn!("prompt-queue job lanes still busy at shutdown");
        }
        // Let queued store writes (the epic focus and worker-hold clears
        // among them) land before cleanup tears the session down.
        let idle = store_worker.wait_idle(timeout);
        if !idle {
            tracing::warn!(
                pending = store_worker.pending(),
                "factory store worker still busy at shutdown"
            );
        }
        idle && pointers_idle
    }

    /// Hand the latest epic-focus write to the store worker (cas-5e72).
    pub(in super::super) fn flush_epic_focus_write(&mut self, store_worker: &runtime::store_worker::StoreWorker) {
        if let Some((path, workers)) = self.app.take_worker_roster_write() {
            store_worker.submit("worker roster metadata", move || {
                if let Err(error) = crate::ui::factory::app::update_session_metadata_at(&path, |metadata| {
                    metadata.workers = workers;
                }) {
                    tracing::warn!(%error, "failed to persist worker roster");
                }
            });
        }
        if let Some((path, epic_id)) = self.app.take_epic_focus_write() {
            store_worker.submit("epic focus metadata", move || {
                crate::ui::factory::app::persist_epic_focus_at(&path, epic_id.as_deref());
            });
        }
    }

    /// Route one revalidated director prompt to its recipient: a stall nudge
    /// to the durable queue, an assignment through the assignment row, an
    /// supervisor wake through the queue, an unready worker pane through the
    /// queue, and other worker messages to the recipient's inbox or PTY.
    ///
    /// `assignment` is the assignment state read off the loop with the
    /// prompt's re-check (cas-4491f). `None` reads it here: only the paths
    /// that run without job lanes (no runtime, or shutdown) pass `None`.
    pub(super) async fn inject_director_prompt(
        &mut self,
        prompt: crate::ui::factory::director::Prompt,
        delivery_events: &[crate::ui::factory::director::DirectorEvent],
        refresh_started: std::time::Instant,
        store_worker: &runtime::store_worker::StoreWorker,
        assignment: Option<crate::ui::factory::app::AssignmentRead>,
    ) {
        use crate::ui::factory::app::AssignmentRead;
        // A green delivery has one durable reservation shared with later park
        // and manual merge requests. Never bypass that queue via direct PTY or
        // native inbox transport. Red/unknown decision prompts keep their lane.
        if prompt.is_merge_ready() {
            let cas_dir = self.app.cas_dir().to_path_buf();
            let session = self.session_name.clone();
            store_worker.submit("director merge readiness", move || {
                if let Err(error) = runtime::delivery::enqueue_merge_ready_prompt(&cas_dir, &session, &prompt) {
                    tracing::warn!(%error, "director merge readiness enqueue failed");
                }
            });
            return;
        }
        // A routine nudge has one queryable row and uses the queue's
        // busy-recipient gate. Never write it directly into a Teams inbox.
        if let Some(task_id) = prompt.stall_nudge_task.clone() {
            let event = delivery_events.iter().find(|event| matches!(event,
                crate::ui::factory::director::DirectorEvent::WorkerStalled {
                    worker, task_id: event_task, escalate: false, ..
                } if worker == &prompt.target && event_task == &task_id));
            let episode_start = event.and_then(|event| self.app.worker_attention_episode_start(event));
            let cas_dir = self.app.cas_dir().to_path_buf();
            let session = self.session_name.clone();
            store_worker.submit("worker stall nudge", move || {
                if let Err(error) = enqueue_stall_nudge_prompt(&cas_dir, &session, &prompt, episode_start) {
                    tracing::warn!(%error, "worker stall nudge enqueue failed");
                }
            });
            return;
        }
        // GH #682: the event snapshot was read before this
        // loop. Assignment state is re-read at the final direct
        // transport boundary so a task that moved beyond Open
        // in that gap cannot receive stale `task start`
        // boilerplate. cas-4491f: the daemon reads it in the
        // prompt's `RevalidateFresh` job, not here.
        let assignment = assignment
            .unwrap_or_else(|| AssignmentRead::read(self.app.cas_dir(), None, &prompt));
        match assignment {
            AssignmentRead::Stale(task_id, status) => {
                tracing::info!(
                    target: "cas::coordination",
                    stage = "suppress_terminal_assignment",
                    target_agent = %prompt.target,
                    task_id = %task_id,
                    status = %status,
                    "cas-2b0b: suppressed a direct assignment for a terminal task"
                );
                return;
            }
            // Task mutations and director snapshots share one durable
            // assignment row; a late tick cannot duplicate the wake. The row
            // is written on the store worker (cas-4491f). If that write fails
            // the wake goes to the durable queue rather than being lost.
            AssignmentRead::Task(task) => {
                let cas_dir = self.app.cas_dir().to_path_buf();
                let session = self.session_name.clone();
                store_worker.submit("director assignment wake", move || {
                    if let Err(error) = crate::task_assignment::enqueue(&cas_dir, &task) {
                        tracing::warn!(%error, "assignment enqueue failed; queueing the director wake instead");
                        if let Err(error) = runtime::delivery::enqueue_director_prompt(
                            &cas_dir,
                            &session,
                            &prompt.target,
                            &prompt.text,
                        ) {
                            tracing::warn!(
                                target: "cas::coordination",
                                stage = "director_prompt_queue_failed",
                                target_agent = %prompt.target,
                                error = %error,
                                "assignment wake could not be queued; it may be lost"
                            );
                        }
                    }
                });
                return;
            }
            // Review M4 (GH #682): the re-check never read this wake's task.
            // Read it, check it and write its row on the store worker; a
            // wake that is not an assignment after all is delivered as usual.
            AssignmentRead::Unread
                if crate::prompt_revalidation::assignment_solicited_task_id(&prompt.text)
                    .is_some() =>
            {
                let cas_dir = self.app.cas_dir().to_path_buf();
                let session = self.session_name.clone();
                store_worker.submit("director assignment wake (unread)", move || {
                    crate::ui::factory::app::resolve_unread_assignment(&cas_dir, &session, &prompt);
                });
                return;
            }
            AssignmentRead::NotAssignment | AssignmentRead::Unavailable | AssignmentRead::Unread => {}
        }
        // Every supervisor director wake needs one attributed row, including
        // a ready Claude inbox. The queue owns normal busy/draft gating and
        // re-checks retraction context after any delivery delay.
        // cas-ae6d (GH #100): a loss-intolerant worker prompt (today:
        // the assignment wake-up) bound for a PTY pane that is
        // not ready for injection goes to the durable
        // prompt_queue instead of being written into a pane
        // that silently swallows it during harness startup.
        // The director lane has no readiness gate and no
        // retry; the queue lane has both. Claude-under-teams
        // recipients are unaffected — their inbox write is
        // durable by construction, which is exactly why the
        // same assignment woke a claude worker while codex
        // workers were left idle.
        //
        // cas-4491f: the queue write runs on the store worker. A write that
        // fails there is logged; injecting into a pane that is not ready
        // would only be swallowed by its startup input buffer.
        if prompt.target == "supervisor" || prompt.target == self.app.supervisor_name()
            || crate::supervisor_message_wakes::quiet(&prompt.text)
            || self.route_director_prompt_to_queue(&prompt)
        {
            self.submit_director_prompt_enqueue(store_worker, &prompt, "director_prompt_queued");
            return;
        }
        if self.submit_merge_alert_inbox(&prompt, refresh_started) {
            return;
        }
        // cas-f9e8 telemetry: measure director prompt
        // injection latency from the start of this refresh
        // tick to the completion of the inbox write. This
        // is Channel C's send→deliver envelope and is the
        // number that tells us whether refresh_interval
        // needs to be lowered for the P99 SLO.
        let inject_started = std::time::Instant::now();
        // Recipient-aware routing (cas-b68a): a director event aimed
        // at a Codex agent must reach its PTY, not a Claude inbox.
        let inject_result = self
            .deliver_to_worker(
                &prompt.target,
                runtime::teams::DIRECTOR_AGENT_NAME,
                &prompt.text,
                None,
                // D-4 (cas-405f): pass the director's config.json color so
                // the inbox bubble matches the registered team entry.
                Some(runtime::teams::DIRECTOR_AGENT_COLOR),
                // cas-ed6c: tag WorkerIdle-class alerts so a
                // later sweep can retract them if the named
                // worker gains a real assignment before the
                // recipient ever reads the queued row.
                prompt.retract_worker.as_deref(),
                // cas-e48f: tag MERGE REQUIRED alerts so a
                // later sweep can retract them if this task's
                // merge lands (or it leaves AwaitingMerge)
                // before the recipient ever reads the row.
                prompt.retract_task.as_deref(),
                // cas-06ca: carry the epic occurrence identity
                // through transport so unread completion rows
                // can be retracted if live state advances.
                prompt.retract_epic.as_deref(),
            )
            .await;
        // cas-ae6d: a durable prompt that did not actually land
        // (transport error, or a composer-dirty deferral this
        // lane cannot retry) is re-queued rather than lost. An
        // unready pane never reaches this direct inject
        // (cas-4491f: its queue write is not retried here).
        let delivered = runtime::delivery::durable_delivery_landed(
            matches!(inject_result, Ok(cas_mux::InjectOutcome::Delivered)),
            false,
        );
        if runtime::delivery::needs_durable_followup(delivered, prompt.durable_retry)
        {
            self.submit_director_prompt_enqueue(store_worker, &prompt, "director_prompt_requeued");
        }
        runtime::delivery::log_director_delivery(&prompt, &inject_result, inject_started, refresh_started);
    }
}

/// A prompt its fresh re-check found stale.
fn log_dropped_stale_prompt(prompt: &crate::ui::factory::director::Prompt) {
    tracing::info!(
        target: "cas::coordination",
        stage = "drop_stale_taskless_worker_before_injection",
        worker = prompt.drop_if_worker_assigned.as_deref().unwrap_or(""),
        "dropped taskless-worker alert because assignment landed after batch revalidation"
    );
}
