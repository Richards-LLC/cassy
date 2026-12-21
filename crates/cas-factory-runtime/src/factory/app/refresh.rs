use super::*;
use crate::factory::director::SupervisorStallDetector;

fn successful_release_sha(watch: &cas_store::Reminder) -> Option<String> {
    use crate::factory::daemon::runtime::ci_watch::parse_ci_completed;

    let filter = watch.trigger_filter.as_ref()?;
    let event = watch.fired_event.as_ref()?;
    let result = &event["data"];
    if !watch.observed_completion() || watch.trigger_event.as_deref() != Some("ci_completed")
        || filter["delivery_wake"] == true || event["event_type"] != "ci_completed"
        || result["outcome"] != "success"
    {
        return None;
    }
    let sha = parse_ci_completed(filter).ok()?.sha;
    if result["sha"] != sha { return None }
    result["runs"].as_array()?.iter().find(|run| {
        run["name"] == "Release" && run["head_sha"] == sha && run["event"] == "push"
            && run["status"] == "completed" && run["conclusion"] == "success"
    })?;
    Some(sha)
}

/// Older artifact handoffs predate EvidenceOnly. A checkout observed by a
/// close hook says nothing about the work this child delivered.
fn historical_artifact(store: &dyn cas_store::TaskStore, epic: &str, task: &cas_types::Task) -> bool {
    use cas_types::{DependencyType, TaskType};

    let d = &task.deliverables;
    if task.branch.is_some() || task.worktree_id.is_some() || d.delivery_cycle != 0
        || !d.files_changed.is_empty() || d.commit_hash.is_some() || d.merge_commit.is_some()
        || d.factory_branch_anchor.is_some() || !d.historical_factory_branch_anchors.is_empty()
        || d.parked_branch.is_some() || !d.handoff_branches.is_empty() || d.published_delivery.is_some()
        || d.integration_batch.is_some() || d.green_merge_commit.is_some() || d.delivery_pr_number.is_some()
        || d.delivery_pr_merge_commit.is_some() || d.premerge_approval.is_some()
        || !d.declined_factory_anchors().is_empty() || !d.test_receipts.is_empty()
        || !d.authorized_merge_sources.is_empty() || d.review_envelope.is_some()
    {
        return false;
    }
    if task.labels.iter().any(|label| label == "evidence-only") {
        return true;
    }
    let (Some(target), Some(closed)) = (&d.work_target, task.closed_at) else { return false };
    if d.factory_branch_start.is_some() { return false }
    // A second link added after closure cannot make a prior epic's artifact
    // into code for this one. Require the original parent and target binding.
    let Ok(edges) = store.get_dependencies(&task.id) else { return false };
    let mut parents = edges.iter().filter(|edge| edge.dep_type == DependencyType::ParentChild);
    parents.clone().any(|edge| edge.to_id == epic && edge.created_at > closed)
        && store.get(epic).is_ok_and(|current| current.deliverables.work_target.as_ref()
            .is_some_and(|current_target| current_target != target))
        && parents.any(|edge| edge.to_id != epic && edge.created_at <= closed
            && store.get(&edge.to_id).is_ok_and(|prior| prior.task_type == TaskType::Epic
                && prior.is_terminal() && prior.deliverables.work_target.as_ref() == Some(target)))
}

impl SessionProgressRead {
    pub(super) fn read_post_release_waits(&mut self, cas: &Path, session: &str, data: &DirectorData) {
        use cas_store::{ReminderStatus, ReminderStore, ReminderTriggerType, TaskStore};

        for timer in data.reminders.iter().filter(|row| {
            row.status == ReminderStatus::Pending && row.trigger_type == ReminderTriggerType::Time
                && row.session_id.as_deref() == Some(session) && row.owner_id == row.target_id
        }) {
            let (Some(epic), Some(due)) = (timer.task_id.as_deref(), timer.trigger_at) else { continue };
            if !data.epic_closed_counts.contains_key(epic) { continue }
            let Ok(history) = cas_store::SqliteReminderStore::open(cas)
                .and_then(|store| store.list_for_task(epic)) else { continue };
            let releases: HashSet<_> = history.iter()
                .filter(|watch| watch.session_id == timer.session_id && watch.owner_id == watch.target_id)
                .filter_map(successful_release_sha)
                .collect();
            if releases.is_empty() { continue }
            let Ok(store) = cas_store::SqliteTaskStore::open(cas) else { continue };
            let Ok(children) = store.get_subtasks(epic) else { continue };
            // Director counts include reports. Only terminal integration obligations
            // define the release contents and the latest permitted close time.
            let mut members: Vec<_> = children.into_iter()
                .filter(|task| task.counts_as_delivered() && task.has_delivery_to_integrate())
                .filter(|task| !historical_artifact(&store, epic, task))
                .collect();
            members.sort_unstable_by(|a, b| a.id.cmp(&b.id));
            let members: std::sync::Arc<[_]> = members.into();
            for sha in releases {
                if let Some(wait) = delivery_evidence::ReleaseWait::new(
                    epic, sha, due, timer.created_at, members.clone(),
                ) {
                    self.release_waits.push(wait);
                }
            }
        }
    }
}

