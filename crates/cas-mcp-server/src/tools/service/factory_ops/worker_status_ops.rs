//! Worker status, activity, peer and my-context MCP operations.

use cas_runtime::agent_liveness::{RealProcessTable, find_worker_pid};
use cas_runtime::process_liveness::pid_alive;
use cas_runtime::worker_process::{
    BackgroundProcessState, background_processes_for, has_active_work, is_leader_approval_hang,
    pending_permission_for_worker,
};

use super::transcript_evidence::transcript_has_in_flight_tool_call;
use super::*;

impl CasService {
    pub async fn factory_worker_status(
        &self,
        req: FactoryRequest,
    ) -> Result<CallToolResult, McpError> {
        use crate::store::open_agent_store;
        use cas_types::{AgentRole, AgentStatus};

        let store = open_agent_store(&self.inner.cas_root).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to open agent store: {e}"),
            )
        })?;

        // Snapshot execution before housekeeping can remove a dead worker.
        // The fast poll does no Git, network or stale mutation. Binary-skew
        // detection below reads bounded epoch history and caches its CLI probe.
        let factory_session = current_factory_session();
        let now = chrono::Utc::now();
        let config = crate::config::Config::load(&self.inner.cas_root).unwrap_or_default();
        let stall_secs = config.factory().stall_threshold_secs as i64;
        if let Some(id) = req.id.as_deref() {
            let agent = store.list(None)
                .map_err(|e| Self::error(ErrorCode::INTERNAL_ERROR, e.to_string()))?
                .into_iter()
                .filter(|agent| agent.role == AgentRole::Worker
                    && agent.visible_to_factory_session(factory_session.as_deref()))
                .filter(|agent| agent.id == id || agent.name == id)
                .max_by_key(|agent| (agent.id == id, agent.last_heartbeat, agent.registered_at))
                .ok_or_else(|| Self::error(ErrorCode::INVALID_PARAMS, format!("No worker {id:?} in scope")))?;
            let liveness = worker_liveness_for_agent(&self.inner.cas_root, &agent, now,
                cas_factory::agent_stall_threshold_secs(&agent, stall_secs));
            let row = if req.summary == Some(true) && req.full != Some(true) {
                liveness.summary(&agent.name)
            } else {
                format!("{} | {}", liveness.detail(), agent.name)
            };
            return Ok(Self::success(row));
        }
        let visible = |agent: &cas_types::Agent| req.full == Some(true)
            || (now - agent.last_heartbeat) <= chrono::Duration::hours(1)
            || cas_runtime::agent_liveness::is_live_factory_worker(agent);
        let (scoped_workers, outside_scope_worker_count) =
            worker_status_scope_workers(store.as_ref(), factory_session.as_deref(), visible)
                .map_err(|e| Self::error(ErrorCode::INTERNAL_ERROR, e))?;
        let liveness_rows = worker_liveness_rows_for_agents(&self.inner.cas_root, &scoped_workers, now, stall_secs);
        let qa_progress = crate::qa_walk_progress::read(&self.inner.cas_root, factory_session.as_deref(), chrono::Utc::now())
            .map(|report| report.render()).unwrap_or_else(|error| format!("QA output unavailable: {error}"));
        let mut binary_versions = crate::factory_binary_skew::snapshot(&self.inner.cas_root)
            .map(|snapshot| crate::factory_binary_skew::render(&snapshot, factory_session.as_deref()))
            .unwrap_or_else(|reason| format!("Factory MCP versions: unavailable ({reason})"));
        if !qa_progress.is_empty() { binary_versions.push_str(&format!("\n{qa_progress}")); }
        // Use the same project and machine limits as spawn admission.
        binary_versions.push_str(&match crate::factory_build_routing::live_workers(&self.inner.cas_root) {
            Ok(live) => format!("\nWorker capacity: {}", live.render(&config)),
            Err(error) => format!("\nWorker capacity unavailable: {error}"),
        });
        // cas-2c0b8: who spends the shared GitHub quota.
        binary_versions.push_str(&format!("\n{}", crate::gh_budget::worker_status_line()));
        // cas-df20e: live per-provider Home Gateway quota headroom summary.
        let quota_line = {
            let root = self.inner.cas_root.clone();
            tokio::task::spawn_blocking(move || {
                crate::provider_quota::read_for_root(Some(&root), true)
                    .format_compact_summary(chrono::Utc::now())
            })
            .await
            .ok()
            .flatten()
        };
        if let Some(quota_line) = quota_line {
            binary_versions.push_str(&format!("\nQuota headroom: {quota_line}"));
        }
        match cas_store::worker_task_queue_store::SqliteWorkerTaskQueueStore::open(&self.inner.cas_root) {
            Ok(queues) => for worker in &scoped_workers {
                if let Some(session) = worker.factory_session.as_deref() {
                    let queue = queues.get(session, &worker.name).map_err(|e| Self::error(ErrorCode::INTERNAL_ERROR, e.to_string()))?;
                    if queue.revision > 0 {
                        let tasks = self.inner.open_task_store()?;
                        let report = crate::worker_task_queue::render(worker, &queue, tasks.as_ref(), store.as_ref())
                            .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
                        binary_versions.push_str(&format!("\n{report}"));
                    }
                }
            },
            Err(error) => binary_versions.push_str(&format!("\nTask queues unavailable: {error}")),
        }
        let scoped_worker_count = scoped_workers.len();
        let compact = req.full != Some(true) && req.detail != Some(true) && req.summary != Some(true);
        if req.summary == Some(true) && req.full != Some(true) {
            let mut summary = render_worker_liveness_summary_scoped(
                &liveness_rows,
                &scoped_workers,
                factory_session.as_deref(),
                scoped_worker_count,
                outside_scope_worker_count,
            );
            summary.push_str(&format!("\n{binary_versions}"));
            let capacity = crate::factory_capacity_wait::render(&self.inner.cas_root,
                factory_session.as_deref(), chrono::Utc::now());
            if !capacity.is_empty() { summary.push_str(&format!("\n{capacity}")); }
            // cas-73b5: the fast poll surfaces a wedged daemon loop too.
            let health = factory_session
                .as_deref()
                .map(|session| {
                    crate::factory_daemon_health::worker_status_section(
                        &self.inner.cas_root,
                        session,
                    )
                })
                .unwrap_or_default();
            let mailbox_session = factory_session.clone().or_else(|| {
                self.inner
                    .get_registered_agent_id_read_only()
                    .ok()
                    .and_then(|id| store.get(&id).ok())
                    .and_then(|agent| agent.factory_session)
            });
            let mailbox_health = crate::cloud::peer_mailbox::mailbox_status_section(
                &self.inner.cas_root,
                mailbox_session.as_deref(),
            );
            // Preserve the summary's session heading and worker rows. Only an
            // urgent daemon-health finding belongs above that scope heading.
            // cas-f707: a failing cloud registration makes this supervisor
            // invisible to its peers; the fast poll says so (local read only),
            // after the scope heading and rows, before the mailbox footer.
            let presence = self
                .inner
                .get_registered_agent_id_read_only()
                .ok()
                .and_then(|id| crate::cloud::presence::load(&self.inner.cas_root, &id))
                .filter(|record| record.state == crate::cloud::presence::PresenceState::Failing)
                .map(|record| {
                    crate::cloud::presence::render_line(Some(&record), chrono::Utc::now())
                })
                .unwrap_or_default();
            let shutdown = crate::cloud::shutdown::shutdown_health(&self.inner.cas_root, now, false);
            let mailbox_health = format!("{presence}{shutdown}{mailbox_health}");
            let answer = if health.is_empty() {
                format!("{summary}\n{}", mailbox_health.trim_end())
            } else {
                format!("{}\n{summary}\n{}", health.trim_end(), mailbox_health.trim_end())
            };
            return Ok(Self::success(answer));
        }

        // cas-e477: supervisors of this repo on other machines or sessions,
        // from Cassy Cloud. Not on the summary fast path, which stays local.
        let full = req.full == Some(true);
        let (idle_peer_hint, mut peers_section) = {
            let cas_root = self.inner.cas_root.clone();
            // Read-only: never auto-register or revive the caller for a lookup.
            let self_id = self.inner.get_registered_agent_id_read_only().ok();
            tokio::task::spawn_blocking(move || {
                crate::cloud::peers::peers_section_cached(&cas_root, self_id.as_deref(), full)
            })
            .await
            .unwrap_or_default()
        };

        if full {
            peers_section.push_str(&crate::supervisor_continuity::status_section(&self.inner.cas_root));
        }

        // Opportunistically prune stale agents so status output stays actionable.
        // Worker threshold tightened from 120s → 30s per cas-2749 so a dead CC
        // client is detected within one supervisor poll. Paired with the
        // daemon-side PID liveness gate in mcp::daemon::send_agent_heartbeat,
        // a crashed worker stops heartbeating within the 30s daemon tick and
        // transitions to "dead" in the next status call. Supervisors/directors
        // are long-lived and less chatty and are filtered out of the prune by
        // the role check below; they remain visible until their own
        // daemon-level cleanup eventually removes them.
        //
        // See the module-level `WORKER_STALE_SECS` and `WORKER_DEAD_SECS`
        // constants (cas-8240) for the two-band model that separates the
        // prune + `[stale]` indicator (30s) from the hard `[DEAD]` + transcript
        // surface (75s).
        //
        // cas-1ec7: cross-correlate with the worker_activity event log before
        // pruning. A worker whose heartbeat lapsed during a long CPU-bound
        // operation (cargo build/test stretches) but who has a recent
        // WorkerFileEdited or WorkerGitCommit event within the same window is
        // NOT stale — it's just busy. Suppress the prune for these workers and
        // surface a "[heartbeat stale, active I/O]" annotation so the
        // supervisor can see the dual-signal without misdiagnosing a dead worker.
        let worker_stale_threshold_secs: i64 = WORKER_STALE_SECS;

        // Query recent I/O events once, reuse per agent in the prune loop.
        let recent_io_cutoff =
            chrono::Utc::now() - chrono::Duration::seconds(worker_stale_threshold_secs);
        let recent_io_events: Vec<cas_types::Event> = {
            use cas_store::{EventStore, SqliteEventStore};
            SqliteEventStore::open(&self.inner.cas_root)
                .and_then(|es| es.list_since(recent_io_cutoff, 50))
                .unwrap_or_default()
        };

        // cas-9829: configurable stall threshold (`[factory]
        // stall_threshold_secs` in `.cas/config.toml`, default
        // `cas_factory::DEFAULT_STALL_THRESHOLD_SECS`) used below to mark a
        // worker row `⚠ STALLED` when it has an in-progress task but no
        // observable activity past the threshold — the same signal the
        // director uses for the `WorkerStalled` auto-nudge/escalation, now
        // surfaced for a supervisor manually polling `worker_status`.
        // Each row scales it to that worker's effort, as the director does.
        let context_recycle_threshold_percent: u8 = {
            use crate::config::Config;
            Config::load(&self.inner.cas_root)
                .unwrap_or_default()
                .factory()
                .worker_context_checkpoint_percent()
        };

        // cas-86c5: wider activity window (10 min) for the per-worker "last
        // activity" line in worker_status. A worker in the investigation phase
        // emits checkpoint events but no edits; showing "last activity: 45s ago
        // (checkpoint)" is the signal that tells the supervisor NOT to reset.
        // The window covers the longest stall window in scope: activity a
        // high-effort worker is still allowed must not read as none at all.
        let activity_window = scoped_workers
            .iter()
            .map(|agent| cas_factory::agent_stall_threshold_secs(agent, stall_secs))
            .fold(WORKER_ACTIVITY_WINDOW_SECS, i64::max);
        let activity_cutoff = chrono::Utc::now() - chrono::Duration::seconds(activity_window);
        let activity_events: Vec<cas_types::Event> = {
            use cas_store::{EventStore, SqliteEventStore};
            SqliteEventStore::open(&self.inner.cas_root)
                .and_then(|es| es.list_since(activity_cutoff, 200))
                .map(|events| {
                    events
                        .into_iter()
                        .filter(is_worker_activity_event)
                        .collect()
                })
                .unwrap_or_default()
        };
        // File-write telemetry is rendered as an absolute per-worker
        // timestamp, so it must not disappear merely because the broader
        // activity line uses a ten-minute freshness window. Read a bounded
        // recent slice of that event type separately.
        let file_write_events: Vec<cas_types::Event> = {
            use cas_store::{EventStore, SqliteEventStore};
            SqliteEventStore::open(&self.inner.cas_root)
                .and_then(|events| {
                    events.list_by_type(
                        cas_types::EventType::WorkerFileEdited,
                        WORKER_FILE_WRITE_SCAN_LIMIT,
                    )
                })
                .unwrap_or_default()
        };

        // Agents suppressed from pruning due to recent I/O activity or a live
        // harness PID. Used in the render loop to show the dual-signal
        // annotation (cas-1ec7 I/O / cas-3e56 process-alive).
        let mut active_io_suppressed: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let mut process_alive_suppressed: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let mut stale_pruned = 0usize;
        let held_workers = factory_session
            .as_deref()
            .and_then(cas_sessions::session_metadata::worker_holds_from_session_metadata_named)
            .unwrap_or_default();
        if let Ok(stale_agents) = store.list_stale(worker_stale_threshold_secs) {
            for agent in stale_agents {
                if cas_factory_ops::daemon::newest_agent_for_identity(store.as_ref(), &agent)
                    .is_some_and(|newest| newest.id != agent.id)
                {
                    continue;
                }
                if !agent.visible_to_factory_session(factory_session.as_deref()) {
                    continue;
                }
                if agent.role == AgentRole::Supervisor || agent.role == AgentRole::Director {
                    continue;
                }
                // cas-1ec7: suppress stale-prune when observable I/O is recent.
                if has_recent_worker_io_activity(&recent_io_events, &agent.id) {
                    active_io_suppressed.insert(agent.id.clone());
                    continue;
                }
                // cas-3e56 / cas-e98e: suppress when process proves mid-turn.
                // Prefer revive of already-Stale rows so agent_list and
                // worker_status agree on Active identity.
                if agent_process_is_alive(&agent) {
                    process_alive_suppressed.insert(agent.id.clone());
                    let _ = store.revive(&agent.id);
                    continue;
                }
                // cas-2e81: capture held leases BEFORE mark_stale revokes them,
                // then park orphaned InProgress tasks + emit worker_died.
                let held: Vec<String> = store
                    .list_agent_leases(&agent.id)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|l| l.task_id)
                    .collect();
                if store.mark_stale(&agent.id).is_ok() {
                    stale_pruned += 1;
                    if let Some(session) = factory_session.as_deref() {
                        mark_recent_registered_spawn_failed(
                            &self.inner.cas_root,
                            session,
                            &agent.name,
                            "Harness process exited during post-registration boot verification; worker_status observed a dead PID.",
                        );
                    }
                    let _ = super::super::orphan_recovery::recover_worker_vanished(
                        &self.inner.cas_root,
                        store.as_ref(),
                        &agent,
                        &held,
                        "worker_status stale prune (heartbeat gone, process not alive)",
                    );
                }
            }
        }

        // A shared `cas serve` process can keep heartbeating after the
        // interactive harness has exited. Fresh heartbeat data must not make
        // that dead harness look active until the daemon's next heartbeat
        // tick; worker_status is an operator poll and can resolve the typed
        // PID fingerprint immediately. Legacy rows without a PID retain the
        // heartbeat-only behavior.
        if let Ok(active_agents) = store.list(Some(AgentStatus::Active)) {
            for agent in active_agents {
                if !agent.visible_to_factory_session(factory_session.as_deref())
                    || agent.role != AgentRole::Worker
                    || agent.pid.is_none()
                    || agent_process_is_alive(&agent)
                {
                    continue;
                }
                let held: Vec<String> = store
                    .list_agent_leases(&agent.id)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|lease| lease.task_id)
                    .collect();
                if store.mark_stale(&agent.id).is_ok() {
                    stale_pruned += 1;
                    if let Some(session) = factory_session.as_deref() {
                        mark_recent_registered_spawn_failed(
                            &self.inner.cas_root,
                            session,
                            &agent.name,
                            "Harness process exited during post-registration boot verification; worker_status observed a dead PID.",
                        );
                    }
                    let _ = super::super::orphan_recovery::recover_worker_vanished(
                        &self.inner.cas_root,
                        store.as_ref(),
                        &agent,
                        &held,
                        "worker_status process liveness check (harness exited)",
                    );
                }
            }
        }

        // cas-2e81: reclaim expired leases and park tasks when the holder is
        // already dead/stale (lease expiry alone must not silence orphans).
        if let Ok(active_leases) = store.list_active_leases() {
            let now = chrono::Utc::now();
            let expired: Vec<(String, String)> = active_leases
                .into_iter()
                .filter(|l| l.expires_at < now)
                .map(|l| (l.task_id, l.agent_id))
                .collect();
            if !expired.is_empty() {
                let _ = store.reclaim_expired_leases();
                let _ = super::super::orphan_recovery::recover_expired_leases_for_dead_holders(
                    &self.inner.cas_root,
                    store.as_ref(),
                    &expired,
                    worker_stale_threshold_secs,
                );
            }
        }

        let agents: Vec<_> = store
            .list(Some(AgentStatus::Active))
            .map_err(|e| {
                Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    format!("Failed to list agents: {e}"),
                )
            })?
            .into_iter()
            .filter(|a| a.visible_to_factory_session(factory_session.as_deref()))
            .filter(|agent| agent.role != AgentRole::Worker || visible(agent))
            .collect();
        let mut duplicate_names = std::collections::BTreeSet::new();
        let mut seen_identities = std::collections::BTreeSet::new();
        for agent in &agents {
            let identity = (agent.role.to_string(), agent.name.clone());
            if !seen_identities.insert(identity) {
                duplicate_names.insert(agent.name.clone());
            }
        }
        let (agents, duplicate_registrations_filtered) = dedupe_authoritative_agents(agents);

        // cas-2e81: always surface recently-died-while-leased even when the
        // Active roster is empty — "None active" must not hide a mid-P0 crash.
        let live_worker_names: std::collections::HashSet<String> = agents
            .iter()
            .filter(|agent| agent.role == AgentRole::Worker)
            .map(|agent| agent.name.clone())
            .collect();
        let died_section = super::super::orphan_recovery::format_recently_died_while_leased(
            &self.inner.cas_root,
            store.as_ref(),
            factory_session.as_deref(),
            3600, // 1h window
            &live_worker_names,
        );

        // GH #60: recent spawn lifecycle, resolved once for both render paths.
        // Load it BEFORE the empty-roster early return — "no agents" is
        // precisely the case where a failed or unconsumed spawn is the answer,
        // and the old output said only "None active", which reads like an
        // empty fleet rather than a spawn that died.
        // cas-73b5 (GH #970): a wedged daemon loop or an undrained spawn queue
        // goes above everything else; the daemon cannot report it itself.
        let daemon_health_section = factory_session
            .as_deref()
            .map(|session| {
                crate::factory_daemon_health::worker_status_section(&self.inner.cas_root, session)
            })
            .unwrap_or_default();
        let spawn_section = factory_session
            .clone()
            .and_then(|session| {
                crate::store::open_spawn_queue_store(&self.inner.cas_root)
                    .ok()
                    .and_then(|queue| queue.recent_spawn_lifecycle(&session, 10).ok())
            })
            .map(|rows| format_spawn_lifecycle_section(&rows, chrono::Utc::now()))
            .unwrap_or_default();

        // cas-7787 (GH #160): lifecycle relays that expired without ever
        // reaching the supervisor. This goes FIRST, above the roster, and is
        // rendered even when no agents are registered — the whole failure mode
        // being fixed is that a lost relay left no trace anywhere, so the
        // fleet read silence as "nothing is waiting on me".
        let undelivered_relays = crate::store::open_prompt_queue_store(&self.inner.cas_root)
            .ok()
            .map(|queue| {
                // A terminal task is positive evidence that the lifecycle
                // relay's requested supervisor action is moot. Reconcile it
                // durably (while retaining the forensic prompt row) before
                // sampling the remaining actionable backlog. Scan the same
                // bounded maximum as worker-death coalescing so task-free
                // informational deaths cannot occupy the ten-row display cap.
                // cas-5871: a relay to a supervisor whose session has ended
                // can no longer be acted on by anyone it was for either. One
                // call; it takes the write lock only when a relay is due.
                let _ = queue.reconcile_lifecycle_relays();
                if req.detail.unwrap_or(false) {
                    queue.list_undelivered_lifecycle_relays_with_holds(i64::MAX as usize)
                } else {
                    queue.list_undelivered_lifecycle_relays(cas_recovery::worker_deaths::WORKER_DEATH_COALESCE_SCAN_LIMIT)
                }.unwrap_or_default()
            })
            .unwrap_or_default();
        let undelivered_section = if req.detail.unwrap_or(false) {
            format_undelivered_relay_detail_at(&undelivered_relays, chrono::Utc::now(), true)
        } else {
            format_undelivered_relay_section(&undelivered_relays)
        };

        // GH #699: `agents` is scoped to the caller's factory session, so a
        // second supervisor live on this same clone never appeared here — yet
        // both share this `.cas/` state and either one's reset, merge or
        // shutdown can reap the other's workers. Re-read the roster unscoped
        // so every surface below can name every live supervisor session on the
        // checkout, including the "no agents of my own" path that the second
        // supervisor lands on first.
        let now = chrono::Utc::now();
        let live_supervisor_sessions: Vec<_> = store
            .list(None)
            .map(|all| crate::factory_supervisor_overlap::live_supervisor_sessions(&all, now))
            .unwrap_or_default();
        let shared_clone_warning = (live_supervisor_sessions.len() > 1).then(|| {
            format!(
                "⚠ {}\n\n",
                crate::factory_supervisor_overlap::render_shared_clone_warning(
                    &live_supervisor_sessions,
                    &self.inner.cas_root,
                )
            )
        });

        if agents.is_empty() {
            let mut msg = format!(
                "{}\n{idle_peer_hint}No active agents registered in this scope.\n\nNote: Factory TUI must be running for agents to be registered.",
                render_worker_status_scope(
                    factory_session.as_deref(),
                    scoped_worker_count,
                    outside_scope_worker_count,
                )
            );
            for (name, observation) in &liveness_rows {
                msg.push_str(&format!("\n{} | {name}", observation.detail()));
            }
            if !daemon_health_section.is_empty() {
                msg.push_str("\n\n");
                msg.push_str(daemon_health_section.trim_end());
                msg.push('\n');
            }
            if let Some(warning) = shared_clone_warning.as_deref() {
                msg.push_str("\n\n");
                msg.push_str(warning);
            }
            let capacity = crate::factory_capacity_wait::render(&self.inner.cas_root,
                factory_session.as_deref(), chrono::Utc::now());
            if !capacity.is_empty() { msg.push_str(&format!("\n{capacity}\n")); }
            msg.push_str(&undelivered_section);
            msg.push_str(&spawn_section);
            msg.push_str(&died_section);
            msg.push('\n');
            msg.push_str(&peers_section);
            if stale_pruned > 0 {
                msg.push_str(&format!(
                    "\nFiltered stale agent record(s): {stale_pruned} (>{worker_stale_threshold_secs}s heartbeat age)\n"
                ));
            }
            msg.push_str(&format!("\n{binary_versions}\n"));
            return Ok(Self::success(if compact {
                bounded_tool_summary(&msg, "factory action=worker_status full=true")
            } else { msg }));
        }

        let owned = supervisor_owned_workers();
        let mut output = format!(
            "Worker Status\n=============\n{}\n\n",
            render_worker_status_scope(
                factory_session.as_deref(),
                scoped_worker_count,
                outside_scope_worker_count,
            )
        );
        let not_live: Vec<_> = liveness_rows
            .iter()
            .filter(|(name, _)| !agents.iter().any(|agent| &agent.name == name))
            .collect();
        if !compact {
            for (name, observation) in &not_live {
                output.push_str(&format!("{} | {name}\n", observation.detail()));
            }
        }
        output.push_str(&daemon_health_section);
        output.push_str(&undelivered_section);
        output.push_str(&idle_peer_hint);
        // cas-cce1: everything above the cut is urgent and stays first; the
        // compact view puts the live roster here and bounds only what follows.
        let urgent_len = output.len();
        if compact && !not_live.is_empty() {
            let rows: Vec<_> = not_live
                .iter()
                .map(|(name, observation)| format!("{name} ({})", observation.state.as_str()))
                .collect();
            output.push_str(&format!("Not live ({}): {}\n", rows.len(), rows.join(", ")));
        }
        if duplicate_registrations_filtered > 0 {
            output.push_str(&format!(
                "Collapsed {duplicate_registrations_filtered} superseded registry row(s) for: {}\n\n",
                duplicate_names.into_iter().collect::<Vec<_>>().join(", ")
            ));
        }

        // cas-d165 (Finding 2): assignees of currently InProgress tasks,
        // resolved ONCE for the whole roster. `has_in_progress_task` below
        // must not rely on lease presence alone — leases are a fixed-
        // duration claim nothing in production renews (see the long
        // comment at the `has_in_progress_task` computation), so they
        // silently expire under a genuinely working agent. Real task
        // assignment is the ground truth; a lease is corroborating (and
        // currently the only) evidence *before* that expiry.
        // GH #67: keep the whole task, not just the assignee name. The
        // supervisor had to open the task store (or the worktree) to learn
        // WHICH task a worker was holding; the roster knew all along.
        //
        // cas-e728 (GH #105): every task list here is read at RENDER time, and
        // the lease check below is cross-referenced against them, so a task
        // that closed a second ago can never keep reading as in-progress.
        // cas-e728: a failed read must not masquerade as "nobody has a task".
        // Every worker's task line and stall verdict derives from these lists,
        // so silently defaulting to empty would turn one SQLITE_BUSY into a
        // whole status page of false reassurance.
        let mut task_read_failed = false;
        let all_in_progress_tasks: Vec<cas_types::Task> = {
            use crate::store::open_task_store;
            match open_task_store(&self.inner.cas_root)
                .map_err(|e| e.to_string())
                .and_then(|ts| {
                    ts.list(Some(cas_types::TaskStatus::InProgress))
                        .map_err(|e| e.to_string())
                }) {
                Ok(tasks) => tasks,
                Err(error) => {
                    tracing::warn!(
                        %error,
                        "cas-e728: worker_status could not read in-progress tasks"
                    );
                    task_read_failed = true;
                    Vec::new()
                }
            }
        };
        // cas-e728: the set of tasks that are in progress *right now*. A lease
        // is a fixed-duration row that outlives the work — closing a task
        // through any path that does not explicitly release it (a direct status
        // update, a supervisor-side close, a crashed worker) leaves the lease
        // on the books for the rest of its duration (default 30 minutes). Before
        // this set existed, that stale lease alone made `has_in_progress_task`
        // true, so `worker_status` told supervisors a finished worker had a task
        // "in progress" and rendered `⚠ STALLED ... while task in progress` at
        // it — the stale attribution behind the wrongful stall accusations in
        // the report.
        let mut unfinished_task_ids: std::collections::HashSet<String> =
            all_in_progress_tasks.iter().map(|t| t.id.clone()).collect();
        let in_progress_tasks: Vec<cas_types::Task> = all_in_progress_tasks
            .into_iter()
            .filter(|t| t.assignee.is_some())
            .collect();
        let in_progress_assignees: std::collections::HashSet<String> = in_progress_tasks
            .iter()
            .filter_map(|t| t.assignee.clone())
            .collect();
        // cas-e728 (GH #105): the finished-awaiting-merge state is the anomaly
        // the stall flag structurally cannot see — the worker is healthy, its
        // work is done, and it is waiting on the SUPERVISOR. It rendered as
        // "task: none assigned", indistinguishable from an idle worker with
        // nothing to do, so it read as "free" when it was actually blocking.
        let parked_tasks: Vec<cas_types::Task> = {
            use crate::store::open_task_store;
            open_task_store(&self.inner.cas_root)
                .ok()
                .map(|ts| {
                    [
                        cas_types::TaskStatus::AwaitingMerge,
                        // cas-e728: Blocked literally means "waiting on
                        // something". It is not in progress, so it must not
                        // count toward the stall verdict — but it must still be
                        // NAMED, or a blocked worker renders as idle-with-
                        // nothing-to-do, the same hole this fix closes for
                        // awaiting-merge.
                        cas_types::TaskStatus::Blocked,
                    ]
                    .into_iter()
                    .flat_map(|status| ts.list(Some(status)).unwrap_or_default())
                    .filter(|task| task.assignee.is_some())
                    .collect()
                })
                .unwrap_or_default()
        };
        // cas-78bf: retain assigned Open tasks (including their assignment
        // timestamp) so worker_status can distinguish the normal dispatch
        // grace window from a worker that has held work without ever
        // starting it past the configured stall threshold.
        let capacity = crate::factory_capacity_wait::render(&self.inner.cas_root,
            factory_session.as_deref(), chrono::Utc::now());
        if !capacity.is_empty() { output.push_str(&format!("{capacity}\n\n")); }
        let all_open_tasks: Vec<cas_types::Task> = {
            use crate::store::open_task_store;
            match open_task_store(&self.inner.cas_root)
                .map_err(|e| e.to_string())
                .and_then(|ts| {
                    ts.list(Some(cas_types::TaskStatus::Open))
                        .map_err(|e| e.to_string())
                }) {
                Ok(tasks) => tasks,
                Err(error) => {
                    tracing::warn!(%error, "cas-e728: worker_status could not read open tasks");
                    task_read_failed = true;
                    Vec::new()
                }
            }
        };
        // cas-e728: a lease taken between `claim` and `start` points at a task
        // that is still Open — that IS work in flight, so Open counts as
        // unfinished here. What must NOT count is a task that has reached a
        // terminal-for-the-worker state (Closed, AwaitingMerge,
        // AwaitingMerge): the work is over, and only the lease row
        // outlived it.
        unfinished_task_ids.extend(all_open_tasks.iter().map(|t| t.id.clone()));
        let assigned_open_tasks: Vec<cas_types::Task> = all_open_tasks
            .into_iter()
            .filter(|task| task.assignee.is_some())
            .collect();

        let workers: Vec<_> = agents
            .iter()
            // The session scopes this roster. CAS_FACTORY_WORKER_NAMES is fixed
            // at supervisor launch and omits workers spawned later.
            .filter(|a| a.role == AgentRole::Worker)
            .collect();
        let outbound_targets: std::collections::BTreeSet<String> = agents
            .iter()
            .filter(|agent| {
                agent.role == AgentRole::Supervisor || agent.role == AgentRole::Director
            })
            .map(|agent| agent.name.clone())
            .chain(["supervisor".to_string(), "director".to_string()])
            .collect();
        let outbound_target_refs: Vec<&str> = outbound_targets.iter().map(String::as_str).collect();
        // cas-e728 (GH #105): per-worker inbox state — how many messages the
        // worker has NOT consumed, and how old the oldest one is.
        //
        // Keyed on recipient-seen state, NOT `processed_at`: the daemon stamps
        // `processed_at` the instant it hands a row to the transport, so that
        // column answers "has the daemon ticked", not "has the worker read
        // it" — counting it would report an empty inbox for precisely the case
        // this signal exists to catch (message delivered, worker never woke).
        // The shared store query also fans `all_workers` broadcasts out to
        // every recipient, so a broadcast nobody acted on can no longer render
        // as "inbox empty".
        //
        // Read-only by construction: a supervisor polling status must never
        // mark a worker's mail seen.
        //
        // cas-f08d (GH #147): the count alone was not enough. A fired reminder
        // is delivered through this same queue, and the wait pattern workers
        // are REQUIRED to follow (act once, arm a reminder, end the turn) never
        // calls `inbox_poll` — so a reminder the worker demonstrably acted on
        // stayed "unread" forever and read as a wedged harness. The rows are
        // therefore also read (never consumed) and joined against pending
        // reminders so the two can be told apart.
        let now = chrono::Utc::now();
        let pending_reminder_waits = pending_reminder_waits(&self.inner.cas_root, now);
        let prompt_queue = crate::store::open_prompt_queue_store(&self.inner.cas_root).ok();
        let inbox_state: std::collections::HashMap<String, WorkerInbox> = prompt_queue
            .as_ref()
            .map(|queue| {
                workers
                    .iter()
                    .map(|agent| {
                        let count = queue
                            .count_unseen_for_recipient(&agent.name, factory_session.as_deref())
                            .unwrap_or(0);
                        let oldest = queue
                            .oldest_unseen_age_secs_for_recipient(
                                &agent.name,
                                factory_session.as_deref(),
                            )
                            .unwrap_or(None);
                        let rows: Vec<UnseenDelivery> = queue
                            .peek_unseen_for_recipient(
                                &agent.name,
                                factory_session.as_deref(),
                                WORKER_INBOX_PEEK_LIMIT,
                            )
                            .unwrap_or_default()
                            .iter()
                            .map(UnseenDelivery::from_queued)
                            .collect();
                        let inbox = classify_worker_inbox(
                            count,
                            oldest,
                            &rows,
                            pending_reminder_waits.get(agent.id.as_str()).copied(),
                            now,
                        );
                        (agent.name.clone(), inbox)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let self_name = std::env::var("CAS_AGENT_NAME").ok();
        let supervisors: Vec<_> = agents
            .iter()
            .filter(|a| {
                (a.role == AgentRole::Supervisor || a.role == AgentRole::Director)
                    && if owned.is_some() {
                        // When scoped, only show this supervisor (not others)
                        self_name.as_ref() == Some(&a.name)
                    } else {
                        true
                    }
            })
            .collect();

        // The roster above is session-scoped; the unscoped read hoisted before
        // the empty-agents branch supplies every other live supervisor on this
        // clone (GH #699), so this section names them instead of hiding them.
        let rendered_names: std::collections::BTreeSet<&str> =
            supervisors.iter().map(|a| a.name.as_str()).collect();

        // cas-5087: naming the other live supervisors was only half the answer.
        // Before a gate an operator needs to know WHAT each of them is in the
        // middle of, because that is what decides whether a merge, reset or
        // shutdown collides with somebody's release.
        //
        // Read once for the whole block. A failed read is reported as
        // `Unavailable` on every row rather than silently rendering "no epic":
        // this surface is checked immediately before destructive actions, so a
        // missing signal must never read as a reassuring one — and it must
        // never fail the whole report either (cas-e728's rule for this page).
        let (supervisor_epics, supervisor_epic_read_failed) = {
            use crate::store::open_task_store;
            match open_task_store(&self.inner.cas_root).map_err(|e| e.to_string()) {
                Ok(ts) => {
                    let mut epics = Vec::new();
                    let mut failed = false;
                    for status in [
                        cas_types::TaskStatus::Open,
                        cas_types::TaskStatus::InProgress,
                        cas_types::TaskStatus::Blocked,
                    ] {
                        match ts.list(Some(status)) {
                            Ok(tasks) => epics.extend(
                                tasks
                                    .into_iter()
                                    .filter(|t| t.task_type == cas_types::TaskType::Epic),
                            ),
                            Err(error) => {
                                tracing::warn!(
                                    %error,
                                    ?status,
                                    "cas-5087: worker_status could not read epics for supervisor attribution"
                                );
                                failed = true;
                            }
                        }
                    }
                    (epics, failed)
                }
                Err(error) => {
                    tracing::warn!(
                        %error,
                        "cas-5087: worker_status could not open the task store for supervisor attribution"
                    );
                    (Vec::new(), true)
                }
            }
        };
        let supervisor_epic = |agent_id: &str, agent_name: &str, session: Option<&str>| {
            if supervisor_epic_read_failed {
                return crate::factory_supervisor_overlap::SupervisorEpic::Unavailable;
            }
            let focus = session
                .map(str::trim)
                .filter(|session| !session.is_empty())
                .and_then(cas_sessions::epic_focus::preferred_epic_id_from_session_metadata_named);
            crate::factory_supervisor_overlap::resolve_supervisor_epic(
                agent_id,
                agent_name,
                focus.as_deref(),
                &supervisor_epics,
            )
        };
        let actionable_idle_label = |session: Option<&str>| {
            session
                .and_then(cas_sessions::session_metadata::supervisor_progress_from_session_metadata_named)
                .map(|(_, tracker)| tracker.actionable_idle_minutes_at(now))
                .map(|minutes| format!(" [actionable-idle: {minutes}m]"))
                .unwrap_or_default()
        };

        if !supervisors.is_empty() || live_supervisor_sessions.len() > 1 {
            output.push_str("Supervisors:\n");
            for agent in &supervisors {
                let elapsed = (now - agent.last_heartbeat).num_seconds();
                let since = format!("{elapsed}s ago");
                let epic = supervisor_epic(
                    &agent.id,
                    &agent.name,
                    agent
                        .factory_session
                        .as_deref()
                        .or(factory_session.as_deref()),
                );
                output.push_str(&format!(
                    "  • {} (heartbeat: {}){}{}\n",
                    &agent.name,
                    since,
                    epic.render(),
                    actionable_idle_label(
                        agent.factory_session.as_deref().or(factory_session.as_deref())
                    )
                ));
            }
            for session in &live_supervisor_sessions {
                if rendered_names.contains(session.name.as_str()) {
                    continue;
                }
                let elapsed = (now - session.last_heartbeat).num_seconds();
                let epic = supervisor_epic(&session.id, &session.name, session.session.as_deref());
                output.push_str(&format!(
                    "  • {} (heartbeat: {elapsed}s ago) [other session — shares this clone]{}{}\n",
                    session.label(),
                    epic.render(),
                    actionable_idle_label(session.session.as_deref())
                ));
            }
            output.push('\n');
        }

        if let Some(warning) = shared_clone_warning.as_deref() {
            output.push_str(warning);
        }

        output.push_str(&peers_section);
        output.push('\n');

        // cas-cce1: rendered apart from `output` so the compact view can put
        // the live roster right under the scope header, out of the byte bound.
        let mut workers_section = String::new();
        if workers.is_empty() {
            workers_section.push_str("Workers: None active\n");
        } else {
            workers_section.push_str(&format!("Workers ({}):\n", workers.len()));
            for agent in workers {
                let elapsed = (chrono::Utc::now() - agent.last_heartbeat).num_seconds();
                let since = format!("{elapsed}s ago");
                // cas-8240 two-band model — see `liveness_label_for`.
                //
                // cas-1ec7: prefer "[heartbeat stale, active I/O]" over "[stale]"
                // for workers that were suppressed from the stale-prune because a
                // recent WorkerFileEdited/WorkerGitCommit event confirms they are
                // still making progress despite a heartbeat lapse (e.g. during a
                // long cargo build/test run).
                //
                // cas-3e56: "[alive — heartbeat stale]" when the registered
                // harness PID is still live. Honest dual-signal so supervisors
                // never re-spawn solely on heartbeat age.
                let liveness_label = if active_io_suppressed.contains(&agent.id) {
                    " [heartbeat stale, active I/O]"
                } else if process_alive_suppressed.contains(&agent.id) {
                    " [alive — heartbeat stale]"
                } else {
                    liveness_label_for(elapsed)
                };
                let held_label = if held_workers.contains(&agent.name) {
                    " [HELD]"
                } else {
                    ""
                };
                let held_task = in_progress_tasks.iter().chain(parked_tasks.iter()).find(|task| {
                    cas_types::task_assignee_matches(task.assignee.as_deref(), &agent.id, &agent.name)
                });
                let worktree_status = collect_worker_worktree_status_with_timeout(
                    &self.inner.cas_root,
                    agent,
                    held_task,
                    std::time::Duration::from_secs(2),
                    std::path::Path::new("gh"),
                )
                .await;
                let clone_path = worktree_status.clone_path;
                let clone_info = worktree_status.clone_info;
                // cas-844bf: git introspection — branch/HEAD/ahead-behind/dirty/PR
                let git_info = worktree_status.git_info;
                let session_uuid = agent.cc_session_id.as_deref().unwrap_or(&agent.id);
                let worker_cli = worker_cli_from_agent(agent);
                // Claude can suspend a team worker before writing its
                // `tool_use` to the transcript. Read the native lead inbox
                // independently so status remains actionable for both the
                // destructive Bash classifier and heredoc/file-rewrite
                // cases observed in the factory.
                let pending_permission = (worker_cli == cas_mux::SupervisorCli::Claude)
                    .then(|| {
                        pending_permission_for_worker(
                            &agent.name,
                            agent.factory_session.as_deref().or(factory_session.as_deref()),
                            agent.metadata.get("worker_account_dir").map(String::as_str),
                        )
                    })
                    .flatten();
                let opencode_observation = (worker_cli == cas_mux::SupervisorCli::OpenCode)
                    .then(|| {
                        crate::tools::service::opencode_liveness::observe(
                            &self.inner.cas_root,
                            session_uuid,
                            now.timestamp_millis().max(0) as u64,
                            agent_process_is_alive(agent),
                        )
                    })
                    .flatten();
                let liveness_label = if worker_cli == cas_mux::SupervisorCli::OpenCode {
                    match opencode_observation
                        .as_ref()
                        .map(|observation| observation.verdict)
                    {
                        Some(cas_mux::OpenCodeLivenessVerdict::Signal(
                            cas_mux::OpenCodeLiveness::Busy,
                        ))
                        | Some(cas_mux::OpenCodeLivenessVerdict::Signal(
                            cas_mux::OpenCodeLiveness::Idle,
                        ))
                        | Some(cas_mux::OpenCodeLivenessVerdict::ProcessAliveFallback) => {
                            " [alive — OpenCode mapped session]"
                        }
                        Some(cas_mux::OpenCodeLivenessVerdict::Signal(
                            cas_mux::OpenCodeLiveness::Error,
                        )) => " [OpenCode error signal]",
                        Some(cas_mux::OpenCodeLivenessVerdict::Signal(
                            cas_mux::OpenCodeLiveness::Deleted,
                        )) => " [OpenCode session deleted]",
                        None if agent_process_is_alive(agent) => {
                            " [OpenCode plugin not loaded]"
                        }
                        _ => liveness_label,
                    }
                } else {
                    liveness_label
                };
                // Scan-based harness resolution is a bounded-TTL lookup after
                // the first poll for this worker. Keep the rich result so the
                // same lookup feeds context/activity/in-flight evidence and
                // hard-dead salvage diagnostics. Claude retains its single
                // stat fast path.
                let transcript_resolution_for_worker =
                    worker_status_uses_scanned_transcript(worker_cli).then(|| {
                        worker_status_cached_transcript_resolution_for_account(
                            clone_path.as_deref(),
                            session_uuid,
                            worker_cli,
                            agent.metadata.get("worker_account_dir").map(String::as_str),
                        )
                    });
                let transcript_path_for_worker = transcript_resolution_for_worker
                    .as_ref()
                    .and_then(|cached| {
                        worker_status_path_from_resolution(cached.resolution.clone(), worker_cli)
                    })
                    .or_else(|| {
                        (worker_cli == cas_mux::SupervisorCli::Claude)
                            .then(|| transcript_path_fast(clone_path.as_deref(), session_uuid))
                            .flatten()
                    });
                // A Codex MCP server can keep the registry heartbeat fresh
                // after the interactive harness has terminally rejected every
                // turn for exhausted account credits. Prefer the harness's
                // own terminal record over that process-only heartbeat.
                let usage_limited = codex_rollout_reports_usage_limit(
                    transcript_path_for_worker.as_deref(),
                    worker_cli,
                );
                // cas-4fb9 / cas-71d9: checkpoint/heartbeat freshness cannot
                // answer whether the harness actually started a turn. Render
                // the harness's own artifact-backed turn observation
                // separately; Claude's transcript is now authoritative too.
                let harness_turn_info = if worker_cli == cas_mux::SupervisorCli::OpenCode {
                    String::new()
                } else {
                    format_harness_turn_observation(
                        worker_cli,
                        transcript_path_for_worker.as_deref(),
                    )
                };
                let turn_start_observable = if worker_cli == cas_mux::SupervisorCli::OpenCode {
                    opencode_observation
                        .as_ref()
                        .is_some_and(|observation| observation.state.last_activity_at.is_some())
                } else {
                    harness_publishes_turn_start(worker_cli) && transcript_path_for_worker.is_some()
                };
                // Surface transcript path only for hard-dead workers so the
                // supervisor can salvage whatever was in-flight when the CC
                // client died (cas-2749 AC: transcript-path-surfacing on
                // crash). The `[stale]` tier does NOT emit the transcript —
                // a worker lagging past 30s under scheduler jitter does not
                // need its transcript surfaced yet, and emitting it there
                // would produce the false-positive noise cas-8240 is fixing.
                //
                // cas-900b: when we do emit, render the rich harness-aware
                // resolution. It surfaces the real path, a labelled likely
                // path, or every ambiguous candidate, plus session_id so a
                // supervisor can independently search the transcript tree.
                //
                // In factory mode, `agent.id` is the CC SessionStart UUID
                // (daemon.rs + server/mod.rs both construct the Agent via
                // `Agent::new(session_id, name)`). If `cc_session_id` is
                // ever populated separately in the future we prefer it —
                // but for now `id` is the right key and has been correct
                // since cas-2749.
                let transcript_info = if worker_cli == cas_mux::SupervisorCli::OpenCode {
                    let mapped_live = opencode_observation.as_ref().is_some_and(|observation| {
                        matches!(
                            observation.verdict,
                            cas_mux::OpenCodeLivenessVerdict::Signal(
                                cas_mux::OpenCodeLiveness::Busy
                            ) | cas_mux::OpenCodeLivenessVerdict::Signal(
                                cas_mux::OpenCodeLiveness::Idle
                            ) | cas_mux::OpenCodeLivenessVerdict::ProcessAliveFallback
                        )
                    });
                    if elapsed < WORKER_DEAD_SECS || mapped_live {
                        String::new()
                    } else {
                        opencode_observation.as_ref().map_or_else(
                            // The status line below gives the reason.
                            || "\n    OpenCode export: no recorded session".to_string(),
                            |observation| {
                                crate::tools::service::opencode_liveness::export_session(
                                    observation,
                                    agent.metadata.get("worker_account_dir").map(String::as_str),
                                )
                                .map(|export| {
                                    format!(
                                        "\n    OpenCode export (bounded, mapped session):\n        {}",
                                        export.replace('\n', "\n        ")
                                    )
                                })
                                .unwrap_or_else(|error| {
                                    format!("\n    OpenCode export: unavailable ({error})")
                                })
                            },
                        )
                    }
                } else if elapsed >= WORKER_DEAD_SECS
                    && !process_alive_suppressed.contains(&agent.id)
                    && !active_io_suppressed.contains(&agent.id)
                {
                    hard_dead_worker_transcript_block(
                        transcript_resolution_for_worker.as_ref(),
                        clone_path.as_deref(),
                        session_uuid,
                        worker_cli,
                    )
                } else {
                    String::new()
                };
                // Surface session UUID alongside the friendly name so the
                // supervisor can cross-reference task-ownership errors
                // ("owned by worker-backfill (0a7f2802-...)") without manual
                // table-lookup. cas-85bf.
                let model_info = match (
                    agent.metadata.get("worker_model"),
                    agent.metadata.get("worker_effort"),
                ) {
                    (Some(model), Some(effort)) => {
                        format!("\n    model: {model}\n    effort: {effort}")
                    }
                    (Some(model), None) => format!("\n    model: {model}\n    effort: unknown"),
                    (None, Some(effort)) => format!("\n    model: unknown\n    effort: {effort}"),
                    (None, None) => String::new(),
                };
                let account_info = agent.metadata.get("worker_account_dir").map_or_else(
                    || "\n    account: default/inherited".to_string(),
                    |account| format!("\n    account: {account}"),
                );
                let account_info = match agent.metadata.get("worker_transport") {
                    Some(transport) => format!("{account_info}\n    transport: {transport}"),
                    None => account_info,
                };
                let account_info = if usage_limited {
                    format!("{account_info}{}", worker_usage_reset_lines(agent, transcript_path_for_worker.as_deref(), now))
                } else { account_info };
                // Context usage (cas-573c): cheap tail-read of the session
                // transcript to surface a coarse band so the supervisor can
                // proactively preserve work before compaction. Falls back
                // silently when the transcript isn't found yet (new workers).
                //
                // cas-d165: hoisted out of the `context_info` block so the
                // same resolved path can also feed the in-flight-tool-call
                // check below — one resolution, two consumers, instead of
                // globbing/reading the transcript twice per worker.
                let context_usage = transcript_path_for_worker
                        .as_deref()
                    .and_then(|path| worker_context_usage(&self.inner.cas_root, agent, path));
                let context_info = context_usage
                    .map(|usage| {
                        format_context_usage(
                            &self.inner.cas_root,
                            agent,
                            usage,
                            context_recycle_threshold_percent,
                        )
                    })
                    .unwrap_or_default();
                let compaction_info = format_context_checkpoint_status(&agent.metadata);
                // cas-86c5: surface per-worker "last activity" age so the
                // supervisor can distinguish an actively-investigating worker
                // (no edits yet, but recent checkpoint events) from one that
                // is truly stalled. A clean diff + fresh checkpoint is normal
                // during the analysis phase; no events for >5 min is a stall.
                // cas-9829: a worker with an in-progress task and no
                // activity past `stall_threshold_secs` is STALLED, not
                // merely "investigating" — the soft hedge reads as fine and
                // is easy to skim past in a supervisor's manual poll.
                //
                // cas-d165 (Finding 2, ozer wave-2 report): a lease is a
                // fixed-duration claim that NOTHING in production ever
                // renews (`renew_lease` has no MCP-tool call site — grep
                // confirms it's dead outside tests). Any task that runs
                // longer than the configured lease duration (default 30m,
                // `[lease] default_duration_mins`) has its lease reclaimed
                // by the `reclaim_expired_leases` sweep above **even while
                // the worker is genuinely, actively working** — heartbeat
                // freshness alone keeps `recover_expired_leases_for_dead_holders`
                // from touching the task, so `task.status`/`assignee` stay
                // exactly as they were, but `list_agent_leases` now returns
                // empty. Gating `has_in_progress_task` on the lease alone
                // therefore silently goes blind ~30 minutes into every
                // single task, tripping exactly the "task list
                // status=in_progress returns ZERO despite every worker
                // having an assignee" symptom from the fleet-wide-wedge
                // report. Fixed by ALSO checking real task assignment
                // (`in_progress_assignees`, built once above from
                // `task_store.list(InProgress)`) — a worker counts as
                // holding an assignment if it has an active lease OR an
                // InProgress task assigned to its name/id, matching the
                // supervisor's "assignment-or-lease, not lease alone"
                // guidance.
                //
                // cas-e728 (GH #105): a lease only corroborates in-progress
                // work while the task it points at is STILL in progress.
                // Leases are never renewed and are not always released on
                // close, so an unqualified `!leases.is_empty()` kept a
                // finished worker looking busy for the rest of the lease
                // duration (default 30m) and drove `⚠ STALLED ... while task
                // in progress` at workers with nothing assigned.
                let has_in_progress_task = store
                    .list_agent_leases(&agent.id)
                    .map(|leases| {
                        leases
                            .iter()
                            .any(|lease| unfinished_task_ids.contains(&lease.task_id))
                    })
                    .unwrap_or(false)
                    || in_progress_assignees.iter().any(|assignee| cas_types::task_assignee_matches(Some(assignee), &agent.id, &agent.name));
                // cas-a653: hook-less harnesses (Codex) only emit Cassy events
                // on their own MCP calls — fold in the transcript's own mtime
                // so this doesn't freeze at the age of the last Cassy call
                // while the worker keeps working via exec_command/apply_patch.
                // Reuses the same transcript path already resolved above for
                // context_info/in_flight_tool_call, and the same
                // wedged::transcript_mtime_age primitive `is-wedged` trusts.
                let artifact_last_activity = last_worker_activity_secs_with_harness_turn(
                    &activity_events,
                    &agent.id,
                    worker_cli,
                    transcript_path_for_worker.as_deref(),
                    now,
                );
                let last_activity = if worker_cli == cas_mux::SupervisorCli::OpenCode {
                    opencode_observation
                        .as_ref()
                        .and_then(|observation| {
                            crate::tools::service::opencode_liveness::last_activity_secs(
                                observation,
                                now.timestamp_millis().max(0) as u64,
                            )
                        })
                        .or_else(|| last_worker_activity_secs(&activity_events, &agent.id))
                } else {
                    artifact_last_activity
                };
                let progress_timestamps = format_worker_progress_timestamps(
                    prompt_queue.as_ref().and_then(|queue| {
                        queue
                            .latest_created_at_for_targets_from_sources(
                                &[agent.name.as_str()],
                                &outbound_target_refs,
                                factory_session.as_deref(),
                            )
                            .ok()
                            .and_then(|timestamps| timestamps.into_values().max())
                    }),
                    latest_worker_file_write_at(&file_write_events, &agent.id),
                    now,
                );
                // cas-d165 (Finding 1): reuse the SAME liveness evidence as
                // cas-7e85 / `cas factory is-wedged` — an outstanding tool
                // call (e.g. a dispatched research subagent) proves the
                // worker is actively waiting on real work, regardless of
                // checkpoint age. Before this fix, that evidence only fed
                // the director's WorkerStalled auto-nudge/escalation path
                // (director/events.rs); this human-facing `⚠ STALLED`
                // banner had NO in-flight input at all, so the two could
                // (and did, live: agile-puma-14) disagree at the same
                // instant — `is-wedged` says `in-flight tool call: true`
                // while this banner said `⚠ STALLED`. Do not invent a
                // second detector: call the identical
                // `wedged::transcript_has_in_flight_tool_call` primitive
                // against the same transcript path/cli resolution already
                // computed for `context_info` above.
                let in_flight_tool_call = if worker_cli == cas_mux::SupervisorCli::OpenCode {
                    opencode_observation
                        .as_ref()
                        .is_some_and(crate::tools::service::opencode_liveness::active_tool)
                } else {
                    transcript_path_for_worker
                        .as_deref()
                        .is_some_and(|path| transcript_has_in_flight_tool_call(path, worker_cli))
                };
                // cas-058e: a completed tool call may have left a real cargo
                // build running under the worker pane. Resolve the harness PID
                // exactly as `is-wedged` does; an unreadable process tree is
                // deliberately not positive evidence and therefore cannot
                // suppress a real stall.
                let worker_pid = find_worker_pid(&RealProcessTable, &agent.name).or(agent.pid);
                let worker_pid_alive = worker_pid.is_some_and(pid_alive);
                let background_processes = worker_pid
                    .map(background_processes_for)
                    .unwrap_or(BackgroundProcessState::Unavailable);
                // cas-4143: the parked call is itself the in-flight one;
                // see wedged::classify_worker_with_pending.
                let approval_hang = is_leader_approval_hang(
                    worker_pid_alive,
                    pending_permission.as_ref(),
                    &background_processes,
                );
                let mut has_active_work = has_active_work(in_flight_tool_call, &background_processes);
                if let Some(observation) = opencode_observation.as_ref() {
                    has_active_work |=
                        crate::tools::service::opencode_liveness::has_active_work(observation);
                }
                let assigned_open_task = assigned_open_tasks.iter().find(|task| {
                    cas_types::task_assignee_matches(task.assignee.as_deref(), &agent.id, &agent.name)
                });
                let recycle_info = context_recycle_recommendation(
                    &agent.name,
                    worker_cli,
                    context_usage,
                    context_recycle_threshold_percent,
                    !has_in_progress_task
                        && assigned_open_task.is_none()
                        && !has_active_work
                        && !approval_hang,
                );
                let effective_stall_threshold =
                    cas_factory::agent_stall_threshold_secs(agent, stall_secs);
                let assigned_unstarted_elapsed = assigned_open_task.and_then(|task| {
                    assigned_unstarted_elapsed_secs(
                        task.updated_at,
                        last_activity.map(|(secs, _)| secs),
                        effective_stall_threshold,
                        in_flight_tool_call,
                        chrono::Utc::now(),
                    )
                });
                let mut stalled = !approval_hang
                    && is_worker_stalled(
                        has_in_progress_task,
                        last_activity.map(|(secs, _)| secs),
                        effective_stall_threshold,
                        has_active_work,
                    );
                // The liveness row owns the verdict: a provider error stays stalled.
                let healthy = liveness_rows.iter().any(|(name, row)| name == &agent.name
                    && matches!(row.state, super::super::worker_liveness::Liveness::Executing
                        | super::super::worker_liveness::Liveness::WaitingForInput));
                let own_tip_wait = (stalled && healthy)
                    .then(|| own_tip_wait(&self.inner.cas_root, agent, clone_path.as_deref()?.as_ref()))
                    .flatten();
                stalled &= own_tip_wait.is_none();
                // cas-e728 (GH #105): inbox depth is rendered on EVERY row, not
                // only on a row that already tripped the stall path. The most
                // common "handed work and did not wake" shape is a worker with
                // a parked or freshly assigned task — which is never "stalled"
                // — so gating this on the alert hid it exactly where it was
                // needed.
                let worker_inbox = inbox_state
                    .get(agent.name.as_str())
                    .copied()
                    .unwrap_or_default();
                let inbox_info = match worker_inbox.unread {
                    0 => String::new(),
                    count => {
                        let plural = if count == 1 { "" } else { "s" };
                        match worker_inbox.oldest_unread_secs {
                            Some(age) => format!(
                                "\n    inbox: {count} unread message{plural} (oldest {age}s)"
                            ),
                            None => format!("\n    inbox: {count} unread message{plural}"),
                        }
                    }
                };
                let rehome_info = format!("{}{}", factory_rehome_label(agent), recycle_info);
                let priority_alert = format_priority_worker_status_alert(
                    stalled,
                    last_activity,
                    effective_stall_threshold,
                    assigned_open_task
                        .zip(assigned_unstarted_elapsed)
                        .map(|(task, elapsed)| {
                            (task.id.as_str(), elapsed, effective_stall_threshold)
                        }),
                    turn_start_observable,
                    elapsed,
                    worker_inbox,
                );
                let approval_info = pending_permission.as_ref().map(|pending| {
                    if approval_hang {
                        format!(
                            "\n    awaiting leader approval: {} ({}s pending; command: {}) — no active child process",
                            pending.tool_name, pending.age_secs, pending.command_excerpt
                        )
                    } else {
                        format!(
                            "\n    leader approval pending: {} ({}s; command: {})",
                            pending.tool_name, pending.age_secs, pending.command_excerpt
                        )
                    }
                });
                let activity_info = if let Some(approval) = approval_info {
                    approval
                } else if let Some(wait) = own_tip_wait {
                    format!("\n    {wait}")
                } else if let Some(alert) = priority_alert {
                    alert
                } else if !has_in_progress_task {
                    match last_activity {
                        Some((secs, phase)) => {
                            format!("\n    last activity: {secs}s ago ({phase})")
                        }
                        None => {
                            "\n    last activity: none in last 10m (may be investigating or idle)"
                                .to_string()
                        }
                    }
                } else if has_active_work {
                    // Has an assignment, would otherwise read as stalled
                    // (old/absent checkpoint), but an in-flight tool call
                    // is direct evidence of real work in progress — never
                    // render the ambiguous "may be investigating or idle"
                    // hedge for a worker holding an assignment (AC3).
                    match last_activity {
                        Some((secs, phase)) => format!(
                            "\n    last activity: {secs}s ago ({phase}) — live background work (busy, not stalled)"
                        ),
                        None => "\n    live background work in progress (busy, not stalled — no checkpoint-class activity yet)"
                            .to_string(),
                    }
                } else {
                    match last_activity {
                        Some((secs, phase)) => {
                            format!("\n    last activity: {secs}s ago ({phase})")
                        }
                        None => {
                            // Unreachable in practice: has_in_progress_task
                            // && !has_active_work && last_activity==None
                            // always makes is_worker_stalled return true
                            // above (the None arm there stalls
                            // unconditionally absent in-flight evidence).
                            // Kept as a safe, non-hedging fallback in case
                            // that invariant ever changes.
                            "\n    last activity: none in last 10m (assigned task in progress — check in)"
                                .to_string()
                        }
                    }
                };
                // GH #67: name the assignment on the roster row itself.
                // Keep the execution evidence alongside the activity verdict;
                // legacy activity heuristics may retain an unmatched tool call
                // across a completed turn.
                // Keep the actionable activity verdict (for example
                // `between turns` or `⚠ STALLED`) and append the execution
                // evidence from the shared liveness observation. Replacing
                // the verdict with evidence makes every row lose its alert,
                // which hides both healthy turn boundaries and real stalls.
                let activity_info = if let Some((_, observation)) =
                    liveness_rows.iter().filter(|_| !compact).find(|(name, _)| name == &agent.name)
                {
                    format!("{activity_info}\n    evidence: {}", observation.evidence)
                } else {
                    activity_info
                };
                let matches_agent = |assignee: Option<&str>| {
                    cas_types::task_assignee_matches(assignee, &agent.id, &agent.name)
                };
                let parked_task = parked_tasks
                    .iter()
                    .find(|t| matches_agent(t.assignee.as_deref()));
                let task_info = format_assigned_task_info(
                    in_progress_tasks
                        .iter()
                        .find(|t| matches_agent(t.assignee.as_deref()))
                        .map(|t| (t.id.as_str(), t.title.as_str())),
                    assigned_open_task.map(|t| {
                        (
                            t.id.as_str(),
                            t.title.as_str(),
                            t.labels
                                .iter()
                                .any(|label| label == VERIFICATION_REJECTED_REOPEN_LABEL),
                        )
                    }),
                    parked_task.map(|t| (t.id.as_str(), t.title.as_str(), t.status)),
                    parked_task.is_some_and(|task| {
                        awaiting_merge_delivery_is_already_integrated(
                            &self.inner.cas_root,
                            task,
                            clone_path.as_deref(),
                        )
                    }),
                    parked_task
                        .and_then(|task| pending_verification_summary(&self.inner.cas_root, task))
                        .as_deref(),
                );
                let execution = liveness_rows
                    .iter()
                    .find(|(name, _)| name == &agent.name)
                    .map(|(_, observation)| observation.state.as_str())
                    .unwrap_or("stalled");
                if compact {
                    let availability = if usage_limited {
                        match worker_cli {
                            cas_mux::SupervisorCli::Claude => " [UNAVAILABLE: Claude usage limit]",
                            _ => " [UNAVAILABLE: Codex usage limit]",
                        }
                    } else { liveness_label };
                    let resets = if usage_limited {
                        worker_usage_reset_lines(agent, transcript_path_for_worker.as_deref(), now)
                    } else { String::new() };
                    workers_section.push_str(&format!(
                        "  liveness: {execution} | {} (heartbeat: {since}){availability}{held_label}{clone_info}{model_info}{context_info}{activity_info}{task_info}{inbox_info}{rehome_info}{resets}\n",
                        agent.name,
                    ));
                } else {
                    workers_section.push_str(&format!(
                        "  liveness: {execution} | {} (heartbeat: {}){}{}{}{}{}{}{}{}{}{}{}{}{}{}{}\n    session: {}\n",
                        &agent.name,
                        since,
                        if usage_limited {
                            match worker_cli {
                                cas_mux::SupervisorCli::Claude => " [UNAVAILABLE: Claude usage limit]",
                                _ => " [UNAVAILABLE: Codex usage limit]",
                            }
                        } else {
                            liveness_label
                        },
                        held_label,
                        clone_info,
                        git_info,
                        transcript_info,
                        model_info,
                        account_info,
                        context_info,
                        compaction_info,
                        activity_info,
                        progress_timestamps,
                        harness_turn_info,
                        task_info,
                        inbox_info,
                        rehome_info,
                        session_uuid
                    ));
                }
                if worker_cli == cas_mux::SupervisorCli::OpenCode {
                    let opencode_info =
                        crate::tools::service::opencode_liveness::render_status(
                            opencode_observation.as_ref(),
                            || {
                                crate::tools::service::opencode_liveness::plugin_not_loaded_reason(
                                    &self.inner.cas_root,
                                    session_uuid,
                                    agent.metadata.get("worker_account_dir").map(String::as_str),
                                )
                            },
                        );
                    workers_section.push_str(opencode_info.trim_start_matches('\n'));
                    workers_section.push('\n');
                }
            }
        }

        if !compact {
            output.push_str(&workers_section);
        }

        // GH #60: spawn lifecycle — which request produced which worker, and
        // which never registered.
        output.push_str(&spawn_section);

        // cas-2e81: died-while-leased section (empty-fleet vs crash distinction).
        output.push_str(&died_section);

        // cas-e728: say it out loud rather than rendering a confidently empty
        // roster of task state.
        if task_read_failed {
            output.push_str(
                "\n⚠ TASK STATE UNAVAILABLE: the task store could not be read for this poll, so \
                 every 'task:' line and stall verdict above is incomplete. Re-run worker_status \
                 before acting on it.\n",
            );
        }
        if stale_pruned > 0 {
            output.push_str(&format!(
                "\nFiltered stale agent record(s): {stale_pruned} (>{worker_stale_threshold_secs}s heartbeat age)\n"
            ));
        }

        output.push_str(&format!("\n{binary_versions}\n"));
        Ok(Self::success(if compact {
            // cas-cce1: live workers are the answer, so they are never cut;
            // only the context after them is bounded.
            format!(
                "{}{workers_section}\n{}",
                &output[..urgent_len],
                bounded_tool_summary(&output[urgent_len..], "factory action=worker_status full=true"),
            )
        } else { output }))
    }

    pub async fn factory_worker_activity(
        &self,
        req: FactoryRequest,
    ) -> Result<CallToolResult, McpError> {
        use crate::store::{open_agent_store, open_task_store};
        use cas_store::{EventStore, SqliteEventStore};
        use cas_types::{AgentRole, AgentStatus, TaskStatus};

        let event_store = SqliteEventStore::open(&self.inner.cas_root).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to open event store: {e}"),
            )
        })?;

        // Filter by worker name if specified, otherwise scope to this supervisor's workers.
        // `target` is accepted as a legacy alias for manual calls.
        let target_filter = req.worker_names.as_ref().or(req.target.as_ref());
        let requested_names = parse_worker_name_filter(target_filter);
        let owned = supervisor_owned_workers();
        let factory_session = current_factory_session();
        let agent_store = open_agent_store(&self.inner.cas_root).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to open agent store: {e}"),
            )
        })?;
        let all_agents = agent_store.list(None).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to list agents: {e}"),
            )
        })?;
        let mut dead_workers = Vec::new();
        let mut visible_workers = Vec::new();
        for agent in all_agents.into_iter().filter(|agent| {
            agent.role == AgentRole::Worker
                && matches!(agent.status, AgentStatus::Active | AgentStatus::Idle)
                && agent.visible_to_factory_session(factory_session.as_deref())
                && owned.as_ref().is_none_or(|set| set.contains(&agent.name))
        }) {
            if agent.pid.is_some() && !agent_process_is_alive(&agent) {
                dead_workers.push(agent);
            } else {
                visible_workers.push(agent);
            }
        }

        if !requested_names.is_empty() {
            visible_workers
                .retain(|a| {
                    requested_names
                        .iter()
                        .any(|target| worker_answers_to(a, target))
                });
            dead_workers
                .retain(|a| {
                    requested_names
                        .iter()
                        .any(|target| worker_answers_to(a, target))
                });
        }

        let visible_worker_ids: std::collections::HashSet<String> =
            visible_workers.iter().map(|a| a.id.clone()).collect();
        let visible_worker_names: std::collections::HashSet<String> =
            visible_workers.iter().map(|a| a.name.clone()).collect();
        let worker_names_by_id: std::collections::HashMap<String, String> = visible_workers
            .iter()
            .map(|agent| (agent.id.clone(), agent.name.clone()))
            .collect();

        // Use the same bounded event window as `worker_status`'s
        // `last_activity` signal. The activity feed is an operator-facing
        // corroborating view, so filtering it to a smaller, hook-only subset
        // would make an active worker disappear from this surface while the
        // status roster correctly reports fresh work.
        let activity_cutoff =
            chrono::Utc::now() - chrono::Duration::seconds(WORKER_ACTIVITY_WINDOW_SECS);
        let activity_events: Vec<cas_types::Event> = event_store
            .list_since(activity_cutoff, 200)
            .map_err(|e| {
                Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    format!("Failed to list events: {e}"),
                )
            })?
            .into_iter()
            .filter(is_worker_activity_event)
            .collect();

        // cas-9f6f: terminal task events are durable forensic data, not live
        // worker activity. Keep one compact count for supervisor awareness
        // instead of letting old closed-task rows crowd out active workers.
        let closed_task_ids: std::collections::HashSet<String> =
            open_task_store(&self.inner.cas_root)
                .ok()
                .and_then(|store| store.list(Some(TaskStatus::Closed)).ok())
                .unwrap_or_default()
                .into_iter()
                .map(|task| task.id)
                .collect();
        let mut terminal_event_count = 0usize;
        let mut live_worker_events = Vec::new();
        for event in &activity_events {
            let belongs_to_visible_worker = event
                .session_id
                .as_ref()
                .is_some_and(|id| visible_worker_ids.contains(id))
                || visible_worker_ids.contains(&event.entity_id)
                || visible_worker_names.contains(&event.entity_id);
            if !belongs_to_visible_worker {
                continue;
            }
            if closed_task_ids.contains(&event.entity_id) {
                terminal_event_count += 1;
            } else {
                live_worker_events.push(event);
            }
        }
        let worker_events: Vec<_> = live_worker_events.into_iter().take(20).collect();

        // cas-a568: `worker_activity` is the supervisor's corroborating view
        // for worker_status's STALLED verdict, so it must consume the same
        // corrected signal. In particular, Codex tool calls update the rollout
        // but usually do not emit a Cassy event. Resolve the same concrete path
        // as worker_status (including cas-fa69's Resolved-only Codex rule) and
        // add a transcript-backed row only when it is fresher than that
        // worker's event-store signal. This augments the event feed rather
        // than introducing a second activity detector.
        let transcript_activity: Vec<_> = visible_workers
            .iter()
            .filter_map(|agent| {
                let cli = worker_cli_from_agent(agent);
                let clone_path = agent.metadata.get("clone_path").map(String::as_str);
                let session_id = agent.cc_session_id.as_deref().unwrap_or(&agent.id);
                let transcript_path = worker_status_transcript_path_for_account(
                    clone_path,
                    session_id,
                    cli,
                    agent.metadata.get("worker_account_dir").map(String::as_str),
                )?;
                let event_activity = last_worker_activity_secs(&activity_events, &agent.id);
                let effective_activity = last_worker_activity_secs_with_transcript(
                    &activity_events,
                    &agent.id,
                    cli,
                    Some(&transcript_path),
                )?;
                if event_activity.is_some_and(|(event_age, _)| event_age <= effective_activity.0) {
                    return None;
                }
                let in_flight = transcript_has_in_flight_tool_call(&transcript_path, cli);
                Some((agent.name.clone(), effective_activity.0, in_flight))
            })
            .collect();

        // OpenCode has no transcript path. Read the plugin projection by CAS
        // session identity instead; event timestamps are the activity source,
        // and a live process is only rendered as an explicit fallback.
        let opencode_activity: Vec<_> = visible_workers
            .iter()
            .filter_map(|agent| {
                (worker_cli_from_agent(agent) == cas_mux::SupervisorCli::OpenCode).then_some(agent)
            })
            .filter_map(|agent| {
                let session_id = agent.cc_session_id.as_deref().unwrap_or(&agent.id);
                let observation = crate::tools::service::opencode_liveness::observe(
                    &self.inner.cas_root,
                    session_id,
                    chrono::Utc::now().timestamp_millis().max(0) as u64,
                    agent_process_is_alive(agent),
                )?;
                let label = crate::tools::service::opencode_liveness::verdict_label(
                    observation.verdict,
                );
                let age = crate::tools::service::opencode_liveness::last_activity_secs(
                    &observation,
                    chrono::Utc::now().timestamp_millis().max(0) as u64,
                )
                .map(|(age, _)| age)
                .or_else(|| {
                    (observation.verdict == cas_mux::OpenCodeLivenessVerdict::ProcessAliveFallback)
                        .then_some(0)
                })?;
                (age <= WORKER_ACTIVITY_WINDOW_SECS).then_some((
                    agent.name.clone(),
                    age,
                    crate::tools::service::opencode_liveness::active_tool(&observation),
                    label,
                ))
            })
            .collect();

        // GH #255 round 2: hooks do not reliably observe Codex file edits, so
        // the event/transcript view above must never make a dirty worker look
        // idle. Snapshot each visible worktree at query time as a floor under
        // those asynchronous signals. This deliberately reuses worker_status's
        // resolver and collector rather than inventing a third git path.
        let worktree_activity: Vec<_> = visible_workers
            .iter()
            .filter_map(|agent| {
                collect_worker_activity_worktree_snapshot(&self.inner.cas_root, agent)
            })
            .collect();

        if worker_activity_has_no_rows(
            worker_events.len(),
            transcript_activity.len(),
            worktree_activity.len(),
            terminal_event_count,
            dead_workers.len(),
        ) && opencode_activity.is_empty()
        {
            return Ok(Self::success(
                "No recent worker activity.\n\nworker_activity uses the same 10-minute event window as worker_status, plus resolved worker transcript/rollout freshness and a query-time dirty-worktree floor. Transcript activity is unavailable when a worker's transcript cannot be resolved.",
            ));
        }

        let mut output = String::from("Worker Activity\n===============\n\n");
        if terminal_event_count > 0 {
            output.push_str(&format!(
                "⚠ {terminal_event_count} terminal-task activity row{} suppressed; closed work is not live worker activity.\n",
                if terminal_event_count == 1 { "" } else { "s" }
            ));
        }
        for agent in dead_workers {
            output.push_str(&format!(
                "• {} - harness process gone (dead; process liveness check)\n",
                agent.name
            ));
        }
        for event in worker_events {
            let ago = format_relative_time(event.created_at);
            let worker_name = event
                .session_id
                .as_ref()
                .and_then(|id| worker_names_by_id.get(id))
                .or_else(|| worker_names_by_id.get(&event.entity_id))
                .map(String::as_str)
                .or_else(|| {
                    visible_worker_names
                        .contains(&event.entity_id)
                        .then_some(event.entity_id.as_str())
                })
                .unwrap_or("unknown worker");
            output.push_str(&format!(
                "• {} - {} ({})\n",
                worker_name, event.summary, ago
            ));
        }
        for (worker_name, age_secs, in_flight) in transcript_activity {
            let activity = if in_flight {
                "in-flight tool call"
            } else {
                "transcript/tool activity"
            };
            output.push_str(&format!(
                "• {worker_name} - {activity} ({age_secs}s ago; transcript-backed)\n"
            ));
        }
        for (worker_name, age_secs, in_flight, verdict) in opencode_activity {
            let activity = if in_flight {
                "OpenCode mapped session: in-flight tool call"
            } else {
                "OpenCode mapped session activity"
            };
            output.push_str(&format!(
                "• {worker_name} - {activity} ({age_secs}s ago; {verdict}; no transcript path)\n"
            ));
        }
        for snapshot in &worktree_activity {
            output.push_str(&format_worker_activity_worktree_snapshot(snapshot));
        }

        Ok(Self::success(output))
    }

    pub(in crate::tools::service) async fn coordination_peer_transcript(&self, req: CoordinationRequest) -> Result<CallToolResult, McpError> {
        use crate::cloud::peer_mailbox::transcript::Refused;
        let root = self.inner.cas_root.clone();
        let sender = self.inner.get_registered_agent_id_read_only()?;
        let (Some(peer), Some(pattern)) = (req.peer, req.message) else {
            return Err(Self::error(ErrorCode::INVALID_PARAMS,
                r#"peer_transcript requires peer and message (a search regex). Worker example:
{"action":"peer_transcript","peer":"supervisor","message":"/mcp"}"#));
        };
        let output = tokio::task::spawn_blocking(move || {
            crate::cloud::peer_mailbox::transcript::request(
                &root, &sender, &peer,
                req.session_id.as_deref().unwrap_or("current"),
                &pattern,
                req.limit.unwrap_or(2),
            )
        }).await.map_err(|e| Self::error(ErrorCode::INTERNAL_ERROR, e.to_string()))?
            .map_err(|e| match e {
                Refused::Forbidden(m) => Self::error(ErrorCode::INVALID_REQUEST, m),
                Refused::Invalid(m) => Self::error(ErrorCode::INVALID_PARAMS, m),
            })?;
        Ok(Self::success(output.into_text()))
    }

    /// `coordination action=peers` (cas-e477): the live supervisors of this
    /// repo on any machine, from the Cassy Cloud agent registry. Read-only;
    /// peers are never spawned, messaged or claimed for (cas-604d).
    pub(in crate::tools::service) async fn coordination_peers(
        &self,
        req: CoordinationRequest,
    ) -> Result<CallToolResult, McpError> {
        let include_session_ends = !req.json.unwrap_or(false);
        let cas_root = self.inner.cas_root.clone();
        // Read-only: never auto-register or revive the caller for a lookup.
        let self_id = self.inner.get_registered_agent_id_read_only().ok();
        let text = tokio::task::spawn_blocking(move || {
            // cas-2a5a: every supervisor of the caller's own account.
            if req
                .scope
                .as_deref()
                .map(str::trim)
                .is_some_and(|scope| scope.eq_ignore_ascii_case("all"))
            {
                return crate::cloud::peers::user_peers_report(
                    &cas_root,
                    self_id.as_deref(),
                    req.json.unwrap_or(false),
                    req.detail.unwrap_or(false),
                );
            }
            if !req.detail.unwrap_or(false) && req.peer.is_none() && !req.json.unwrap_or(false) {
                return Ok(crate::cloud::peers::peers_section(
                    &cas_root,
                    self_id.as_deref(),
                ));
            }
            let mut report = crate::cloud::peers_detail::discover_peer_report(
                &cas_root,
                self_id.as_deref(),
                req.detail.unwrap_or(false),
                req.peer.as_deref(),
            )?;
            report.activation = crate::cloud::activation::observe(&cas_root, self_id.as_deref());
            if req.json.unwrap_or(false) {
                serde_json::to_string_pretty(&report)
                    .map_err(|error| crate::error::CasError::Other(error.to_string()))
            } else {
                Ok(crate::cloud::peers_detail::render_peer_report(
                    &report,
                    80,
                    crate::cloud::peers_detail::ascii_terminal(),
                ))
            }
        })
        .await
        .map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Peer lookup failed: {e}"),
            )
        })?
        .map_err(|error| Self::error(ErrorCode::INVALID_REQUEST, error.to_string()))?;
        let text = if include_session_ends {
            format!("{text}{}", crate::supervisor_continuity::status_section(&self.inner.cas_root))
        } else { text };
        Ok(Self::success(text))
    }

    pub(in crate::tools::service) async fn factory_my_context(
        &self,
        _req: FactoryRequest,
    ) -> Result<CallToolResult, McpError> {
        use crate::store::{open_agent_store, open_task_store};
        use cas_types::AgentRole;

        // Get current agent's info
        let agent_id = self.inner.get_agent_id().map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to get agent ID: {e}"),
            )
        })?;

        let agent_store = open_agent_store(&self.inner.cas_root).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to open agent store: {e}"),
            )
        })?;

        let agent = agent_store.get(&agent_id).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to get agent: {e}"),
            )
        })?;

        let mut output = String::from("My Factory Context\n==================\n\n");

        // Agent info
        let role_str = match agent.role {
            AgentRole::Worker => "Worker",
            AgentRole::Supervisor => "Supervisor",
            AgentRole::Director => "Director",
            AgentRole::Standard => "Standard Agent",
        };
        output.push_str(&format!("**Name**: {}\n", agent.name));
        output.push_str(&format!("**Role**: {role_str}\n"));
        output.push_str(&format!("**ID**: {}\n\n", agent.id));

        // Worktree binding (cas-30c6).
        //
        // The branch must be resolved AT the directory this session is bound to
        // — previously it came from wherever the MCP server process happened to
        // be running, so my_context and the PreToolUse commit guard could report
        // different repositories. Both now classify the same canonical binding
        // through `factory_isolation`, and a worker bound to a sibling's
        // worktree or to the shared checkout is told so explicitly instead of
        // being shown a branch line that looks fine.
        let bound_path = std::env::var("CAS_CLONE_PATH")
            .ok()
            .map(std::path::PathBuf::from)
            .or_else(|| std::env::current_dir().ok());
        output.push_str(&crate::factory_isolation::render_worker_binding_at(
            &agent.name,
            agent.role == AgentRole::Worker,
            bound_path.as_deref(),
        ));

        // Current task(s)
        let leases = agent_store.list_agent_leases(&agent_id).unwrap_or_default();
        if leases.is_empty() {
            output.push_str("\n**Current Task**: None (idle)\n");
        } else {
            output.push_str("\n**Claimed Tasks**:\n");
            if let Ok(task_store) = open_task_store(&self.inner.cas_root) {
                for lease in &leases {
                    if let Ok(task) = task_store.get(&lease.task_id) {
                        output.push_str(&format!("  - {} {}\n", task.id, task.title));
                    } else {
                        output.push_str(&format!("  - {}\n", lease.task_id));
                    }
                }
            } else {
                for lease in &leases {
                    output.push_str(&format!("  - {}\n", lease.task_id));
                }
            }
        }

        Ok(Self::success(output))
    }
}
