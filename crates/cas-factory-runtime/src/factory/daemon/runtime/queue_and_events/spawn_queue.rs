use super::{append_spawn_audit, report_provision_failure};
use super::shutdown::{
    cancel_targeted_in_flight_spawn,
    enqueue_spawn_cancelled_notice,
    record_shutdown_outcome,
    releasable_task_ids,
    shutdown_targets,
    spawn_predates_shutdown,
    take_spawn_cancellation,
};
use super::spawn_verification::{
    enqueue_spawn_outcome_notice,
    notify_supervisor_or_defer,
    record_terminal_spawn_state,
    report_spawn_warnings,
};
use crate::store::{SpawnAction, open_agent_store, open_prompt_queue_store};
use crate::factory::daemon::{FactoryDaemon, PendingSpawn, SpawnVerification};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// cas-2702: hard ceiling on background worktree provisioning. Generous enough
/// for a cold `git worktree add` on a large repo, short enough that a hung git
/// process cannot wedge the spawn queue for a whole session.
const SPAWN_PROVISION_TIMEOUT: Duration = Duration::from_secs(300);

/// cas-8a12: how long a recycle waits for the close or detached build that
/// refused it before the supervisor hears about the stuck owner.
const RECYCLE_OWNER_HOLD: Duration = Duration::from_secs(600);

/// cas-dc08 (N1): the worker-name registry read has a 5 s Git budget plus the stores.
const SPAWN_NAME_CHECK_TIMEOUT: Duration = Duration::from_secs(15);

/// cas-2702: how often the daemon inspects the queue for rows it never drained.
const SPAWN_QUEUE_STALL_SCAN_INTERVAL: Duration = Duration::from_secs(30);

/// cas-2702: age at which an undrained queue row is reported as stalled.
pub(in super::super) const SPAWN_QUEUE_STALL_AGE_SECS: i64 = 60;

/// Age at which an undrained row for an ended factory session is dropped.
pub(in super::super) const SPAWN_QUEUE_ORPHAN_AGE_SECS: i64 = 24 * 60 * 60;

/// Select the next control action without allowing a slow worker spawn to
/// wedge shutdown. Ordinary actions remain FIFO and wait for the in-flight
/// spawn; shutdown is allowed to jump that queue so it can cancel the spawn.
pub(super) fn take_next_pending_spawn(
    pending: &mut VecDeque<PendingSpawn>,
    spawn_in_flight: bool,
) -> Option<PendingSpawn> {
    if !spawn_in_flight {
        return pending.pop_front();
    }
    let shutdown_index = pending.iter().position(|action| {
        matches!(
            action,
            PendingSpawn::Shutdown { .. } | PendingSpawn::Recycle { .. }
        )
    })?;
    pending.remove(shutdown_index)
}

/// cas-2702 (GH #59): a background provisioning task that never returns keeps
/// `spawn_task` occupied, and `take_next_pending_spawn` refuses to pop while a
/// spawn is in flight — so every later request accumulates silently for the
/// rest of the session. Provisioning is bounded so the consumer always
/// recovers and the supervisor always learns why.
pub(super) fn spawn_provisioning_timed_out(started_at: Instant, now: Instant, timeout: Duration) -> bool {
    now.saturating_duration_since(started_at) >= timeout
}

/// cas-73b5: how a dequeued-but-unrun action reads when a spawn-queue restart
/// drops it: (description, originating queue request, whether it holds one
/// of the `spawning_count` slots taken at dequeue).
pub(super) fn describe_pending_spawn(pending: &PendingSpawn) -> (String, Option<i64>, bool) {
    match pending {
        PendingSpawn::Anonymous { request_id, .. } => {
            ("queued spawn of one worker".to_string(), *request_id, true)
        }
        PendingSpawn::Named {
            request_id, name, ..
        } => (format!("queued spawn of '{name}'"), *request_id, true),
        PendingSpawn::Shutdown {
            request_id,
            count,
            names,
            ..
        } => {
            let target = if names.is_empty() {
                format!("count={}", count.unwrap_or(0))
            } else {
                names.join(", ")
            };
            (format!("queued shutdown of {target}"), *request_id, false)
        }
        PendingSpawn::Respawn(name) => (format!("queued respawn of '{name}'"), None, false),
        PendingSpawn::Recycle {
            request_id, name, ..
        } => (
            format!("queued recycle of '{name}'"),
            Some(*request_id),
            false,
        ),
        PendingSpawn::Shell { name, .. } => (format!("queued shell pane '{name}'"), None, false),
        PendingSpawn::KillShell { name } => (
            format!("queued removal of shell pane '{name}'"),
            None,
            false,
        ),
    }
}

/// cas-73b5: the loop-status outcome and the supervisor message for a
/// spawn-queue restart that dropped `dropped`.
pub(super) fn spawn_queue_reset_report(
    at: chrono::DateTime<chrono::Utc>,
    requester: &str,
    dropped: &[String],
) -> (String, String) {
    let at = at.to_rfc3339();
    if dropped.is_empty() {
        (
            format!(
                "{at} (requested by {requester}): nothing was in flight; the queue keeps draining"
            ),
            "Spawn queue restarted. Nothing was in flight inside the daemon; requests still in \
             spawn_queue keep draining."
                .to_string(),
        )
    } else {
        let list = dropped.join("; ");
        (
            format!("{at} (requested by {requester}): dropped {list}"),
            format!(
                "Spawn queue restarted. These dequeued actions were dropped and did not run; \
                 re-issue the ones you still want: {list}."
            ),
        )
    }
}

/// cas-2702 (GH #58): pending queue rows this daemon has not drained. A healthy
/// row lives for at most one poll interval, so anything older than `min_age` is
/// an anomaly worth reporting — most often a request enqueued against a
/// different factory session than the one the daemon is running.
///
/// Not deduplicated: a row reported at 60 s still has to reach the 24 h orphan
/// check, so the caller suppresses repeat notices and not the row.
pub(in super::super) fn stalled_spawn_requests<'a>(
    pending: &'a [cas_store::SpawnRequest],
    now: chrono::DateTime<chrono::Utc>,
    min_age: chrono::Duration,
) -> Vec<&'a cas_store::SpawnRequest> {
    pending
        .iter()
        .filter(|request| {
            request.processed_at.is_none()
                && now.signed_duration_since(request.created_at) >= min_age
        })
        .collect()
}

/// A queued row no daemon will ever dequeue: it targets another factory
/// session that has ended (`session_exists` is false) and has waited at
/// least [`SPAWN_QUEUE_ORPHAN_AGE_SECS`].
pub(in super::super) fn spawn_request_orphaned(
    request: &cas_store::SpawnRequest,
    session: &str,
    now: chrono::DateTime<chrono::Utc>,
    session_exists: impl Fn(&str) -> bool,
) -> bool {
    request.factory_session.as_deref().is_some_and(|target| target != session && !session_exists(target))
        && now.signed_duration_since(request.created_at)
            >= chrono::Duration::seconds(SPAWN_QUEUE_ORPHAN_AGE_SECS)
}