impl FactoryApp {
    pub(super) fn filter_director_agents_to_current_session(&mut self) {
        let mut allowed = std::collections::HashSet::with_capacity(self.worker_names.len() + 1);
        for name in &self.worker_names {
            allowed.insert(name.clone());
        }
        allowed.insert(self.supervisor_name.clone());

        self.director_data
            .agents
            .retain(|agent| allowed.contains(&agent.name));
        self.director_data
            .agent_id_to_name
            .retain(|_, name| allowed.contains(name));

        // Filter tasks to active epic's subtasks only (prevents cross-project task leakage).
        // Also keep tasks assigned to current-session workers that have no epic link yet —
        // there's a read race between task list and dependency list queries where a newly
        // created task may not yet have its parent-child dependency visible, causing its
        // `epic` field to be `None`. Dropping those tasks causes the panel to flash empty.
        //
        // cas-889d: `agent_id_to_name` (already filtered to current-session agents above)
        // maps session-ID → name. Task `assignee` fields are always session IDs (the
        // canonical DB key). Checking `allowed.contains(a)` only accepted display-name
        // assignees (which are never stored in the DB), so tasks with session-ID assignees
        // were dropped even when the worker was actively working, causing the event
        // detector to see them "disappear" from the snapshot and fire fabricated
        // TaskCompleted notices. Collect the current-session session IDs from the already-
        // filtered map and accept them as well.
        if let Some(epic_id) = self.epic_state.epic_id() {
            let epic_id = epic_id.to_string();
            // Collect session IDs of current-session agents (agent_id_to_name is already
            // filtered above to only contain current-session entries).
            let allowed_session_ids: std::collections::HashSet<String> = self
                .director_data
                .agent_id_to_name
                .keys()
                .cloned()
                .collect();
            let belongs_to_session = |t: &cas_factory::TaskSummary| -> bool {
                task_belongs_to_current_session(t, &epic_id, &allowed, &allowed_session_ids)
            };
            self.director_data
                .ready_tasks
                .retain(|t| belongs_to_session(t));
            self.director_data
                .in_progress_tasks
                .retain(|t| belongs_to_session(t));
            self.director_data.epic_tasks.retain(|t| t.id == epic_id);
        }
    }

    /// Check if we should refresh Cassy data
    pub fn should_refresh(&self) -> bool {
        self.last_refresh.elapsed() >= self.refresh_interval
    }

    /// Check if automatic prompting is globally enabled
    pub fn auto_prompt_enabled(&self) -> bool {
        self.auto_prompt.enabled
    }

    /// Get the auto-prompt configuration
    pub fn auto_prompt_config(&self) -> &AutoPromptConfig {
        &self.auto_prompt
    }

    /// Revalidate detected events against a fresh, delivery-time snapshot and
    /// generate prompts from the survivors — in one combined pass.
    ///
    /// cas-627f: `revalidate_events_for_delivery` and
    /// `generate_prompts_for_delivery` used to be two separate public
    /// methods, each independently calling
    /// `load_unfiltered_director_data_for_delivery` — a full
    /// `DirectorData::load_with_stores` (all tasks + parent deps, 50 recent
    /// events, every agent's leases). The daemon tick
    /// (`daemon/runtime/lifecycle.rs`) called both back-to-back on EVERY
    /// `refresh_interval` (2s) tick, even when `events` was empty — a
    /// regression from main, where an idle tick performed zero extra DB
    /// loads. Confirmed P1 (docs/reviews/2026-07-07-cas-b646-epic.md). Now:
    /// short-circuit before touching the DB when there is nothing to
    /// revalidate, and share a single load between revalidation and prompt
    /// generation so the two steps can never observe two different
    /// snapshots.
    ///
    /// cas-ed6c: also returns the authoritative `unfiltered_data` snapshot
    /// this tick loaded (`None` on the empty-events short-circuit or store
    /// load failure) so the caller can
    /// run `TeamsManager::prune_stale_idle_alerts` against the SAME
    /// snapshot instead of triggering a second full `DirectorData` reload
    /// just for the sweep — reusing this tick's data, not adding a new
    /// DB-load path back into the empty-tick case cas-627f eliminated.
    pub fn revalidate_and_prompt_for_delivery(
        &mut self,
        events: &[DirectorEvent],
    ) -> (Vec<DirectorEvent>, Vec<Prompt>, Option<DirectorData>) {
        if events.is_empty() {
            return (Vec::new(), Vec::new(), None);
        }
        let inputs = self
            .delivery_request(events)
            .read(self.director_stores.as_ref());
        self.revalidate_and_prompt_for_delivery_from(events, inputs)
    }