impl FactoryDaemon {
    /// Apply a supervisor's `restart_spawn_queue` request (cas-73b5, GH #970).
    ///
    /// Restarts the daemon's spawn pipeline in place, without touching any
    /// pane. The in-flight provisioning is abandoned, and actions already
    /// dequeued but not yet run are dropped and named to the supervisor to
    /// re-issue. Rows still in `spawn_queue` keep draining on the next poll,
    /// and every stalled row may be reported again. Returns the outcome
    /// recorded in the daemon's loop status.
    pub(in super::super) fn apply_spawn_queue_reset(
        &mut self,
        request: &crate::factory_daemon_health::SpawnQueueResetRequest,
    ) -> String {
        let mut dropped: Vec<String> = Vec::new();
        let request_label =
            |id: Option<i64>| id.map(|id| format!(" (request {id})")).unwrap_or_default();

        if let Some((pending_name, request_id, _, pending_task_id, handle)) = self.spawn_task.take()
        {
            self.spawn_started_at = None;
            if let Some(cancellation) = self.spawn_cancellation.take() {
                cancellation.cancel();
            }
            handle.abort();
            self.app.remove_pending_worker(&pending_name);
            take_spawn_cancellation(&mut self.cancelled_spawns, &pending_name);
            if let Some(ref task_id) = pending_task_id {
                crate::factory::app::render_and_ops::epic_workers::release_preassign_if_bound(
                    self.app.cas_dir(),
                    task_id,
                    &pending_name,
                );
            }
            crate::factory::app::render_and_ops::epic_workers::release_worker_task_bindings(
                self.app.cas_dir(),
                &pending_name,
            );
            self.app.spawning_count = self.app.spawning_count.saturating_sub(1);
            // The pending boot pane left the layout: resize the remaining PTYs to
            // their new slots (cas-06a2). A no-op when a worker pane replaced it.
            let _ = self.app.sync_pane_sizes();
            append_spawn_audit(
                self.app.cas_dir(),
                &self.session_name,
                request_id,
                Some(&pending_name),
                "provision",
                "cancelled",
                "Abandoned by a supervisor spawn-queue restart; remove any partial worktree/branch for this worker before re-issuing.",
            );
            dropped.push(format!(
                "in-flight spawn of '{pending_name}'{}",
                request_label(request_id)
            ));
        }

        for pending in std::mem::take(&mut self.pending_spawns) {
            let (description, request_id, holds_spawn_slot) = describe_pending_spawn(&pending);
            if holds_spawn_slot {
                self.app.spawning_count = self.app.spawning_count.saturating_sub(1);
            }
            let worker = match &pending {
                PendingSpawn::Named { name, .. } => Some(name.as_str()),
                _ => None,
            };
            append_spawn_audit(
                self.app.cas_dir(),
                &self.session_name,
                request_id,
                worker,
                "dequeue",
                "cancelled",
                &format!("{description}: dropped by a supervisor spawn-queue restart"),
            );
            dropped.push(format!("{description}{}", request_label(request_id)));
        }

        self.reported_stalled_spawn_requests.clear();
        self.last_spawn_queue_stall_scan = None;
        let mut ingress = std::mem::take(&mut self.queue_jobs.spawn_ingress);
        ingress.cancel(&mut self.queue_jobs, "Supervisor spawn-queue restart", false);
        self.queue_jobs.spawn_ingress = ingress;

        let (outcome, message) =
            spawn_queue_reset_report(chrono::Utc::now(), &request.requester, &dropped);
        tracing::warn!(outcome = %outcome, "cas-73b5: spawn queue restarted by supervisor");

        let delivered = open_prompt_queue_store(self.app.cas_dir())
            .map_err(|error| error.to_string())
            .and_then(|queue| {
                queue
                    .enqueue_with_summary(
                        "director",
                        self.app.supervisor_name(),
                        &message,
                        Some(&self.session_name),
                        Some("Spawn queue restarted"),
                    )
                    .map_err(|error| error.to_string())
            });
        match delivered {
            Ok(_) => super::super::delivery::wake_daemon_after_enqueue(self.app.cas_dir()),
            Err(error) => tracing::warn!(
                %error,
                "cas-73b5: could not tell the supervisor what the spawn-queue restart dropped"
            ),
        }
        outcome
    }