    /// [`Self::revalidate_and_prompt_for_delivery`] against a delivery read
    /// already taken after `events` were detected (cas-ee9ab: the daemon
    /// takes it on a background thread).
    pub fn revalidate_and_prompt_for_delivery_from(
        &mut self,
        events: &[DirectorEvent],
        inputs: DeliveryInputs,
    ) -> (Vec<DirectorEvent>, Vec<Prompt>, Option<DirectorData>) {
        if events.is_empty() {
            return (Vec::new(), Vec::new(), None);
        }

        let DeliveryInputs {
            qa_progress,
            answered_blocked_workers,
            recycling_workers,
            data: loaded_data,
            blocks_deps,
            idle_liveness,
            facts,
            session: session_progress,
            mut merge_alerts,
            worker_waits,
        } = inputs;
        let session_progress = session_progress.unwrap_or_default();
        // cas-223f review M3: revalidation joins the fresh read's store facts
        // with the latest git evidence. It never falls back to cached facts.
        let evidence = facts
            .as_ref()
            .map(|facts| delivery_evidence::combine(facts, &self.git_evidence.git));
        // cas-ae6d (GH #100): the instant the snapshot backing a "no
        // dispatchable tasks" claim was actually read. That claim is counted
        // from `director_data` (session/epic-scoped — see the comment on
        // `dispatchable_ready_count`'s call site), which is reloaded only on a
        // `db_changed` tick, so this is deliberately NOT `Utc::now()`: stamping
        // render time would assert a freshness the data may not have.
        let snapshot_at = self.director_data_loaded_at;
        let delivery_state_is_authoritative = loaded_data.is_ok();
        // cas-223f review round 2, M3: revalidation never decides from the
        // cache. The daemon retries a failed fresh read first; when it keeps
        // failing, every event is delivered as detected: no event is
        // filtered, no merge alert is checked for freshness and no inbox
        // sweep runs.
        //
        // cas-3b16 (C2 review round 3, L-a/L-b): the prompts are then
        // rendered from the cached snapshot, the latest one applied. It is
        // never older than the snapshot an event was detected from and can be
        // newer (a director snapshot may apply between a failed read and its
        // retry). Rendering still drops a prompt whose own claim that snapshot
        // contradicts; these are the only decisions the cache makes:
        // - `TaskCompleted`: the prompt says the task is Open again. A task
        //   the cache shows in progress or gone has no true prompt to send;
        //   its close notice is the lifecycle relay's (GH #1124).
        // - `EpicAllSubtasksClosed`: the prompt says every subtask is closed,
        //   which a reopened subtask in the cache disproves (it would be false
        //   advice to close the epic).
        // - `WorkerIdle` with a task, `WorkerStalled` and `AgentRegistered`:
        //   the live-session and already-busy guards, which read the
        //   session-scoped panel data (`director_data`) on every path, fresh
        //   read or not.
        // `WorkerIdle` without a task never reaches rendering here (the
        // durable attention relay delivers it below), so its busy-worker
        // guard does not apply on this path.
        let unfiltered_data = loaded_data.unwrap_or_else(|_| self.unfiltered_director_data.clone());
        let merge_now = self.merge_alert_retries.clock();
        for event in events {
            self.merge_alert_retries.remember(event, merge_now);
        }

        // cas-9fff: pass session-focused epic so EpicAllSubtasksClosed can
        // use session-affinity routing (not just epic_verification_owner).
        let focused_epic_id = self.current_epic_id.clone();
        let delivery_events: Vec<DirectorEvent> = events
            .iter()
            .filter_map(|event| {
                if let DirectorEvent::WorkerIdle { worker, .. } | DirectorEvent::TaskBlocked { worker, .. } = event
                    && answered_blocked_workers.contains(worker)
                {
                    return None;
                }
                // cas-c926: a supervisor hold covers every WorkerIdle relay,
                // not just the detector's idle streak. The merge-alert retry
                // re-emits a remembered WorkerIdle each minute without that
                // gate, and revalidation then rebinds it to the worker's live
                // lease, so a held worker kept getting "pending delivery"
                // relays until release_worker.
                // cas-fcd5b (GH #1693): a worker being recycled is not idle;
                // its replacement starts a fresh episode once it registers.
                if let DirectorEvent::WorkerIdle { worker, .. } = event
                    && (self.event_detector.is_worker_held(worker) || recycling_workers.contains(worker))
                {
                    return None;
                }
                // cas-06ca / cas-223f: an unavailable store snapshot is
                // uncertainty, never positive evidence that an event is
                // stale. Preserve every event rather than suppressing it
                // against cached data that may itself be out of date.
                if !delivery_state_is_authoritative {
                    return Some(event.clone());
                }
                if let DirectorEvent::WorkerIdle { worker, .. } = event {
                    let current = revalidate_event_for_delivery_with_context(
                        event,
                        &unfiltered_data,
                        &self.supervisor_name,
                        focused_epic_id.as_deref(),
                        self.event_detector.worker_idle_since(worker),
                    )?;
                    let active = match &current {
                        DirectorEvent::WorkerIdle { active_task, .. } => active_task.as_ref(),
                        _ => None,
                    };
                    if crate::factory::director::worker_has_pending_reminder(
                        &unfiltered_data, worker, active.map(|task| task.task_id.as_str()), merge_now,
                    ) || worker_waits.get(worker).is_some_and(|read| {
                        active.is_some_and(|task| task.task_id == read.task) && read.waiting
                    }) {
                        return None;
                    }
                    Some(current)
                } else if matches!(event, DirectorEvent::SupervisorStalled { .. }) {
                    let evidence = evidence.clone().unwrap_or_default();
                    self.supervisor_stall_event_is_current(
                        event,
                        &unfiltered_data,
                        &evidence,
                        &session_progress,
                    )
                        .then(|| event.clone())
                } else {
                    revalidate_event_for_delivery_with_focus(
                        event,
                        &unfiltered_data,
                        &self.supervisor_name,
                        focused_epic_id.as_deref(),
                    )
                }
            })
            .collect();

        // cas-979c: an idle-factory wake that did not survive delivery never
        // reached the supervisor, so it must not keep its ready-set key.
        let is_idle_wake = DirectorEvent::is_idle_factory_wake;
        if events.iter().any(is_idle_wake) && !delivery_events.iter().any(is_idle_wake) {
            self.release_undelivered_idle_wake();
        }

        // cas-09d0: tasks that are Open but have an unmet `Blocks` dependency
        // must not be counted as "dispatchable" — see `compute_gated_task_ids`.
        let non_closed_ids = non_closed_task_ids(&unfiltered_data);
        let gated_task_ids =
            crate::factory::director::compute_gated_task_ids(&non_closed_ids, &blocks_deps);

        let mut prompts: Vec<Prompt> = Vec::with_capacity(delivery_events.len());
        // Readiness belongs to the delivery, not the worker's idle/park state.
        // Render it before reminder/liveness relays and consume the same tip
        // dedupe used by parked CI signals.
        let active_ready_ids: HashSet<_> = merge_alerts.values()
            .filter(|ready| ready.worker.is_some()).map(|ready| ready.evidence.task_id.clone()).collect();
        for task_id in &active_ready_ids {
            let ready = merge_alerts.remove(task_id).expect("ready delivery was just observed");
            let Some(worker) = ready.worker.as_deref() else { continue; };
            if !self.director_data.agents.iter().any(|agent| agent.name == worker)
                || self.event_detector.is_worker_held(worker)
            { continue; }
            if !unfiltered_data
                .merge_pipeline_states
                .get(task_id)
                .is_some_and(cas_factory::MergePipelineState::is_merge_in_flight)
                && let Some(prompt) = merge_alert::ready_prompt(&ready, &unfiltered_data, &self.supervisor_name, self.supervisor_cli)
                && merge_alert::admit_ready(&self.cas_dir, &ready)
                && self.event_detector.merge_alert_should_emit(task_id, &ready.tip, ready.ci)
            {
                prompts.push(prompt);
            }
        }
        for event in &delivery_events {
            let refreshed_qa;
            let event = if let DirectorEvent::QaWalkAttention { key, .. } = event {
                let Some(advisory) = qa_progress.as_ref().and_then(|report|
                    report.advisories.iter().find(|advisory| &advisory.key == key)) else { continue; };
                refreshed_qa = DirectorEvent::QaWalkAttention { key: advisory.key.clone(), text: advisory.text.clone() };
                &refreshed_qa
            } else { event };
            if let DirectorEvent::WorkerIdle { active_task: Some(task), .. } = event
                && active_ready_ids.contains(&task.task_id)
            { continue; }
            // cas-d4ae: taskless idle and escalated stall events are factory
            // health incidents, not ordinary one-shot director chatter.  The
            // daemon persists and wakes the owning supervisor through its
            // durable attention relay below.  Do not also generate the old
            // direct prompt or one incident would reach the supervisor twice.
            if matches!(
                event,
                DirectorEvent::WorkerIdle {
                    active_task: None,
                    ..
                } | DirectorEvent::WorkerStalled { escalate: true, .. }
                    | DirectorEvent::SupervisorStalled { .. }
            ) {
                continue;
            }
            // An actionable merge demand needs completed exact-tip CI and a
            // successful live-target read. Both were computed on the external
            // lane, alongside this delivery read, never on the loop.
            let ready = if let Some(task_id) = merge_alert::task_id(event) {
                let Some(ready) = merge_alerts.remove(task_id) else { continue; };
                if !self.merge_alert_retries.actionable(&ready, merge_now) { continue; }
                Some(ready)
            } else { None };
            let merge_alert_evidence = ready.as_ref().map(|ready| &ready.evidence);

            // cas-dc1b: worker-facing tool names come from the recipient
            // worker's harness, not the session-wide spawn default.
            let worker_cli = crate::factory::director::recipient_worker_cli(event, self.worker_cli, |w| {
                self.harness_for(w)
            });
            if let Some(mut prompt) = generate_prompt_at(
                event,
                &self.director_data,
                &unfiltered_data,
                &self.supervisor_name,
                &self.auto_prompt,
                self.supervisor_cli,
                worker_cli,
                &gated_task_ids,
                merge_alert_evidence,
                snapshot_at,
            ) {
                if let DirectorEvent::WorkerIdle { worker, .. } = event {
                    // cas-223f: observed off the loop beside the delivery read
                    // (cas-3b16: on the blocking lane). A worker it could not
                    // observe is uncertain, and an uncertain prompt is
                    // delivered; it is never observed here, on the loop.
                    let observation = idle_liveness.get(worker).cloned().flatten();
                    if let Some(observation) = observation {
                        if !crate::factory::director::apply_idle_liveness(&mut prompt, worker, &observation)
                        {
                            continue;
                        }
                    }
                }
                if let Some(ready) = ready {
                    prompt.merge_ready = ready.ci == "success";
                    prompt.merge_alert = Some(ready.evidence.clone());
                    if ready.ci == "success"
                        && (unfiltered_data
                            .merge_pipeline_states
                            .get(&ready.evidence.task_id)
                            .is_some_and(cas_factory::MergePipelineState::is_merge_in_flight)
                            || !merge_alert::admit_ready(&self.cas_dir, &ready))
                    {
                        continue;
                    }
                    if !self.event_detector.merge_alert_should_emit(
                        &ready.evidence.task_id, &ready.tip, ready.ci,
                    ) { continue; }
                    if matches!(ready.ci, "failure" | "unknown") {
                        let prefix = self.supervisor_cli.backend().capabilities().tool_prefix;
                        let decision = if ready.lookup_throttled() {
                            "CI lookup throttled for 10 minutes; CI was not read, so it is not known to be missing. Supervisor decision needed: wait for the GitHub backoff to clear and let Cassy read again, or confirm CI on GitHub before merging."
                        } else if ready.ci == "unknown" {
                            "CI unknown for 10 minutes. Supervisor decision needed: inspect the missing workflow or unavailable CI service and confirm appropriate validation before merging."
                        } else {
                            "CI failed. Supervisor decision needed: rerun CI if infrastructure failed, or request repair if the delivery failed."
                        };
                        let source = if ready.ci_source.is_empty() { String::new() }
                            else { format!("\nCI read: {}", ready.ci_source) };
                        let text = format!(
                            "{decision}\nTask {} on {} at {}.{source}\n{} unmerged commit(s) vs {} at {}.\nLive task: `{prefix}task action=show id={}`",
                            ready.evidence.task_id, ready.evidence.factory_branch, ready.tip,
                            ready.evidence.unmerged_count, ready.evidence.checked_epic_ref,
                            ready.evidence.epic_sha, ready.evidence.task_id,
                        );
                        if let DirectorEvent::WorkerIdle { worker, .. } = event {
                            prompt.text = crate::factory::director::with_response_instructions(&text, worker, self.supervisor_cli);
                        }
                    } else {
                        prompt.text = format!("READY TO MERGE — CI completed successfully for delivery {}.\n{}", ready.tip, prompt.text);
                    }
                }
                if let DirectorEvent::WorkerIdle { worker, active_task: Some(task) } = event
                    && task.task_status == cas_types::TaskStatus::InProgress
                {
                    // Missing refs or an unavailable fresh read still owe one
                    // liveness relay, not an unbounded relay every retry minute.
                    let read = worker_waits.get(worker).filter(|read| read.task == task.task_id);
                    let Some(report) = self.merge_alert_retries
                        .admit_idle(&self.cas_dir, worker, &task.task_id, read) else { continue; };
                    if report && let Some(completion) = read.and_then(|read| read.completion.as_ref()) {
                        prompt.text = format!("{}\n{}", completion.detail(), prompt.text);
                    }
                }
                prompts.push(prompt);
            }
        }

        let sweep_data = delivery_state_is_authoritative.then_some(unfiltered_data);
        (delivery_events, prompts, sweep_data)
    }

    /// Refresh a state-bearing prompt and its body at the narrowest point before
    /// transport injection. The caller must deliver this same mutated prompt.
    /// Batch revalidation happens earlier in the tick; a worker
    /// assignment, epic close, subtask reopen, or — cas-6eab (GH #74) — the
    /// merge this alert is asking for may all land after that snapshot and
    /// before this prompt's turn in the delivery loop. The merge case is not
    /// hypothetical: `handle_epic_change` runs merges inside the very same
    /// tick, between prompt generation and this loop.
    ///
    /// Always a fresh read. Failure to load authoritative state is
    /// uncertainty: deliver. Never remove a legitimate notification based on
    /// cached data. The daemon runs the same check as a `RevalidateFresh` job
    /// ([`DeliverabilityRequest`], cas-223f); this synchronous form reads on
    /// the caller's thread.
    pub fn refresh_prompt_for_delivery(&self, prompt: &mut Prompt) -> bool {
        self.deliverability_request()
            .read(self.director_stores.as_ref(), std::slice::from_mut(prompt))
            .first()
            .copied()
            .unwrap_or(true)
    }

    /// The main checkout every `factory/*` and `epic/*` branch lives in — the
    /// same derivation used by the send-time merge freshness check above and
    /// by `close_ops`/`director.rs` (`.cas`'s parent).
    pub(super) fn delivery_repo_root(&self) -> std::path::PathBuf {
        self.cas_dir.parent().unwrap_or(&self.cas_dir).to_path_buf()
    }