    /// Poll the spawn queue and enqueue individual actions (non-blocking).
    ///
    /// Instead of spawning workers synchronously (which blocks the TUI for seconds),
    /// this converts spawn requests into individual PendingSpawn items that are
    /// processed one-per-tick in the main loop.
    pub(in super::super) fn enqueue_spawn_requests(&mut self) -> anyhow::Result<()> {
        let now = Instant::now();
        let scan_stalls = self.last_spawn_queue_stall_scan.is_none_or(|last| {
            now.saturating_duration_since(last) >= SPAWN_QUEUE_STALL_SCAN_INTERVAL
        });
        let request = || super::super::queue_control_jobs::SpawnPollRequest {
            cas_dir: self.app.cas_dir().to_path_buf(),
            session: self.session_name.clone(),
            supervisor: self.app.supervisor_name().to_string(),
            scan_stalls,
            reported: self.reported_stalled_spawn_requests.clone(),
        };
        let mut ingress = std::mem::take(&mut self.queue_jobs.spawn_ingress);
        let submitted = {
            let _enforced_ingress = cas_store::lane_guard::enforce_here();
            ingress.advance(&mut self.queue_jobs, request, now)
        };
        let ready = ingress.take_ready();
        self.queue_jobs.spawn_ingress = ingress;
        if submitted && scan_stalls {
            self.last_spawn_queue_stall_scan = Some(now);
        }
        let Some(batch) = ready else {
            return Ok(());
        };
        let batch = batch.map_err(|error| anyhow::anyhow!("{error}"))?;
        for (id, _) in batch.stalled {
            self.reported_stalled_spawn_requests.insert(id);
        }
        let requests = batch.requests;

        for request in requests {
            match request.action {
                SpawnAction::Spawn => {
                    let request_id = Some(request.id);
                    let count = request.count.unwrap_or(1) as usize;
                    let isolate = request.isolate;
                    // Older queue rows contain one WorkerSpec and retain the
                    // historical clone-for-every-worker behavior. New rows
                    // carry an array: one already-resolved spec/account per
                    // slot, so a heterogeneous batch cannot be flattened by
                    // the daemon boundary.
                    #[derive(serde::Deserialize)]
                    #[serde(untagged)]
                    enum QueuedSpecs {
                        One(cas_mux::WorkerSpec),
                        Many(Vec<cas_mux::WorkerSpec>),
                    }
                    let mut specs: Vec<cas_mux::WorkerSpec> = request
                        .worker_spec
                        .as_deref()
                        .and_then(|json| match serde_json::from_str::<QueuedSpecs>(json) {
                            Ok(QueuedSpecs::One(spec)) => Some(vec![spec]),
                            Ok(QueuedSpecs::Many(specs)) => Some(specs),
                            Err(e) => {
                                tracing::warn!(
                                    "spawn queue: invalid worker_spec JSON ({}); using session default",
                                    e
                                );
                                None
                            }
                        })
                        .unwrap_or_default();
                    for spec in &mut specs {
                        if spec.requester_config_dir.is_none() {
                            spec.requester_config_dir = request.requester_config_dir.clone();
                        }
                        if spec.requester_secure_storage_dir.is_none() {
                            spec.requester_secure_storage_dir =
                                request.requester_secure_storage_dir.clone();
                        }
                    }
                    // MCP and cloud producers validate before enqueueing, but
                    // this daemon also consumes legacy/direct queue rows. Keep
                    // the queue boundary fail-closed so a stale or manually
                    // inserted explicit triple cannot reach worktree/PTY
                    // launch, and report the same routing error to operators.
                    if let Some(error) = specs.iter().find_map(|spec| {
                        cas_factory::validate_explicit(
                            spec,
                            &cas_factory::CapabilitySnapshot::default(),
                        )
                        .err()
                    }) {
                        let detail = format!(
                            "Rejected spawn request {} before launch: {error}",
                            request.id
                        );
                        self.app.set_error(detail.clone());
                        append_spawn_audit(
                            self.app.cas_dir(),
                            &self.session_name,
                            Some(request.id),
                            None,
                            "validate",
                            "failed",
                            &detail,
                        );
                        if let Err(notice_error) = enqueue_spawn_outcome_notice(
                            self.app.cas_dir(),
                            self.app.supervisor_name(),
                            &self.session_name,
                            Some(request.id),
                            "unresolved",
                            None,
                            "validate",
                            false,
                            &detail,
                        ) {
                            tracing::warn!(
                                request_id = request.id,
                                error = %notice_error,
                                "failed to enqueue supervisor-visible routing rejection"
                            );
                        }
                        continue;
                    }
                    let spec_for_slot = |slot: usize| {
                        if specs.len() == 1 {
                            specs.first().cloned()
                        } else {
                            specs.get(slot).cloned()
                        }
                    };
                    // cas-6913: task_id pre-assigns a task to the spawned
                    // worker. The MCP layer (factory_spawn_workers) already
                    // rejects any request where this would be ambiguous
                    // (count != 1 / more than one worker_names entry), so
                    // in practice this loop only ever runs once when
                    // task_id is Some. Defensively `.take()` it anyway so a
                    // future caller that enqueues the store directly with a
                    // multi-worker request can't accidentally assign the
                    // same task to every spawned worker.
                    let mut task_id = request.task_id;
                    if request.worker_names.is_empty() {
                        self.app.spawning_count += count;
                        for slot in 0..count {
                            self.pending_spawns.push_back(PendingSpawn::Anonymous {
                                request_id,
                                isolate,
                                spec: spec_for_slot(slot),
                                task_id: task_id.take(),
                            });
                        }
                    } else {
                        self.app.spawning_count += request.worker_names.len();
                        for (slot, name) in request.worker_names.into_iter().enumerate() {
                            self.pending_spawns.push_back(PendingSpawn::Named {
                                request_id,
                                name,
                                isolate,
                                spec: spec_for_slot(slot),
                                task_id: task_id.take(),
                            });
                        }
                    }
                }
                SpawnAction::Shutdown => {
                    let expected_generation = match request.worker_spec.as_deref() {
                        None => None,
                        Some(json) => match serde_json::from_str::<crate::factory::app::PhantomWorkerTarget>(json) {
                            Ok(target) if request.worker_names.as_slice() == std::slice::from_ref(&target.name)
                                && (target.process_group_id.is_some() || target.harness_session_id.is_some()) => Some(target),
                            _ => {
                                record_terminal_spawn_state(
                                    self.app.cas_dir(), request.id,
                                    cas_store::SpawnLifecycleState::Failed, None,
                                    "Invalid scoped teardown generation; no process stopped",
                                    false,
                                );
                                continue;
                            }
                        },
                    };
                    self.pending_spawns.push_back(PendingSpawn::Shutdown {
                        request_id: Some(request.id),
                        count: request.count.map(|c| c as usize),
                        names: request.worker_names,
                        force: request.force,
                        expected_generation,
                    });
                }
                SpawnAction::Respawn => {
                    for name in request.worker_names {
                        self.pending_spawns.push_back(PendingSpawn::Respawn(name));
                    }
                }
                SpawnAction::Recycle => {
                    let spec = request
                        .worker_spec
                        .as_deref()
                        .and_then(|json| serde_json::from_str::<cas_mux::WorkerSpec>(json).ok());
                    let dead_worker_recovery = request.worker_spec.as_deref()
                        .and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok())
                        .and_then(|value| value.get("dead_worker_recovery").and_then(|value| value.as_bool()))
                        .unwrap_or(false);
                    // Refuse persisted pre-upgrade automatic switches before they
                    // can reach shutdown or respawn. Even null/malformed metadata
                    // belongs to the retired limit-switch path.
                    if request.worker_spec.as_deref()
                        .and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok())
                        .is_some_and(|value| value.get("limit_recycle").is_some())
                    {
                        record_terminal_spawn_state(
                            self.app.cas_dir(), request.id,
                            cas_store::SpawnLifecycleState::Failed, None,
                            "Automatic account switching removed; usage-limited worker kept waiting on its current account.",
                            false,
                        );
                        continue;
                    }
                    for name in request.worker_names {
                        self.pending_spawns.push_back(PendingSpawn::Recycle {
                            request_id: request.id,
                            name,
                            spec: spec.clone(),
                            dead_worker_recovery,
                            stopped: false,
                            hold_until: None,
                        });
                    }
                }
            }
        }

        Ok(())
    }

    // An intentional stop ends only the old launch's watch. Leave an
    // already confirmed request registered while its replacement is pending.
    fn retire_boot_watch(&mut self, name: &str, action: &str) {
        if let Some(verification) = self.spawn_verifications.remove(name)
            && verification.registered_at.is_none()
        {
            append_spawn_audit(
                self.app.cas_dir(),
                &self.session_name,
                verification.request_id,
                Some(name),
                "shutdown",
                "completed",
                &format!("Stopped by a {action} request before registration."),
            );
        }
    }

    /// cas-3766: a dequeued request whose task-queue binding failed has no
    /// worker and will never register. End it FAILED, tell the supervisor which
    /// request it was, and free the slot it holds so the queue keeps draining.
    fn fail_unbound_spawn(
        &mut self,
        request_id: i64,
        worker_name: &str,
        task_id: Option<&str>,
        error: &str,
    ) {
        let detail = format!("Task queue binding failed: {error}");
        self.app.set_error(detail.clone());
        report_provision_failure(
            self.app.cas_dir(),
            &self.session_name,
            self.app.supervisor_name(),
            Some(request_id),
            worker_name,
            task_id,
            &detail,
        );
        self.app.spawning_count = self.app.spawning_count.saturating_sub(1);
    }

    /// cas-dc08 (N1): read the worker and branch registry on a blocking
    /// thread (Git and both stores), bounded so a stuck read cannot hold the
    /// spawn queue. The loop thread does none of that work.
    async fn load_spawn_names(
        &self,
        task_id: Option<&str>,
    ) -> anyhow::Result<crate::factory_isolation::WorkerNameRegistry> {
        let (cas_dir, project, task_id) =
            (self.app.cas_dir().to_path_buf(), self.app.project_path().to_path_buf(), task_id.map(str::to_string));
        let load = tokio::task::spawn_blocking(move || {
            crate::factory::app::render_and_ops::epic_workers::load_spawn_name_registry(
                &cas_dir, &project, task_id.as_deref(),
            )
        });
        match tokio::time::timeout(SPAWN_NAME_CHECK_TIMEOUT, load).await {
            Ok(Ok(loaded)) => loaded.map_err(anyhow::Error::msg),
            Ok(Err(error)) => Err(anyhow::anyhow!("spawn refused: worker name check stopped: {error}. No worker was started.")),
            Err(_) => Err(anyhow::anyhow!("spawn refused: worker name check timed out after {}s. No worker was started.", SPAWN_NAME_CHECK_TIMEOUT.as_secs())),
        }
    }

    /// cas-c7bf: a provisioner of another build fails every spawn the same
    /// way. Drop the queued spawns instead of failing each in turn and tell
    /// the supervisor once. With no live worker, move this daemon onto the
    /// installed build at once; otherwise name the reexec to run.
    async fn recover_from_provision_build_skew(&mut self, detail: &str) {
        let mut dropped = Vec::new();
        for pending in std::mem::take(&mut self.pending_spawns) {
            if !matches!(pending, PendingSpawn::Anonymous { .. } | PendingSpawn::Named { .. }) {
                self.pending_spawns.push_back(pending);
                continue;
            }
            let (description, request_id, holds_spawn_slot) = describe_pending_spawn(&pending);
            if holds_spawn_slot {
                self.app.spawning_count = self.app.spawning_count.saturating_sub(1);
            }
            let worker = match &pending {
                PendingSpawn::Named { name, .. } => Some(name.as_str()),
                _ => None,
            };
            append_spawn_audit(
                self.app.cas_dir(),
                &self.session_name,
                request_id,
                worker,
                "dequeue",
                "cancelled",
                &format!("{description}: dropped, this daemon's build differs from its provisioner"),
            );
            dropped.push(match request_id {
                Some(id) => format!("{description} (request {id})"),
                None => description,
            });
        }
        let dropped = if dropped.is_empty() {
            String::new()
        } else {
            format!(" Dropped {} queued spawn(s); re-issue them after the reexec: {}.", dropped.len(), dropped.join("; "))
        };
        let session = &self.session_name;
        let session = if session.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) {
            session.clone()
        } else {
            format!("'{}'", session.replace('\'', r"'\''"))
        };
        let command = format!("cas factory reexec --session={session}");
        let target = if self.app.worker_names().is_empty() {
            super::super::super::reexec::installed_reexec_target()
        } else {
            Err(anyhow::anyhow!("{} worker(s) are live", self.app.worker_names().len()))
        };
        let (binary, build) = match target {
            Ok(target) => target,
            Err(error) => {
                self.notify_provision_build_skew(format!(
                    "Worker provisioning refused: {detail}. The daemon did not reexec itself ({error:#}). \
                     Run `{command}` to move it onto the installed build.{dropped}"
                ));
                return;
            }
        };
        self.notify_provision_build_skew(format!(
            "Worker provisioning refused: {detail}. No worker is live, so the daemon is re-executing onto the \
             installed build {build} at {} now; the session and its panes stay up, and a refusal follows as \
             its own notice.{dropped}",
            binary.display()
        ));
        // Returns only when the reexec refused; success replaces this image.
        if let Err(error) = self.reexec_onto_installed_build(&binary, &build).await {
            self.app.set_error(format!("Automatic reexec onto {build} refused: {error:#}"));
            self.notify_provision_build_skew(format!(
                "The automatic reexec onto build {build} refused: {error:#}. Run `{command}` once that clears."
            ));
        }
    }

    fn notify_provision_build_skew(&self, message: String) {
        let cas_dir = self.app.cas_dir().to_path_buf();
        let supervisor = self.app.supervisor_name().to_owned();
        let session = self.session_name.clone();
        super::super::store_worker::persist_or_defer("notify supervisor of provision build skew", move || {
            open_prompt_queue_store(&cas_dir)?.enqueue_urgent_with_outcome(
                "director",
                &supervisor,
                &message,
                Some(session.as_str()),
                Some("Factory build differs from its provisioner"),
                Some(cas_store::NotificationPriority::Critical),
                false,
                Some(&cas_store::QueueOrigin::Daemon),
            )?;
            super::super::delivery::wake_daemon_after_enqueue(&cas_dir);
            anyhow::Ok(())
        });
    }

    pub(in super::super) async fn process_pending_spawns(&mut self) {
        self.poll_worker_cleanup_jobs_at(Instant::now());
        // Step 1: Check if in-flight background spawn completed
        let spawn_finished = self
            .spawn_task
            .as_ref()
            .map(|(_, _, _, _, handle)| handle.is_finished())
            .unwrap_or(false);

        // cas-2702 (GH #59): provisioning that never returns must not hold the
        // FIFO hostage. Abandon the generation, tell the supervisor why, and let
        // the queue keep draining.
        // gate[W-17 watchdog]: Spawn worktree provisioning timeout
        if !spawn_finished
            && self.spawn_task.is_some()
            && self.spawn_started_at.is_some_and(|started| {
                spawn_provisioning_timed_out(started, Instant::now(), SPAWN_PROVISION_TIMEOUT)
            })
        {
            let (pending_name, request_id, _, pending_task_id, handle) =
                self.spawn_task.take().unwrap();
            self.spawn_started_at = None;
            if let Some(cancellation) = self.spawn_cancellation.take() {
                cancellation.cancel();
            }
            handle.abort();
            self.app.remove_pending_worker(&pending_name);
            take_spawn_cancellation(&mut self.cancelled_spawns, &pending_name);
            let detail = format!(
                "Worktree provisioning for worker '{pending_name}' did not finish within {} \
                 seconds and was abandoned so the spawn queue keeps draining. Inspect the \
                 repository for a hung git process or a stale lock, remove any partial \
                 worktree/branch for this worker, then re-issue the spawn.",
                SPAWN_PROVISION_TIMEOUT.as_secs()
            );
            tracing::error!(
                worker = %pending_name,
                timeout_secs = SPAWN_PROVISION_TIMEOUT.as_secs(),
                "cas-2702: abandoned wedged spawn provisioning — spawn queue unblocked"
            );
            crate::telemetry::track(
                "factory_worker_spawn_result",
                vec![("success", "false"), ("reason", "provision_timeout")],
            );
            if let Some(ref task_id) = pending_task_id {
                crate::factory::app::render_and_ops::epic_workers::release_preassign_if_bound(
                    self.app.cas_dir(),
                    task_id,
                    &pending_name,
                );
            }
            crate::factory::app::render_and_ops::epic_workers::release_worker_task_bindings(
                self.app.cas_dir(),
                &pending_name,
            );
            append_spawn_audit(
                self.app.cas_dir(),
                &self.session_name,
                request_id,
                Some(&pending_name),
                "provision",
                "timeout",
                &detail,
            );
            self.app.set_error(detail.clone());
            if let Err(error) = enqueue_spawn_outcome_notice(
                self.app.cas_dir(),
                self.app.supervisor_name(),
                &self.session_name,
                request_id,
                &pending_name,
                None,
                "provision",
                false,
                &detail,
            ) {
                tracing::warn!(
                    worker = %pending_name,
                    %error,
                    "cas-2702: failed to enqueue provisioning-timeout notice for the supervisor"
                );
            }
            self.app.spawning_count = self.app.spawning_count.saturating_sub(1);
            // The pending boot pane left the layout: resize the remaining PTYs to
            // their new slots (cas-06a2). A no-op when a worker pane replaced it.
            let _ = self.app.sync_pane_sizes();
            return;
        }

        if spawn_finished {
            let (pending_name, request_id, pending_spec, pending_task_id, handle) =
                self.spawn_task.take().unwrap();
            self.spawn_started_at = None;
            // Remove from pending workers (boot pane transitions to real pane or disappears)
            self.app.remove_pending_worker(&pending_name);
            // cas-7a94 / cas-421c: cancellation is generation-scoped. A
            // shutdown may cancel the currently-building spawn, but a retired
            // name in dead_workers must not cancel a later independent spawn.
            let cancelled = take_spawn_cancellation(&mut self.cancelled_spawns, &pending_name);
            self.spawn_cancellation = None;
            let outcome = handle.await.map(|outcome| {
                outcome.map(|provisioned| {
                    if !cancelled {
                        append_spawn_audit(
                            self.app.cas_dir(),
                            &self.session_name,
                            request_id,
                            Some(&pending_name),
                            "provision",
                            "prepared",
                            &provisioned.receipt,
                        );
                        if let Some(provenance) = &provisioned.base_provenance {
                            append_spawn_audit(
                                self.app.cas_dir(),
                                &self.session_name,
                                request_id,
                                Some(&pending_name),
                                "provision",
                                "base",
                                provenance,
                            );
                        }
                        report_spawn_warnings(
                            self.app.cas_dir(),
                            self.app.supervisor_name(),
                            &self.session_name,
                            request_id,
                            &pending_name,
                            &provisioned.warnings,
                        );
                        for warning in &provisioned.warnings {
                            self.app.set_error(warning.clone());
                        }
                    }
                    if cancelled {
                        provisioned.retire();
                    }
                    provisioned.result
                })
            });
            match outcome {
                Ok(Ok(_)) if cancelled => {
                    crate::telemetry::track(
                        "factory_worker_spawn_result",
                        vec![("success", "false"), ("reason", "cancelled_by_shutdown")],
                    );
                    // Dropping the cancelled provisioned envelope queues cleanup
                    // off-loop, retaining its per-name lease until retirement ends.
                    let cleanup_status = "Best-effort removal of the new worktree, branch and own Git locks is queued off-loop; reused worktrees are preserved.";
                    let visible_error = format!(
                        "Spawn for worker '{pending_name}' was cancelled by shutdown before its \
                         pane registered. {cleanup_status}"
                    );
                    tracing::warn!(
                        worker = %pending_name,
                        cleanup = %cleanup_status,
                        "cas-7a94/cas-421c: in-flight spawn cancelled by shutdown — discarding pane and releasing pre-assign"
                    );
                    append_spawn_audit(
                        self.app.cas_dir(),
                        &self.session_name,
                        request_id,
                        Some(&pending_name),
                        "launch",
                        "cancelled",
                        &visible_error,
                    );
                    self.app.set_error(visible_error);
                    if let Some(ref task_id) = pending_task_id {
                        crate::factory::app::render_and_ops::epic_workers::release_preassign_if_bound(
                            self.app.cas_dir(),
                            task_id,
                            &pending_name,
                        );
                    }
                    crate::factory::app::render_and_ops::epic_workers::release_worker_task_bindings(
                        self.app.cas_dir(),
                        &pending_name,
                    );
                    if let Err(e) = enqueue_spawn_cancelled_notice(
                        self.app.cas_dir(),
                        self.app.supervisor_name(),
                        &self.session_name,
                        &pending_name,
                        &cleanup_status,
                    ) {
                        tracing::warn!(
                            worker = %pending_name,
                            error = %e,
                            "failed to enqueue supervisor-visible spawn cancellation notice"
                        );
                    }
                }
                Ok(Ok(result)) => {
                    // Build per-worker Teams config before finish_worker_spawn adds to worker list
                    let worker_name_for_teams = result.worker_name.clone();
                    let color_idx = self.app.worker_names().len();
                    let teams_config = self.teams.as_ref().map(|t| {
                        use super::super::teams::TeamsManager;
                        t.spawn_config_for(
                            &worker_name_for_teams,
                            "general-purpose",
                            TeamsManager::color_for_index(color_idx),
                            None,
                        )
                    });
                    // Register TUI color to match the Teams color
                    if let Some(ref tc) = teams_config {
                        crate::theme::register_agent_color(&tc.agent_name, &tc.agent_color);
                    }
                    // cas-30c6: the Teams member entry must carry the cwd the
                    // harness was actually bound to. Re-deriving it from the
                    // worktree manager below named a worktree path even for
                    // non-isolated spawns, so the roster could disagree with the
                    // live process about which directory the worker is in.
                    let bound_cwd = result.cwd.clone();
                    let seed_receipt =
                        crate::factory::app::render_and_ops::epic_workers::target_seed_receipt(
                            &result,
                        );
                    if let Some(seed_receipt) = seed_receipt.as_deref() {
                        append_spawn_audit(
                            self.app.cas_dir(),
                            &self.session_name,
                            request_id,
                            Some(&pending_name),
                            "provision",
                            "seeded",
                            &seed_receipt,
                        );
                    }
                    if let Some(warning) = result.target_seed_warning.as_ref() {
                        report_spawn_warnings(
                            self.app.cas_dir(),
                            self.app.supervisor_name(),
                            &self.session_name,
                            request_id,
                            &pending_name,
                            std::slice::from_ref(warning),
                        );
                    }
                    let queued_spawn = cas_store::worker_task_queue_store::SqliteWorkerTaskQueueStore::open(self.app.cas_dir())
                        .and_then(|queues| queues.get(&self.session_name, &pending_name))
                        .map(|queue| queue.revision > 0).unwrap_or(true);
                    let task_id_for_finish = if queued_spawn { None } else { pending_task_id.clone() };
                    // cas-2a49: `finish_worker_spawn` starts the PTY and then
                    // does store and git bookkeeping, so the canary floor is
                    // taken before the call, not after it returns.
                    let launch_floor = crate::factory_hook_canary::launch_floor();
                    match self.app.finish_worker_spawn(
                        result,
                        teams_config,
                        pending_spec,
                        task_id_for_finish,
                    ) {
                        Ok(name) => {
                            self.forget_probe_pane(&name);
                            if let Some(seed_receipt) = seed_receipt.as_deref() {
                                crate::factory::app::queue_worker_target_seed_notice(
                                    self.app.cas_dir(),
                                    &name,
                                    seed_receipt,
                                );
                            }
                            append_spawn_audit(
                                self.app.cas_dir(),
                                &self.session_name,
                                request_id,
                                Some(&name),
                                "launch",
                                "started",
                                "Worker PTY process started; awaiting Cassy registration.",
                            );
                            // cas-28a4 (GH #84): the pre-assignment is confirmed
                            // at REGISTRATION, not here. A launched PTY is not
                            // yet a live agent, and the optimistic prepare-time
                            // bind can be lost before the worker exists — so
                            // `task_id` rides along in the verification record
                            // and `reconcile_spawn_verifications` re-confirms it
                            // (and briefs the worker) once registration proves
                            // the worker is really there.
                            self.spawn_verifications.insert(
                                name.clone(),
                                SpawnVerification {
                                    request_id,
                                    launched_at: Instant::now(),
                                    registered_at: None,
                                    task_id: pending_task_id.clone(),
                                    launched_wall: launch_floor,
                                },
                            );
                            // A worker may reuse a retired name (e.g. a Codex worker
                            // spawned into a Claude worker's old name). Clear it from
                            // the insert-only dead set so its messages aren't dropped
                            // as "from a dead worker" (cas-5a5c).
                            self.dead_workers.remove(&name);
                            // Register new worker with native Agent Teams
                            if let Some(ref teams) = self.teams {
                                if let Err(e) = teams.add_member(&name, &bound_cwd, color_idx) {
                                    tracing::error!(
                                        "Failed to add worker '{}' to teams: {}",
                                        name,
                                        e
                                    );
                                }
                            }
                            // cas-c73d: a worker spawned with its own
                            // `config_dir` reads the roster and its inbox from
                            // THAT config dir. Provision the mirrored tree now,
                            // at spawn, so the harness has a real team config
                            // from its first turn (with none it invents a
                            // phantom `team-lead` mailbox) instead of only when
                            // the first message happens to arrive.
                            let _ = self.recipient_teams_view(&name);
                            if self.app.record_enabled() {
                                if let Err(e) = self.app.start_recording_for_pane(&name).await {
                                    tracing::error!(
                                        "Failed to start recording for {}: {}",
                                        name,
                                        e
                                    );
                                }
                            }
                            // Notify web viewers of updated pane list
                            if let Some(ref handle) = self.cloud_handle {
                                let mut panes = self.app.worker_names().to_vec();
                                panes.insert(0, self.app.supervisor_name().to_string());
                                handle.send_pane_list(panes);
                            }
                            // Notify GUI and WS clients of new worker pane
                            self.gui_notify_pane_added(&name, cas_mux::PaneKind::Worker);
                        }
                        Err(e) => {
                            crate::telemetry::track(
                                "factory_worker_spawn_result",
                                vec![
                                    ("success", "false"),
                                    ("reason", "finish_worker_spawn_failed"),
                                ],
                            );
                            // cas-7a94: early pre-assign may have bound the task —
                            // release so a failed finish cannot leave a ghost assignee.
                            if let Some(ref task_id) = pending_task_id {
                                crate::factory::app::render_and_ops::epic_workers::release_preassign_if_bound(
                                    self.app.cas_dir(),
                                    task_id,
                                    &pending_name,
                                );
                            }
                            self.app.set_error(format!("Failed to finish spawn: {e}"));
                            let detail = e.to_string();
                            append_spawn_audit(
                                self.app.cas_dir(),
                                &self.session_name,
                                request_id,
                                Some(&pending_name),
                                "launch",
                                "failed",
                                &detail,
                            );
                            let _ = enqueue_spawn_outcome_notice(
                                self.app.cas_dir(),
                                self.app.supervisor_name(),
                                &self.session_name,
                                request_id,
                                &pending_name,
                                None,
                                "launch",
                                false,
                                &detail,
                            );
                        }
                    }
                }
                Ok(Err(e)) if cancelled => {
                    let detail = format!(
                        "Spawn cancelled by targeted shutdown: {e}. Provisioner retirement performs best-effort cleanup; inspect any reported leftovers before retrying."
                    );
                    if let Some(ref task_id) = pending_task_id {
                        crate::factory::app::render_and_ops::epic_workers::release_preassign_if_bound(
                            self.app.cas_dir(), task_id, &pending_name,
                        );
                    }
                    crate::factory::app::render_and_ops::epic_workers::release_worker_task_bindings(self.app.cas_dir(), &pending_name);
                    append_spawn_audit(
                        self.app.cas_dir(),
                        &self.session_name,
                        request_id,
                        Some(&pending_name),
                        "provision",
                        "cancelled",
                        &detail,
                    );
                    self.app.set_error(detail.clone());
                    let _ = enqueue_spawn_cancelled_notice(
                        self.app.cas_dir(),
                        self.app.supervisor_name(),
                        &self.session_name,
                        &pending_name,
                        &detail,
                    );
                }
                Ok(Err(e)) => {
                    crate::telemetry::track(
                        "factory_worker_spawn_result",
                        vec![("success", "false"), ("reason", "background_spawn_failed")],
                    );
                    // cas-7a94: isolate worktree failed after early pre-assign.
                    if let Some(ref task_id) = pending_task_id {
                        crate::factory::app::render_and_ops::epic_workers::release_preassign_if_bound(
                            self.app.cas_dir(),
                            task_id,
                            &pending_name,
                        );
                    }
                    self.app.set_error(format!("Failed to spawn worker: {e}"));
                    report_provision_failure(
                        self.app.cas_dir(),
                        &self.session_name,
                        self.app.supervisor_name(),
                        request_id,
                        &pending_name,
                        None,
                        &e.to_string(),
                    );
                    let detail = format!("{e:#}");
                    if detail.contains("provision_build_mismatch") {
                        self.app.spawning_count = self.app.spawning_count.saturating_sub(1);
                        let _ = self.app.sync_pane_sizes();
                        self.recover_from_provision_build_skew(&detail).await;
                        return;
                    }
                }
                Err(e) => {
                    crate::telemetry::track(
                        "factory_worker_spawn_result",
                        vec![("success", "false"), ("reason", "spawn_task_panicked")],
                    );
                    if let Some(ref task_id) = pending_task_id {
                        crate::factory::app::render_and_ops::epic_workers::release_preassign_if_bound(
                            self.app.cas_dir(),
                            task_id,
                            &pending_name,
                        );
                    }
                    self.app.set_error(format!("Spawn task panicked: {e}"));
                    report_provision_failure(
                        self.app.cas_dir(),
                        &self.session_name,
                        self.app.supervisor_name(),
                        request_id,
                        &pending_name,
                        None,
                        &e.to_string(),
                    );
                }
            }
            self.app.spawning_count = self.app.spawning_count.saturating_sub(1);
            // The pending boot pane left the layout: resize the remaining PTYs to
            // their new slots (cas-06a2). A no-op when a worker pane replaced it.
            let _ = self.app.sync_pane_sizes();
            return; // One completion per tick
        }

        // Step 2: Pop FIFO when no spawn is active. While one is active, only
        // a shutdown may pass so it can mark/cancel that in-flight worker.
        let action =
            match take_next_pending_spawn(&mut self.pending_spawns,
                self.spawn_task.is_some() || cas_store::project_hold::is_held(self.app.cas_dir())) {
                Some(a) => a,
                None => return,
            };

        // cas-58a3 review H1: a name whose crash cleanup is still pending is
        // busy: its late reap and worktree check would act on the new worker.
        // Requeue the spawn behind the rest of the queue.
        let reuses = match &action {
            PendingSpawn::Named { name, .. } | PendingSpawn::Recycle { name, .. } => Some(name),
            PendingSpawn::Respawn(name) => Some(name),
            _ => None,
        };
        if let Some(name) = reuses
            && self.app.crash_cleanup_pending(name)
        {
            // cas-58a3 review L-c: this repeats every tick until the cleanup
            // applies, so it is debug, not info.
            tracing::debug!(
                worker = %name,
                "cas-58a3: spawn requeued until the crashed worker's cleanup is applied"
            );
            self.pending_spawns.push_back(action);
            return;
        }

        // cas-dc08 (N1): a dynamic spawn's name is checked against the worker
        // and branch registry before it is bound or launched.
        let mut names = None;
        if let PendingSpawn::Anonymous { task_id, .. } | PendingSpawn::Named { task_id, .. } = &action {
            names = Some(self.load_spawn_names(task_id.as_deref()).await);
        }

        match action {
            PendingSpawn::Anonymous {
                request_id,
                isolate,
                spec,
                task_id,
            } => {
                // cas-7587 (GH #122): task_id decides the worktree base (its
                // epic branch), not the session's pinned epic focus.
                match names
                    .take()
                    .expect("name registry read before an Anonymous spawn")
                    .and_then(|names| self.app.snapshot_worker_spawn(None, isolate, task_id.as_deref(), names))
                {
                    Ok(prep) => {
                        let worker_name = prep.worker_name.clone();
                        append_spawn_audit(
                            self.app.cas_dir(),
                            &self.session_name,
                            request_id,
                            Some(&worker_name),
                            "provision",
                            "started",
                            "Preparing worker in cancellable off-loop provisioner (including base resolution).",
                        );
                        if let Some(request_id) = request_id
                            && let Err(error) = self.bind_spawn_queue(request_id, &worker_name)
                        {
                            self.fail_unbound_spawn(request_id, &worker_name, task_id.as_deref(), &error.to_string());
                            return;
                        }
                        // Preassign before provisioning unless the ordered queue owns the start.
                        let queued_spawn = cas_store::worker_task_queue_store::SqliteWorkerTaskQueueStore::open(self.app.cas_dir())
                            .and_then(|queues| queues.get(&self.session_name, &worker_name))
                            .map(|queue| queue.revision > 0).unwrap_or(true);
                        if !queued_spawn && let Some(ref tid) = task_id {
                            let assignment = crate::factory::app::render_and_ops::epic_workers::assign_task_to_new_worker_with_review(
                                self.app.cas_dir(),
                                tid,
                                &worker_name,
                            );
                            if let (Some(request_id), Err(error)) = (request_id, assignment)
                                && crate::gates::codes_in(&error).contains(&"G-172")
                            {
                                self.fail_unbound_spawn(request_id, &worker_name, Some(tid), &error);
                                return;
                            }
                        }
                        self.app.add_pending_worker(worker_name.clone(), isolate);
                        self.spawn_started_at = Some(Instant::now());
                        let (handle, cancellation) = crate::factory::app::provisioning::launch(
                            prep,
                            SPAWN_PROVISION_TIMEOUT,
                        );
                        self.spawn_cancellation = Some(cancellation);
                        self.spawn_task = Some((worker_name, request_id, spec, task_id, handle));
                    }
                    Err(e) => {
                        crate::telemetry::track(
                            "factory_worker_spawn_result",
                            vec![
                                ("success", "false"),
                                ("reason", "prepare_worker_spawn_failed"),
                            ],
                        );
                        self.app.set_error(format!("Failed to prepare spawn: {e}"));
                        let detail = e.to_string();
                        let stage = if detail.starts_with("cross-repo spawn:") {
                            "provision"
                        } else {
                            "prepare"
                        };
                        append_spawn_audit(
                            self.app.cas_dir(),
                            &self.session_name,
                            request_id,
                            None,
                            stage,
                            "failed",
                            &detail,
                        );
                        let _ = enqueue_spawn_outcome_notice(
                            self.app.cas_dir(),
                            self.app.supervisor_name(),
                            &self.session_name,
                            request_id,
                            "unresolved",
                            None,
                            stage,
                            false,
                            &detail,
                        );
                        self.app.spawning_count = self.app.spawning_count.saturating_sub(1);
                    }
                }
            }
            PendingSpawn::Named {
                request_id,
                name,
                isolate,
                spec,
                task_id,
            } => {
                // cas-7587 (GH #122): see the Anonymous arm — the task's epic
                // branch outranks the pinned focus for base resolution.
                match names
                    .take()
                    .expect("name registry read before a Named spawn")
                    .and_then(|names| self.app.snapshot_worker_spawn(Some(&name), isolate, task_id.as_deref(), names))
                {
                    Ok(prep) => {
                        let worker_name = prep.worker_name.clone();
                        append_spawn_audit(
                            self.app.cas_dir(),
                            &self.session_name,
                            request_id,
                            Some(&worker_name),
                            "provision",
                            "started",
                            "Preparing worker in cancellable off-loop provisioner (including base resolution).",
                        );
                        if let Some(request_id) = request_id
                            && let Err(error) = self.bind_spawn_queue(request_id, &worker_name)
                        {
                            self.fail_unbound_spawn(request_id, &worker_name, task_id.as_deref(), &error.to_string());
                            return;
                        }
                        // Preassign before provisioning unless the ordered queue owns the start.
                        let queued_spawn = cas_store::worker_task_queue_store::SqliteWorkerTaskQueueStore::open(self.app.cas_dir())
                            .and_then(|queues| queues.get(&self.session_name, &worker_name))
                            .map(|queue| queue.revision > 0).unwrap_or(true);
                        if !queued_spawn && let Some(ref tid) = task_id {
                            let assignment = crate::factory::app::render_and_ops::epic_workers::assign_task_to_new_worker_with_review(
                                self.app.cas_dir(),
                                tid,
                                &worker_name,
                            );
                            if let (Some(request_id), Err(error)) = (request_id, assignment)
                                && crate::gates::codes_in(&error).contains(&"G-172")
                            {
                                self.fail_unbound_spawn(request_id, &worker_name, Some(tid), &error);
                                return;
                            }
                        }
                        self.app.add_pending_worker(worker_name.clone(), isolate);
                        self.spawn_started_at = Some(Instant::now());
                        let (handle, cancellation) = crate::factory::app::provisioning::launch(
                            prep,
                            SPAWN_PROVISION_TIMEOUT,
                        );
                        self.spawn_cancellation = Some(cancellation);
                        self.spawn_task = Some((worker_name, request_id, spec, task_id, handle));
                    }
                    Err(e) => {
                        crate::telemetry::track(
                            "factory_worker_spawn_result",
                            vec![
                                ("success", "false"),
                                ("reason", "prepare_named_spawn_failed"),
                            ],
                        );
                        self.app
                            .set_error(format!("Failed to prepare spawn '{name}': {e}"));
                        let detail = e.to_string();
                        let stage = if detail.starts_with("cross-repo spawn:") {
                            "provision"
                        } else {
                            "prepare"
                        };
                        append_spawn_audit(
                            self.app.cas_dir(),
                            &self.session_name,
                            request_id,
                            Some(&name),
                            stage,
                            "failed",
                            &detail,
                        );
                        let _ = enqueue_spawn_outcome_notice(
                            self.app.cas_dir(),
                            self.app.supervisor_name(),
                            &self.session_name,
                            request_id,
                            &name,
                            None,
                            stage,
                            false,
                            &detail,
                        );
                        self.app.spawning_count = self.app.spawning_count.saturating_sub(1);
                    }
                }
            }
            PendingSpawn::Shutdown {
                request_id: shutdown_request_id,
                count,
                names,
                force,
                expected_generation,
            } => {
                // Validate before cancellation, lease release or any name-based
                // operation: a scoped teardown refers to the observed launch,
                // never to a replacement that later reused its pane name.
                let scoped = expected_generation.is_some();
                if let Some(expected) = expected_generation {
                    let current = self.app.phantom_worker_target(&expected.name);
                    let targeted = if expected.process_group_id.is_none() {
                        current.harness_session_id == expected.harness_session_id
                            && self.app.mux.get(&expected.name).is_some_and(|pane| !pane.has_exited())
                    } else if current != expected {
                        false
                    } else {
                        match open_agent_store(self.app.cas_dir())
                            .and_then(|store| store.list(None).map_err(Into::into))
                        {
                            Ok(agents) => !expected.should_keep(&agents),
                            Err(error) => {
                                append_spawn_audit(
                                    self.app.cas_dir(), &self.session_name,
                                    shutdown_request_id, Some(&expected.name),
                                    "shutdown", "failed",
                                    &format!("Scoped teardown revalidation failed; no process stopped: {error}"),
                                );
                                return;
                            }
                        }
                    };
                    if !targeted {
                        append_spawn_audit(
                            self.app.cas_dir(), &self.session_name,
                            shutdown_request_id, Some(&expected.name),
                            "shutdown", "completed",
                            "Stale scoped teardown skipped; no process stopped or task binding released",
                        );
                        return;
                    }
                }
                // Shutdowns are fast - process synchronously
                // A shutdown may jump the FIFO while a slow spawn is in flight.
                // Only expose that generation to shutdown if it was already
                // requested at the time of the shutdown. Otherwise a later
                // spawn polled in the same batch could be cancelled by an older
                // shutdown-all request.
                let cancellable_in_flight =
                    self.spawn_task
                        .as_ref()
                        .filter(|_| !scoped)
                        .and_then(|(name, spawn_request_id, _, _, _)| {
                            spawn_predates_shutdown(*spawn_request_id, shutdown_request_id)
                                .then_some(name.as_str())
                        });
                // Collect worker names before shutdown for GUI notification
                let workers_to_stop = shutdown_targets(
                    self.app.worker_names(),
                    cancellable_in_flight,
                    count,
                    &names,
                );
                cancel_targeted_in_flight_spawn(
                    &mut self.cancelled_spawns,
                    cancellable_in_flight,
                    &workers_to_stop,
                    self.spawn_cancellation.as_deref(),
                );

                // cas-7a94: drop still-queued spawns for these names and release
                // any early pre-assigns so "shutdown before boot finishes" cannot
                // leave Open/InProgress ghosts on never-started workers.
                if !scoped {
                    let stop_set: std::collections::HashSet<&str> =
                        workers_to_stop.iter().map(String::as_str).collect();
                    let cancel_all = names.is_empty() && count.unwrap_or(0) == 0;
                    let mut kept = std::collections::VecDeque::new();
                    while let Some(pending) = self.pending_spawns.pop_front() {
                        match pending {
                            PendingSpawn::Named {
                                request_id,
                                name,
                                isolate,
                                spec,
                                task_id,
                            } if (cancel_all || stop_set.contains(name.as_str()))
                                && spawn_predates_shutdown(request_id, shutdown_request_id) =>
                            {
                                if let Some(ref tid) = task_id {
                                    crate::factory::app::render_and_ops::epic_workers::release_preassign_if_bound(
                                        self.app.cas_dir(),
                                        tid,
                                        &name,
                                    );
                                }
                                crate::factory::app::render_and_ops::epic_workers::release_worker_task_bindings(
                                    self.app.cas_dir(),
                                    &name,
                                );
                                self.app.spawning_count = self.app.spawning_count.saturating_sub(1);
                                tracing::info!(
                                    worker = %name,
                                    "cas-7a94: cancelled pending spawn on shutdown — released pre-assign"
                                );
                                append_spawn_audit(
                                    self.app.cas_dir(),
                                    &self.session_name,
                                    request_id,
                                    Some(&name),
                                    "launch",
                                    "cancelled",
                                    "Spawn was still queued when shutdown-all cancelled it.",
                                );
                                let _ = (isolate, spec); // consumed
                            }
                            PendingSpawn::Anonymous {
                                request_id,
                                isolate,
                                spec,
                                task_id,
                            } if cancel_all
                                && spawn_predates_shutdown(request_id, shutdown_request_id) =>
                            {
                                // Anonymous names are only known once prepare runs;
                                // if still in the queue, no early assign has fired yet.
                                append_spawn_audit(
                                    self.app.cas_dir(),
                                    &self.session_name,
                                    request_id,
                                    None,
                                    "launch",
                                    "cancelled",
                                    "Anonymous spawn was still queued when shutdown-all cancelled it.",
                                );
                                let _ = (isolate, spec, task_id);
                                self.app.spawning_count = self.app.spawning_count.saturating_sub(1);
                            }
                            other => kept.push_back(other),
                        }
                    }
                    self.pending_spawns = kept;
                }

                if self.app.record_enabled() {
                    for name in &workers_to_stop {
                        let _ = self.app.stop_recording_for_pane(name).await;
                    }
                }
                // Track shut-down workers so their queued messages are dropped.
                // In-flight spawn cancellation is separately generation-scoped
                // in cancelled_spawns (cas-421c).
                // cas-b06f: what each target held before anything is released,
                // so the receipt can name every task this shutdown freed.
                let held_before: std::collections::HashMap<String, Vec<String>> = workers_to_stop
                    .iter()
                    .map(|name| (name.clone(), releasable_task_ids(self.app.cas_dir(), name)))
                    .collect();
                let mut report = self.app.shutdown_workers(count, &names, force).await;
                let mut retired: Vec<String> = report.stopped.iter().map(|(name, _)| name.clone()).collect();
                // A cancelled boot can already have no pane or registration.
                // Its intentional stop still retires the boot watch. Refused
                // live teardowns retain their roster, bindings and live mail.
                if let Ok(agents) = open_agent_store(self.app.cas_dir())
                    .and_then(|store| store.list(None).map_err(Into::into))
                {
                    for name in &workers_to_stop {
                        if !retired.contains(name) && !self.app.worker_names().contains(name)
                            && self.app.mux.get(name).is_none()
                            && !cas_runtime::agent_liveness::has_live_agent_named(&agents, name)
                        {
                            retired.push(name.clone());
                        }
                    }
                }
                for name in &retired {
                    self.dead_workers.insert(name.clone());
                    self.retire_boot_watch(name, "shutdown");
                    // A refused teardown must retain bindings and live mail.
                    // Settle only workers that actually stopped.
                    crate::factory::app::render_and_ops::epic_workers::release_worker_task_bindings(
                        self.app.cas_dir(),
                        name,
                    );
                }
                for (name, released) in &mut report.stopped {
                    let still_held = releasable_task_ids(self.app.cas_dir(), name);
                    for id in held_before.get(name).into_iter().flatten() {
                        if !still_held.contains(id) && !released.contains(id) {
                            released.push(id.clone());
                        }
                    }
                    released.sort();
                }
                // cas-00d5: the queue row was marked processed at dequeue; it
                // must end in a terminal state.
                record_shutdown_outcome(
                    self.app.cas_dir(),
                    &self.session_name,
                    self.app.supervisor_name(),
                    shutdown_request_id,
                    &report,
                );
                for (name, error) in &report.failed {
                    tracing::error!("Failed to shutdown {}: {}", name, error);
                }
                for (name, _) in &report.stopped {
                    // cas-c1a2: the stopped session's output must never be
                    // quoted for a later worker reusing this name.
                    self.pane_buffers.remove(name);
                    self.forget_probe_pane(name);
                    // Remove shut-down workers from native Agent Teams
                    if let Some(ref teams) = self.teams {
                        let _ = teams.remove_member(name);
                    }
                    // Notify GUI and WS clients that panes were removed
                    self.gui_notify_pane_removed(name);
                }
            }
            PendingSpawn::Respawn(name) => {
                // cas-c1a2: the relaunch reuses the pane name; start its
                // buffer empty so diagnostics quote the new process only.
                self.pane_buffers.remove(&name);
                self.forget_probe_pane(&name);
                // Build per-worker Teams config for the respawned worker
                let teams_config = self.teams.as_ref().map(|t| {
                    use super::super::teams::TeamsManager;
                    let color_idx = self.app.worker_names().len();
                    t.spawn_config_for(
                        &name,
                        "general-purpose",
                        TeamsManager::color_for_index(color_idx),
                        None,
                    )
                });
                // Register TUI color to match the Teams color
                if let Some(ref tc) = teams_config {
                    crate::theme::register_agent_color(&tc.agent_name, &tc.agent_color);
                }
                // Respawn reuses existing worktree - fast enough to run synchronously
                let launch_floor = crate::factory_hook_canary::launch_floor();
                match self.app.respawn_worker(&name, teams_config) {
                    Ok(()) => {
                        // The respawned worker is live again under the same name;
                        // clear it from the insert-only dead set so its messages
                        // are no longer dropped as "from a dead worker" (cas-5a5c).
                        self.dead_workers.remove(&name);
                        // cas-0f5b: a respawn must prove its hooks run too.
                        self.verify_respawned_worker(&name, None, launch_floor);
                        if self.app.record_enabled() {
                            if let Err(e) = self.app.start_recording_for_pane(&name).await {
                                tracing::error!(
                                    "Failed to start recording for respawned {}: {}",
                                    name,
                                    e
                                );
                            }
                        }
                    }
                    Err(e) => {
                        self.app.set_error(format!("Failed to respawn {name}: {e}"));
                    }
                }
            }
            PendingSpawn::Recycle {
                request_id,
                name,
                spec,
                dead_worker_recovery,
                stopped,
                hold_until,
            } => {
                // cas-83b8: an auto checkpoint recycle and the worker's own
                // respawn request both queue a recycle for one worker. A second
                // request must not stop, fail on or release the bindings of the
                // replacement the first one is already bringing up.
                if !stopped && let Some(why) = self.recycle_already_underway(&name, request_id) {
                    append_spawn_audit(
                        self.app.cas_dir(),
                        &self.session_name,
                        Some(request_id),
                        Some(&name),
                        "register",
                        "confirmed",
                        &format!("{why}; this request stopped and started nothing."),
                    );
                    return;
                }
                // cas-c1a2 (GH #1178): the replacement reuses this pane name,
                // and pane buffers are keyed by name and append-only. Without
                // this, its register-timeout detail quoted the previous
                // session's transcript and hid what the new Codex printed.
                let teams_config = self.teams.as_ref().map(|t| {
                    use super::super::teams::TeamsManager;
                    let color_idx = self.app.worker_names().len();
                    t.spawn_config_for(
                        &name,
                        "general-purpose",
                        TeamsManager::color_for_index(color_idx),
                        None,
                    )
                });
                if let Some(ref tc) = teams_config {
                    crate::theme::register_agent_color(&tc.agent_name, &tc.agent_color);
                }
                let result = async {
                    let spec = spec.ok_or_else(|| {
                        anyhow::anyhow!(
                            "Recycle request {request_id} for {name} has no valid worker recipe"
                        )
                    })?;
                    // cas-033a: validate the replacement before the stop, so a
                    // refused recipe leaves the running worker in place.
                    cas_factory::validate_explicit(
                        &spec,
                        &cas_factory::CapabilitySnapshot::default(),
                    )
                    .map_err(|error| {
                        anyhow::anyhow!(
                            "recipe refused before stopping {name}; the worker keeps running: {error}"
                        )
                    })?;
                    // The registry can still describe the dead predecessor
                    // while a same-name successor is running its first turn.
                    // The daemon owns pane liveness; a dead-path request has
                    // no authority to stop that successor, even if it has now
                    // registered. Refuse before touching its pane or probes.
                    if dead_worker_recovery
                        && self.app.worker_names().iter().any(|worker| worker == &name)
                        && self.app.mux.get(&name).is_some_and(|pane| !pane.has_exited())
                    {
                        anyhow::bail!(
                            "Dead-worker recovery refused for {name}: a live replacement pane already exists; no process stopped"
                        );
                    }
                    let cwd = self.app.preflight_worker_recycle(&name, teams_config.as_ref(), &spec)
                        .map_err(|error| anyhow::anyhow!(
                            "launch refused before stopping {name}; the worker keeps running: {error}"
                        ))?;
                    #[cfg(not(unix))]
                    let _ = cwd;
                    let waits = if stopped { Ok(false) } else {
                        crate::factory_worker_runs::recycle_waits_for_build(
                            self.app.cas_dir(), &name, &self.session_name,
                        )
                    };
                    // cas-aea9: a store held by another thread under this
                    // pass's spent budget read nothing; retry next pass.
                    let waiting = matches!(waits, Ok(true));
                    if waiting && hold_until.is_some_and(|until| Instant::now() >= until) {
                        anyhow::bail!(
                            "{name} still owns a live build after the {}s hold; the worker was not stopped",
                            RECYCLE_OWNER_HOLD.as_secs(),
                        );
                    }
                    if waiting || waits.as_ref().err().is_some_and(super::super::delivery::lost_store_to_contention) {
                        // Keep the same request pending; the next daemon pass
                        // resumes it once its own producer releases the lease.
                        self.pending_spawns.push_back(PendingSpawn::Recycle {
                            request_id, name: name.clone(), spec: Some(spec), dead_worker_recovery, stopped,
                            hold_until: if waiting {
                                hold_until.or_else(|| Some(Instant::now() + RECYCLE_OWNER_HOLD))
                            } else { hold_until },
                        });
                        return Ok(None);
                    }
                    waits?;
                    if !stopped {
                        let hold_open = hold_until.is_none_or(|until| Instant::now() < until);
                        // A held build is not drained again each pass: every
                        // attempt blocks this loop for the 8s drain wait.
                        let build_running = hold_until.is_some() && hold_open
                            && crate::factory_worker_runs::snapshot(
                                self.app.cas_dir(), &name, None, chrono::Utc::now(),
                            ).is_ok_and(|runs| runs.running);
                        let refused = build_running
                            || match self.app.shutdown_worker_for_recycle(&name).await {
                                Err(error) if hold_open
                                    && error.is::<crate::factory_worker_runs::TransientOwner>() => true,
                                stop => {
                                    stop?;
                                    false
                                }
                            };
                        if refused {
                            // cas-8a12: the close or build ends by itself. Keep
                            // the request and wake nobody; an owner that
                            // outlives the hold fails the request once, below.
                            self.pending_spawns.push_back(PendingSpawn::Recycle {
                                request_id, name: name.clone(), spec: Some(spec), dead_worker_recovery, stopped,
                                hold_until: hold_until.or_else(|| Some(Instant::now() + RECYCLE_OWNER_HOLD)),
                            });
                            return Ok(None);
                        }
                        self.retire_boot_watch(&name, "recycle");
                    }
                    self.pane_buffers.remove(&name);
                    self.forget_probe_pane(&name);
                    if !stopped && self.app.crash_cleanup_pending(&name) {
                        self.pending_spawns.push_back(PendingSpawn::Recycle {
                            request_id, name: name.clone(), spec: Some(spec), dead_worker_recovery, stopped: true,
                            hold_until: None,
                        });
                        return Ok(None);
                    }
                    #[cfg(unix)]
                    {
                        let cas_root = self.app.cas_dir().to_path_buf();
                        let session = self.session_name.clone();
                        let worker = name.clone();
                        match tokio::task::spawn_blocking(move || {
                            crate::factory_target_cache::retirement::prepare_recycled_worker_slot(
                                &cas_root, &cwd, &session, &worker,
                            )
                        }).await {
                            Ok(Ok(())) => {}
                            Ok(Err(error)) => tracing::warn!(worker = %name, %error, "Cargo target handoff deferred"),
                            Err(error) => tracing::warn!(worker = %name, %error, "Cargo target handoff stopped"),
                        }
                    }
                    // cas-981e: the relaunch queues the worker's intro and
                    // tracks its process group; give it the same bounded
                    // budget as the shutdown, not the pass's leftovers.
                    let _respawn_budget = cas_store::wait_budget::grant_waits_for(
                        super::super::store_worker::SHUTDOWN_STORE_WAIT_BUDGET,
                    );
                    crate::factory_context_reset::record_worker_recycle_boundary(
                        self.app.cas_dir(), &self.session_name, &name,
                    )?;
                    let launch_floor = crate::factory_hook_canary::launch_floor();
                    self.app
                        .respawn_worker_with_spec(&name, teams_config, Some(spec))
                        .map(|()| Some(launch_floor))
                }
                .await;
                match result {
                    Ok(None) => {}
                    Ok(Some(launch_floor)) => {
                        self.dead_workers.remove(&name);
                        // cas-0f5b: a recycled worker must prove its hooks run too.
                        self.verify_respawned_worker(&name, Some(request_id), launch_floor);
                        append_spawn_audit(
                            self.app.cas_dir(),
                            &self.session_name,
                            Some(request_id),
                            Some(&name),
                            "recycle",
                            "completed",
                            "Worker recycled in place with its existing worktree and recipe.",
                        );
                        // cas-a622: the fresh conversation knows nothing; tell
                        // it what it still holds and how to resume. cas-83b8:
                        // every harness but Codex already took that brief as
                        // its launch prompt; only Codex, which has no Cassy
                        // tools at launch, gets it through the gated queue.
                        use crate::factory::app::render_and_ops::epic_workers::{
                            enqueue_recycle_resume_brief, startup_handoff, StartupHandoff,
                        };
                        if startup_handoff(self.app.harness_for(&name)) == StartupHandoff::GatedQueue {
                            if let Err(error) = enqueue_recycle_resume_brief(self.app.cas_dir(), self.app.supervisor_name(), &self.session_name, &name) {
                                tracing::warn!(worker = %name, %error, "recycle resume brief could not be queued");
                            }
                        }
                        if self.app.record_enabled() {
                            if let Err(e) = self.app.start_recording_for_pane(&name).await {
                                tracing::error!(
                                    "Failed to start recording for recycled {}: {}",
                                    name, e
                                );
                            }
                        }
                    }
                    Err(e) => {
                        let detail = format!("Failed to recycle {name}: {e}");
                        // cas-a622: the recycle kept the bindings for a
                        // replacement that never started. Once the old process
                        // is gone, release them as a shutdown would, rather
                        // than leave tasks bound to a dead name.
                        if !self.app.worker_names().iter().any(|worker| worker == &name) {
                            crate::factory::app::render_and_ops::epic_workers::release_worker_task_bindings(
                                self.app.cas_dir(),
                                &name,
                            );
                        }
                        self.app.set_error(detail.clone());
                        append_spawn_audit(
                            self.app.cas_dir(),
                            &self.session_name,
                            Some(request_id),
                            Some(&name),
                            "recycle",
                            "failed",
                            &detail,
                        );
                        // cas-981e (GH #1185): the clear_context caller was
                        // told "Queued recycle" and nothing after. The row
                        // must end `failed` and the supervisor must hear why,
                        // even when this pass's store budget is spent.
                        record_terminal_spawn_state(
                            self.app.cas_dir(),
                            request_id,
                            cas_store::SpawnLifecycleState::Failed,
                            Some(&name),
                            &detail,
                            false,
                        );
                        let still_running =
                            self.app.worker_names().iter().any(|worker| worker == &name);
                        notify_supervisor_or_defer(
                            self.app.cas_dir(),
                            self.app.supervisor_name(),
                            &self.session_name,
                            format!("Worker recycle failed: {name}"),
                            format!(
                                "Factory recycle request {request_id} for worker '{name}' did not take effect. {detail} {}",
                                if still_running {
                                    "The worker is still running with its old context; retry clear_context or shut it down and spawn a fresh worker."
                                } else {
                                    "The old worker was stopped but its replacement did not start; spawn a fresh worker for its tasks."
                                }
                            ),
                            false,
                        );
                    }
                }
            }
            PendingSpawn::Shell { name, shell } => {
                let cwd = self.app.project_path().to_path_buf();
                match self.app.mux.add_shell(&name, cwd, shell.as_deref()) {
                    Ok(_) => {
                        self.forget_probe_pane(&name);
                        tracing::info!("Shell pane '{}' spawned", name);
                        self.gui_notify_pane_added(&name, cas_mux::PaneKind::Shell);
                    }
                    Err(e) => {
                        self.app
                            .set_error(format!("Failed to spawn shell '{name}': {e}"));
                        tracing::error!("Failed to spawn shell '{}': {}", name, e);
                    }
                }
            }
            PendingSpawn::KillShell { name } => match self.app.mux.remove_shell(&name) {
                Ok(()) => {
                    self.forget_probe_pane(&name);
                    tracing::info!("Shell pane '{}' killed", name);
                    self.gui_notify_pane_removed(&name);
                }
                Err(e) => {
                    self.app
                        .set_error(format!("Failed to kill shell '{name}': {e}"));
                    tracing::error!("Failed to kill shell '{}': {}", name, e);
                }
            },
        }
    }
}