    /// Refresh Cassy data from stores and detect state changes
    ///
    /// Returns the detected events. Prompt generation happens later, at
    /// delivery time, against a fresh snapshot (see
    /// `revalidate_and_prompt_for_delivery`) — this method used to also
    /// build a `Vec<Prompt>` here, but every caller discarded it (the daemon
    /// tick regenerates prompts from the delivery-revalidated events; the
    /// other two callers ignore the whole `Result`), so it was pure wasted
    /// work on every refresh. Removed rather than kept as a second,
    /// drift-prone prompt-generation path (cas-627f).
    pub fn refresh_data(&mut self) -> anyhow::Result<Vec<DirectorEvent>> {
        // cas-ee9ab: the daemon loop runs the read on a background thread
        // (`DirectorRefreshRequest::read`) and applies it on a later pass.
        // Other callers read and apply in one go.
        let load = self
            .director_refresh_request()
            .read(self.director_stores.as_ref());
        // Synchronous callers resolve the git half of the stall evidence
        // here too; the daemon runs it as a `CiStatus` job instead.
        self.resolve_snapshot_ci(&load);
        let events = self.apply_director_refresh(load);
        // The daemon writes a changed stall tracker on its store worker;
        // a synchronous refresh writes it here.
        if let Some((path, tracker)) = self.take_supervisor_stall_write()
            && let Err(error) = persist_session_metadata_supervisor_stall_at(&path, &tracker)
        {
            tracing::warn!(%error, "failed to persist supervisor stall metric");
        }
        if let Some((cas_dir, session, workers)) = self.take_phantom_teardowns() {
            queue_phantom_worker_teardowns(&cas_dir, &session, &workers);
        }
        events
    }

    /// Factory loop v2 (cas-223f): stall confirmation asks for worker
    /// health probes instead of running them on the caller's thread. The
    /// daemon loop turns this on and runs the probes as jobs.
    pub fn set_deferred_worker_health_probes(&mut self, deferred: bool) {
        self.event_detector.set_deferred_health_probes(deferred);
    }

    /// Worker health probes the detector asked for since the last call.
    pub fn take_worker_health_requests(
        &mut self,
    ) -> Vec<crate::factory::director::WorkerHealthRequest> {
        self.event_detector.take_worker_health_requests()
    }

    /// Apply a finished worker health probe.
    pub fn apply_worker_health_report(&mut self, report: crate::factory::director::WorkerHealthReport) {
        self.event_detector.apply_worker_health_report(report);
    }

    /// A worker health probe that will not report; ask again next tick.
    pub fn clear_worker_health_probe(&mut self, worker: &str, task: &str) {
        self.event_detector.clear_worker_health_probe(worker, task);
    }

    pub(super) fn detect_supervisor_stall(&mut self) -> Option<DirectorEvent> {
        self.detect_supervisor_stall_at(Utc::now())
    }

    pub(super) fn detect_supervisor_stall_at(&mut self, now: DateTime<Utc>) -> Option<DirectorEvent> {
        if self.worker_host { return None; }
        use cas_store::ReminderStatus;

        let session = self.factory_session.as_deref()?;
        // cas-3b16: the session metadata arrived with the snapshot job; this
        // only looks it up. The tracker this process last computed wins over
        // the file, whose write may not have landed yet.
        let (last_call, file_tracker) = self.session_progress.progress.clone()?;
        let mut tracker = self.supervisor_stall_tracker.clone().unwrap_or(file_tracker);
        let before = tracker.clone();
        // cas-223f: the git, CI and task-store evidence arrived with the
        // snapshot; this only looks it up.
        let evidence = delivery_evidence::combine(&self.parked_facts, &self.git_evidence.git);
        let actionable = if self.session_progress.awaiting_operator {
            None
        } else {
            self.supervisor_actionable_from_evidence(
                &self.unfiltered_director_data,
                &evidence,
                &self.session_progress,
                now,
            )
        };
        let supervisor_ids = self
            .unfiltered_director_data
            .agents
            .iter()
            .filter(|agent| agent.name == self.supervisor_name)
            .map(|agent| agent.id.as_str())
            .collect::<HashSet<_>>();
        let window_end = now + chrono::Duration::seconds(self.supervisor_stall_after_secs as i64);
        let covering_reminder = self.unfiltered_director_data.reminders.iter().any(|reminder| {
            reminder.status == ReminderStatus::Pending
                && reminder
                    .session_id
                    .as_deref()
                    .map(|id| id == session)
                    .unwrap_or(true)
                && (supervisor_ids.contains(reminder.target_id.as_str())
                    || reminder.target_id == self.supervisor_name)
                && reminder
                    .trigger_at
                    .is_some_and(|at| at >= now && at <= window_end)
        });
        let observation = tracker.observe(
            actionable,
            last_call.or(self.session_created_at),
            covering_reminder,
            now,
            self.supervisor_stall_after_secs,
        );
        if tracker != before {
            // Written off the loop: the daemon hands it to the store worker,
            // a synchronous refresh writes it in place.
            let path = crate::factory::session::metadata_path(session);
            self.pending_supervisor_stall_write = Some((path, tracker.clone()));
        }
        self.supervisor_stall_tracker = Some(tracker);
        observation.wake.map(|next_step| DirectorEvent::SupervisorStalled {
            next_step,
            occurrence: now.to_rfc3339(),
            actionable_idle_secs: observation.actionable_idle_secs,
            operator_page_episode: observation.operator_page_episode,
        })
    }

    /// cas-979c: forget the ready-set key of an idle-factory wake that was
    /// dropped before delivery, and queue the tracker for the session file.
    pub fn release_undelivered_idle_wake(&mut self) {
        let (Some(tracker), Some(session)) =
            (self.supervisor_stall_tracker.as_mut(), self.factory_session.as_deref())
        else {
            return;
        };
        if tracker.release_undelivered_idle_wake() {
            let path = crate::factory::session::metadata_path(session);
            self.pending_supervisor_stall_write = Some((path, tracker.clone()));
        }
    }

    pub(super) fn supervisor_stall_event_is_current(
        &self,
        event: &DirectorEvent,
        data: &DirectorData,
        evidence: &delivery_evidence::DeliveryEvidenceMap,
        session_progress: &SessionProgressRead,
    ) -> bool {
        let DirectorEvent::SupervisorStalled {
            next_step,
            occurrence,
            actionable_idle_secs,
            ..
        } = event
        else {
            return false;
        };
        if self.factory_session.is_none() || session_progress.awaiting_operator
            || *actionable_idle_secs < self.supervisor_stall_after_secs.max(60) {
            return false;
        }
        // cas-979c: the relay would drop it; the caller releases its key.
        if session_progress.idle_wake_blocked
            && matches!(next_step, crate::factory::director::SupervisorActionableState::IdleFactoryReadyWork { .. })
        {
            return false;
        }
        // cas-3b16: read with the fresh delivery read, off the loop.
        let Some((last_call, _)) = session_progress.progress.clone() else {
            return false;
        };
        let Ok(detected_at) = occurrence.parse::<DateTime<Utc>>() else {
            return false;
        };
        if last_call.is_some_and(|last| last > detected_at) {
            return false;
        }
        self.supervisor_actionable_from_evidence(data, evidence, session_progress, Utc::now())
            .is_some_and(|fresh| fresh.same_step(next_step))
    }

    /// The supervisor's next action over `data`, classifying parked
    /// deliveries from precomputed evidence (cas-223f). No IO. Delivery
    /// evidence carries its own holds, so an unreadable hold set still lets
    /// merge and close prompts through (cas-f497).
    fn supervisor_actionable_from_evidence(
        &self,
        data: &DirectorData,
        evidence: &delivery_evidence::DeliveryEvidenceMap,
        session_progress: &SessionProgressRead,
        now: DateTime<Utc>,
    ) -> Option<crate::factory::director::SupervisorActionableState> {
        let no_holds = HashSet::new();
        supervisor_actionable_state_with_classifiers(
            data,
            self.epic_state.epic_id().or(self.current_epic_id.as_deref()),
            &self.supervisor_name,
            session_progress.held_workers.as_ref().unwrap_or(&no_holds),
            |task, worker| delivery_evidence::evidence_delivery(evidence, task, worker),
            |task, _factory_branch, target_branch, _factory_tip| {
                delivery_evidence::evidence_merged_close_blocked(evidence, task, target_branch)
            },
            |task, worker| delivery_evidence::evidence_hold(evidence, task, worker),
        )
        .filter(|state| {
            use crate::factory::director::{
                SupervisorActionableState, supervisor_reminder_watches_epic_release,
            };
            match state {
                SupervisorActionableState::AssembleGatePipeline { epic_id } => {
                    session_progress.assembled_epic.as_deref() != Some(epic_id.as_str())
                        && !session_progress.release_waits.iter().any(|wait| {
                            wait.epic == *epic_id && wait.due > now
                                && wait.confirmed(&self.git_evidence)
                        })
                        && !supervisor_reminder_watches_epic_release(
                            data,
                            &self.supervisor_name,
                            self.factory_session.as_deref(),
                            epic_id,
                            now,
                        )
                }
                _ => true,
            }
        })
        // cas-2f10: beside a crown holder, idle ready work still wakes this
        // supervisor, sent to the holder for a share.
        .map(|state| match state {
            crate::factory::director::SupervisorActionableState::IdleFactoryReadyWork { tasks, .. } => {
                crate::factory::director::SupervisorActionableState::IdleFactoryReadyWork {
                    tasks,
                    crown_holder: session_progress.crown_peer.clone(),
                }
            }
            // cas-25ad: merges into trunk are the crown holder's (G-177).
            other => match &session_progress.crown_peer {
                Some(holder) => crate::factory::director::beside_crown(other, holder, &session_progress.crown_merges),
                None => other,
            },
        })
    }

    /// Route worker panes whose registry rows are all non-live through the normal shutdown path.
    ///
    /// Uses the shared [`cas_runtime::agent_liveness`] classifier
    /// so pane grid, worker_status, and agent_list cannot disagree about dead
    /// workers. Names with **no** registry row yet are kept (spawn race).
    /// The snapshot job classified `phantoms` (cas-4491f: the liveness check
    /// reads `/proc`, so not here). Their teardown requests are queued off
    /// the loop ([`Self::take_phantom_teardowns`]).
    pub(in crate::factory) fn reconcile_phantom_worker_panes_from(
        &mut self,
        phantoms: Vec<PhantomWorkerTarget>,
    ) {
        // A pane closed since the job read is no longer anyone's to drop.
        let to_drop: Vec<PhantomWorkerTarget> = phantoms
            .into_iter()
            .filter(|target| {
                self.worker_names.contains(&target.name)
                    && self.phantom_worker_target(&target.name) == *target
            })
            .collect();

        if to_drop.is_empty() {
            return;
        }

        if self.factory_session.is_none() {
            tracing::warn!(workers = ?to_drop, "stale worker panes retained: no factory session to queue teardown");
            return;
        }
        self.pending_phantom_teardowns = to_drop;
    }

    pub fn phantom_worker_target(&self, name: &str) -> PhantomWorkerTarget {
        PhantomWorkerTarget {
            name: name.to_string(),
            process_group_id: self.mux.pane_process_group_id(name),
            harness_session_id: self
                .mux
                .get(name)
                .and_then(|pane| pane.harness_session_id()),
        }
    }

    /// Phantom worker panes waiting for their teardown requests:
    /// `(cas_dir, factory_session, workers)`.
    pub fn take_phantom_teardowns(
        &mut self,
    ) -> Option<(PathBuf, String, Vec<PhantomWorkerTarget>)> {
        if self.pending_phantom_teardowns.is_empty() {
            return None;
        }
        let session = self.factory_session.clone()?;
        Some((
            self.cas_dir.clone(),
            session,
            std::mem::take(&mut self.pending_phantom_teardowns),
        ))
    }

    /// Get the director data
    /// Replace the cached director snapshot (tests: a stale cache).
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_director_data_for_test(&mut self, data: DirectorData) {
        self.director_data = data.clone();
        self.unfiltered_director_data = data;
    }

    pub fn director_data(&self) -> &DirectorData {
        &self.director_data
    }

    /// The snapshot before epic-focus filtering (cas-0098b autostaff).
    pub fn unfiltered_director_data(&self) -> &DirectorData {
        &self.unfiltered_director_data
    }

    pub fn worker_attention_episode_start(
        &self,
        event: &DirectorEvent,
    ) -> Option<chrono::DateTime<chrono::Utc>> {
        self.event_detector.worker_attention_episode_start(event)
    }
}

/// Task ids from `data` that are NOT in a Closed state — the "still open"
/// universe `compute_gated_task_ids` checks a Blocks-dependency's blocker
/// against (cas-09d0). `ready_tasks`/`in_progress_tasks` only ever contain
/// non-closed statuses already (see `director.rs::load_with_stores`'s
/// bucketing switch), but `epic_tasks` is populated unconditionally — EVERY
/// epic lands there regardless of status, including `Closed` (cas-a91b
/// review finding). Without filtering epic_tasks here, a task blocked by an
/// already-CLOSED epic was incorrectly still counted as "non-closed" and
/// stayed gated forever — over-excluding a task that `TaskStore::list_ready()`
/// (`blocker.status != 'closed'`) would correctly treat as ready. Split out
/// as a standalone function so it's testable against a plain `DirectorData`
/// literal, without needing real stores.
pub(super) fn non_closed_task_ids(data: &DirectorData) -> HashSet<&str> {
    data.ready_tasks
        .iter()
        .chain(data.in_progress_tasks.iter())
        .chain(data.epic_tasks.iter().filter(|e| {
            !matches!(
                e.status,
                cas_types::TaskStatus::Closed | cas_types::TaskStatus::Cancelled
            )
        }))
        .map(|t| t.id.as_str())
        .collect()
}

pub(super) fn merge_director_data_preserving_git(
    previous: &DirectorData,
    mut loaded: DirectorData,
    git_due: bool,
) -> DirectorData {
    if !git_due && previous.git_loaded {
        loaded.changes = previous.changes.clone();
        loaded.git_loaded = true;
    }
    loaded
}

pub(super) fn unfiltered_snapshot_from(data: &DirectorData) -> DirectorData {
    DirectorData {
        ready_tasks: data.ready_tasks.clone(),
        in_progress_tasks: data.in_progress_tasks.clone(),
        epic_tasks: data.epic_tasks.clone(),
        agents: data.agents.clone(),
        agent_id_to_name: data.agent_id_to_name.clone(),
        activity: Vec::new(),
        changes: Vec::new(),
        git_loaded: false,
        reminders: data.reminders.clone(),
        epic_closed_counts: data.epic_closed_counts.clone(),
        start_gated_task_ids: data.start_gated_task_ids.clone(),
        merge_pipeline_states: data.merge_pipeline_states.clone(),
    }
}

/// The pane observed by a snapshot, never a name to resolve after a relaunch.
/// A retirement names only its launch's session, with no process group.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhantomWorkerTarget {
    pub name: String,
    pub process_group_id: Option<u32>,
    pub harness_session_id: Option<String>,
}

impl PhantomWorkerTarget {
    pub fn should_keep(&self, agents: &[cas_types::Agent]) -> bool {
        self.should_keep_with_table(agents, &cas_runtime::agent_liveness::RealProcessTable)
    }

    pub fn should_keep_with_table(
        &self,
        agents: &[cas_types::Agent],
        table: &dyn cas_runtime::agent_liveness::ProcessTable,
    ) -> bool {
        cas_runtime::agent_liveness::should_keep_worker_pane_with_table(
            &self.name,
            agents.iter().filter(|agent| {
                self.harness_session_id.as_deref().is_none_or(|session| {
                    agent.id == session || agent.cc_session_id.as_deref() == Some(session)
                })
            }),
            table,
        )
    }
}

/// Queue a forced shutdown for each phantom worker pane (cas-e98e, cas-ca69)
/// unless one is already queued. Spawn-queue reads and writes, so the daemon
/// runs it on its store worker (cas-4491f).
pub fn queue_phantom_worker_teardowns(
    cas_dir: &std::path::Path,
    factory_session: &str,
    to_drop: &[PhantomWorkerTarget],
) {
    let Ok(queue) = crate::store::open_spawn_queue_store(cas_dir) else {
        tracing::warn!(workers = ?to_drop, "stale worker panes retained: shutdown queue unavailable");
        return;
    };
    let queued = queue.peek(512).unwrap_or_default();
    for target in to_drop {
        // No observed process means there is nothing safe to signal.
        if target.process_group_id.is_none() {
            continue;
        }
        let name = &target.name;
        if queued.iter().any(|request| {
            request.action == cas_store::SpawnAction::Shutdown
                && request.factory_session.as_deref() == Some(factory_session)
                && request.worker_names.iter().any(|target| target == name)
        }) {
            continue;
        }
        let Ok(generation) = serde_json::to_string(target) else {
            continue;
        };
        match queue.enqueue_scoped_shutdown(name, &generation, Some(factory_session)) {
            Ok(request_id) => {
                tracing::warn!(worker = %name, request_id, "cas-ca69: non-live worker pane retained until forced shutdown reaps its process tree")
            }
            Err(error) => {
                tracing::error!(worker = %name, %error, "stale worker pane retained because teardown request could not be queued")
            }
        }
    }
}
