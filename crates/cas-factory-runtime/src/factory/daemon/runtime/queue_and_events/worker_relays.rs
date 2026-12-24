use crate::factory::daemon::mcp_hooks::mcp;
use cas_observe::transcripts::UsageLimitEvidence;
use super::{
    NORMAL_DELIVERY_MAX_NUDGES,
    NormalDeliveryTurnEvidence,
    RecipientActivity,
    SUPERVISOR_RESTART_REQUESTS,
    append_spawn_audit,
    message_attention,
};
use super::delivery_probes::{
    NORMAL_DELIVERY_BUSY_RECHECK,
    normal_delivery_probe_targets_worker,
};
use super::delivery_wakes::LIFECYCLE_RENUDGE_INTERVAL;
use super::super::delivery_probe_jobs::NormalFlag;
use super::spawn_verification::enqueue_spawn_outcome_notice;
use crate::factory::daemon::FactoryDaemon;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// The coordination log line for a usage-limited worker whose relay is
/// recorded.
fn log_usage_limited_relay(worker: &str) {
    tracing::warn!(
        target: "cas::coordination",
        stage = "worker_usage_limited",
        worker = %worker,
        "terminal harness availability record relayed to supervisor"
    );
}

/// Whether a worker whose harness failed authentication is routed through the
/// Home Gateway rather than local machine OAuth logins.
///
/// Precedence:
/// 1. Worker's recorded `worker_transport` (`gateway` / `direct`).
/// 2. Session route pin env (`CAS_FACTORY_GATEWAY` = `gateway` / `direct`).
/// 3. Project `<cas_dir>/config.toml` `[factory.gateway] enabled`, falling back
///    to user `~/.cas/config.toml` `[factory.gateway] enabled` when unset.
fn worker_gateway_enabled(cas_dir: &std::path::Path, agent: &cas_types::Agent) -> bool {
    if let Some(transport) = agent.metadata.get("worker_transport").map(|v| v.trim()) {
        if transport == "gateway" {
            return true;
        }
        if transport == "direct" {
            return false;
        }
    }
    if let Ok(pin) = std::env::var(cas_mux::gateway::ROUTE_ENV) {
        match pin.trim() {
            "gateway" => return true,
            "direct" => return false,
            _ => {}
        }
    }
    fn read_enabled(path: &std::path::Path) -> Option<bool> {
        #[derive(serde::Deserialize, Default)]
        #[serde(default)]
        struct Gateway {
            enabled: Option<bool>,
        }
        #[derive(serde::Deserialize, Default)]
        #[serde(default)]
        struct Factory {
            gateway: Gateway,
        }
        #[derive(serde::Deserialize, Default)]
        #[serde(default)]
        struct Doc {
            factory: Factory,
        }
        let raw = std::fs::read_to_string(path).ok()?;
        toml::from_str::<Doc>(&raw).ok()?.factory.gateway.enabled
    }
    match read_enabled(&cas_dir.join("config.toml")) {
        Some(enabled) => enabled,
        None => dirs::home_dir()
            .and_then(|home| read_enabled(&home.join(".cas/config.toml")))
            .unwrap_or(false),
    }
}

impl FactoryDaemon {
    /// Check channel and account availability independently of worker activity.
    pub(in super::super) fn relay_worker_availability(&mut self) {
        const USAGE_LIMIT_SCAN_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);
        use super::super::relay_jobs::{Relay, RelayOutput};
        // cas-4491f: the agent store and transcript reads run as a
        // `RelayRead` job; the decision and its dedupe stay here.
        self.drain_relay_jobs();
        let now = std::time::Instant::now();
        if self.relay_jobs.reading(Relay::UsageLimit)
            || self
                .last_usage_limit_scan
                .is_some_and(|last| now.saturating_duration_since(last) < USAGE_LIMIT_SCAN_INTERVAL)
        {
            return;
        }
        let cas_dir = self.app.cas_dir().to_path_buf();
        let session = self.session_name.clone();
        let workers: std::collections::HashSet<String> =
            self.app.worker_names().iter().cloned().collect();
        let launches: Vec<_> = workers.iter().filter_map(|name| {
            let pane = self.app.mux.get(name)?;
            if pane.has_exited() {
                return None;
            }
            Some((name.clone(), pane.harness_session_id()?, pane.process_group_id()?))
        }).collect();
        // Review L3: a scan the runtime refused is retried on the next pass.
        let submitted = self.relay_jobs.submit_read(&mut self.queue_jobs, Relay::UsageLimit, move || {
            let active = crate::store::open_agent_store(&cas_dir)
                .and_then(|agents| Ok(agents.list(None)?))
                .unwrap_or_default();
            RelayOutput::WorkerAvailabilityRead {
                usage_limits: active
                    .iter()
                    .filter(|agent| {
                        agent.role == cas_types::AgentRole::Worker
                            && matches!(agent.status, cas_types::AgentStatus::Active | cas_types::AgentStatus::Idle)
                            && agent.factory_session.as_deref() == Some(session.as_str())
                            && workers.contains(&agent.name)
                    })
                    .map(|agent| {
                        (
                            agent.id.clone(),
                            agent.name.clone(),
                            cas_observe::transcripts::worker_usage_limit_evidence(
                                &cas_dir, agent,
                            ),
                        )
                    })
                    .collect(),
                disconnected: launches.into_iter().filter_map(|(worker, launch, pane_pid)| {
                    if !cas_runtime::process_liveness::pid_alive(pane_pid) {
                        return None;
                    }
                    let (pid, starttime) = crate::factory_tools_ready::disconnected_front(
                        &cas_dir, &session, &worker, &launch,
                    )?;
                    Some((worker, launch, pid, starttime))
                }).collect(),
            }
        });
        if submitted {
            self.last_usage_limit_scan = Some(now);
        }
        self.drain_relay_jobs();
    }

    fn relay_disconnected_worker_mcp(
        &mut self, basis: u64, disconnected: Vec<(String, String, u32, Option<u64>)>,
    ) {
        use super::super::relay_jobs::RelayOutput;
        for (worker, launch, front_pid, starttime) in disconnected {
            if !self.app.mux.get(&worker).is_some_and(|pane| {
                !pane.has_exited() && pane.harness_session_id().as_deref() == Some(launch.as_str())
            }) {
                continue;
            }
            let key = format!("mcp-disconnect:{worker}");
            let occurrence = format!("mcp-disconnect:{launch}:{front_pid}:{}", starttime.unwrap_or(0));
            if self.reported_unavailable_workers.get(&key) == Some(&occurrence) {
                continue;
            }
            let root = self.app.cas_dir().to_path_buf();
            let notice_key = key.clone();
            self.relay_jobs.submit_write(&mut self.queue_jobs, &key, Some(basis), move || {
                let persisted = matches!(
                    super::super::lifecycle::enqueue_worker_mcp_disconnect_relay(&root, &worker, front_pid, &occurrence),
                    super::super::lifecycle::WorkerAttentionRelayOutcome::Persisted { .. },
                );
                RelayOutput::McpDisconnectWritten { key: notice_key, occurrence, persisted }
            });
        }
    }

    /// Decide on a usage-limit read: the dedupe state lives here, the relay
    /// write runs on the store worker (cas-4491f).
    // gate[W-24 watchdog]: Worker usage-limit scan (worker_unavailable)
    pub fn decide_usage_limited_workers(
        &mut self,
        basis: u64,
        observed: Vec<(
            String,
            String,
            UsageLimitEvidence,
        )>,
    ) {
        for (agent_id, worker, evidence) in observed {
            match evidence {
                UsageLimitEvidence::Recovered => {
                    // Only affirmative newer terminal completion closes an
                    // episode. A failed rollout read must not reset dedupe.
                    self.reported_unavailable_workers.remove(&agent_id);
                }
                // Review L2: as before, an unreadable rollout keeps the
                // episode and repeats its log line; a known episode is silent.
                UsageLimitEvidence::Unavailable => {
                    if self.reported_unavailable_workers.contains_key(&agent_id) {
                        log_usage_limited_relay(&worker);
                    }
                }
                UsageLimitEvidence::Limited { first_evidence } => {
                    let occurrence = cas_observe::usage_limits::episode_key(&self.session_name, &worker, &first_evidence);
                    if self.reported_unavailable_workers.get(&agent_id) == Some(&occurrence) {
                        continue;
                    }
                    let cas_dir = self.app.cas_dir().to_path_buf();
                    let key = format!("usage-limit:{agent_id}");
                    self.relay_jobs.submit_write(&mut self.queue_jobs, &key, Some(basis), move || {
                        let detail = match cas_observe::usage_limits::record_usage_limit(&cas_dir, &agent_id, &occurrence) {
                            Ok(detail) => detail,
                            Err(error) => {
                                tracing::warn!(%error, worker, "usage-limit report failed; notifying supervisor");
                                format!("Worker {worker} hit its usage limit; reset time unavailable: {error:#}. Waiting; no restart queued.")
                            }
                        };
                        // The same durable occurrence key dedupes failures too,
                        // including a daemon restart after the fallback notice.
                        let persisted = matches!(super::super::lifecycle::enqueue_usage_limit_relay(
                            &cas_dir, &worker, &occurrence, &detail),
                            super::super::lifecycle::WorkerAttentionRelayOutcome::Persisted { .. });
                        super::super::relay_jobs::RelayOutput::UsageLimitWritten {
                            agent_id,
                            worker,
                            occurrence,
                            persisted,
                        }
                    });
                }
            }
        }
    }

    /// Apply finished relay jobs. A decision can start a write, which an
    /// inline runtime finishes at once, so this repeats until nothing new
    /// reports (bounded).
    pub fn drain_relay_jobs(&mut self) {
        use super::super::relay_jobs::RelayOutput;
        for _ in 0..8 {
            self.advance_pointer_jobs();
            let finished = self.relay_jobs.take(&mut self.queue_jobs);
            if finished.is_empty() {
                return;
            }
            for super::super::relay_jobs::RelayDone {
                generation: basis,
                output,
            } in finished
            {
                match output {
                    RelayOutput::WorkerAvailabilityRead { usage_limits, disconnected } => {
                        self.decide_usage_limited_workers(basis, usage_limits);
                        self.relay_disconnected_worker_mcp(basis, disconnected);
                    }
                    RelayOutput::McpDisconnectWritten { key, occurrence, persisted } => {
                        if persisted {
                            self.reported_unavailable_workers.insert(key, occurrence);
                        }
                    }
                    RelayOutput::UsageLimitWritten {
                        agent_id,
                        worker,
                        occurrence,
                        persisted,
                    } => {
                        if persisted {
                            self.reported_unavailable_workers.insert(agent_id, occurrence);
                            log_usage_limited_relay(&worker);
                        }
                    }
                    RelayOutput::AuthRead(observed) => self.decide_auth_failed_workers(basis, observed),
                    RelayOutput::AuthWritten {
                        agent_id,
                        worker,
                        occurrence,
                        cli,
                        result,
                    } => match result {
                        Ok(()) => {
                            self.reported_auth_failed_workers.insert(agent_id, occurrence);
                            tracing::error!(
                                target: "cas::coordination",
                                stage = "worker_auth_failed",
                                worker = %worker,
                                harness = %cli,
                                "harness refused the worker's turn on its account — spawn reported failed and task released"
                            );
                        }
                        Err(error) => {
                            // Leaving the dedupe key unset retries the relay on the
                            // next scan rather than losing the report entirely.
                            tracing::warn!(
                                worker = %worker,
                                %error,
                                "cas-8a55: failed to relay a harness account failure to the supervisor"
                            );
                        }
                    },
                    RelayOutput::PermissionRead(candidates) => {
                        self.decide_worker_permission_requests(basis, candidates)
                    }
                    RelayOutput::PermissionAnswered { request, result } => match result {
                        Ok(()) => tracing::info!(
                            target: "cas::coordination",
                            stage = "permission_request_auto_approved",
                            worker = %request.worker,
                            request_id = %request.request_id,
                            tool = %request.tool_name,
                            age_secs = request.age_secs,
                            "answered a teammate permission request with CAS's recorded allow"
                        ),
                        Err(error) => tracing::warn!(
                            worker = %request.worker,
                            request_id = %request.request_id,
                            %error,
                            "cas-4143: could not answer a pre-approved permission request"
                        ),
                    },
                    RelayOutput::PermissionRelayed { request, persisted } => {
                        if persisted {
                            self.reported_permission_requests
                                .insert(request.request_id.clone());
                            tracing::warn!(
                                target: "cas::coordination",
                                stage = "worker_approval_pending",
                                worker = %request.worker,
                                request_id = %request.request_id,
                                age_secs = request.age_secs,
                                "teammate permission request relayed to the supervisor"
                            );
                        }
                    }
                    RelayOutput::DeathsRelayed { group, done } => {
                        self.settle_correlated_deaths_relay(group, done);
                    }
                    RelayOutput::DeathSweepRead {
                        folded,
                        deaths,
                        given_up,
                    } => self.decide_recorded_worker_deaths(basis, folded, deaths, given_up),
                    RelayOutput::WorkerDeathRecorded {
                        worker,
                        at,
                        death,
                        record_key,
                    } => self.death_record_settled(&worker, at, death, &record_key),
                    RelayOutput::WorkerCrashCleaned { cleanup_key, outcome } => {
                        self.crash_cleaned(cleanup_key, outcome)
                    }
                    RelayOutput::Written => {}
                    RelayOutput::DeathSweepWritten => {}
                    RelayOutput::NormalProbeRead(results) => {
                        for result in results {
                            if self.normal_delivery_probes.get(&result.row_id) == Some(&result.probe)
                                && result.live.load(Ordering::Acquire) {
                                self.queue_jobs.normal_probe_jobs.ready.insert(result.row_id, result);
                            }
                        }
                    }
                    RelayOutput::NormalFlagWritten { row_id, probe, flag } => {
                        let Some(current) = self.normal_delivery_probes.get_mut(&row_id)
                            .filter(|current| **current == probe) else { continue };
                        match flag {
                            NormalFlag::Retry => current.next_check_at = Some(Instant::now() + NORMAL_DELIVERY_BUSY_RECHECK),
                            // cas-30db: the restart can defer to a busy pane or a held draft.
                            // The next check revalidates the row and its turn before asking again.
                            NormalFlag::RestartRequested
                                if current.nudges + 1 < NORMAL_DELIVERY_MAX_NUDGES + SUPERVISOR_RESTART_REQUESTS =>
                            {
                                current.nudges += 1;
                                current.next_check_at = Some(Instant::now() + LIFECYCLE_RENUDGE_INTERVAL);
                            }
                            NormalFlag::Done | NormalFlag::RestartRequested => {
                                self.normal_delivery_probes.remove(&row_id);
                                self.queue_jobs.normal_probe_jobs.forget_row(row_id);
                            }
                        }
                    }
                    RelayOutput::IdleUnreadRead { candidates, generation } => {
                        if generation == self.queue_jobs.poison_jobs.generation {
                            let context = message_attention::AttentionInputs::from_daemon(self);
                            self.decide_idle_unread_probe(context, candidates);
                        }
                    }
                    RelayOutput::IdleValidated { context, generation, candidate, live } => {
                        if generation == self.queue_jobs.poison_jobs.generation
                            && context == message_attention::AttentionInputs::from_daemon(self)
                            && live.load(Ordering::Acquire) {
                            if let Some(candidate) = candidate {
                                let row_id = candidate.row.id;
                                let supervisor = self.app.supervisor_name().to_string();
                                self.relay_jobs.submit_write(&mut self.queue_jobs, &format!("idle-unacked:{row_id}"), Some(basis), move || {
                                    let persisted = super::super::delivery_probe_jobs::write_idle_unread(&context, &supervisor, candidate, &live);
                                    RelayOutput::IdleWritten { row_id, persisted }
                                });
                            }
                        }
                    }
                    RelayOutput::IdleWritten { row_id, persisted } => {
                        if persisted { self.queue_jobs.poison_jobs.idle_relayed.insert(row_id); }
                    }
                    RelayOutput::NormalFlagValidated { fresh, evidence } => {
                        let row_id = fresh.row_id;
                        if self.normal_delivery_probes.get(&row_id) != Some(&fresh.probe)
                            || !fresh.live.load(Ordering::Acquire) { continue; }
                        if fresh.activity == RecipientActivity::Found || fresh.evidence == NormalDeliveryTurnEvidence::TurnStarted {
                            self.normal_delivery_probes.remove(&row_id);
                            self.queue_jobs.normal_probe_jobs.forget_row(row_id);
                        } else if fresh.activity == RecipientActivity::Unknown || fresh.evidence == NormalDeliveryTurnEvidence::RecipientBusy {
                            self.normal_delivery_probes.get_mut(&row_id).unwrap().next_check_at = Some(Instant::now() + NORMAL_DELIVERY_BUSY_RECHECK);
                        } else {
                            let cas_dir = self.app.cas_dir().to_path_buf();
                            let session = self.session_name.clone();
                            let supervisor = !normal_delivery_probe_targets_worker(
                                &fresh.probe.pane, &fresh.probe.target, self.app.supervisor_name(),
                            );
                            self.relay_jobs.submit_write(&mut self.queue_jobs, &format!("normal-flag:{row_id}"), Some(basis), move || {
                                let flag = super::super::delivery_probe_jobs::write_normal_flag(&cas_dir, &session, row_id, &fresh.probe, evidence, supervisor, &fresh.live);
                                RelayOutput::NormalFlagWritten { row_id, probe: fresh.probe, flag }
                            });
                        }
                    }
                    RelayOutput::PointerRead { generation, rows } => self.decide_pointer_read(generation, rows),
                    RelayOutput::PointerClaimed { key, claimed } => match claimed {
                        Ok(true) => {
                            if let Some(pending) = self.queue_jobs.poison_jobs.pointers.get_mut(&key) {
                                pending.phase = super::super::poison_sweep_jobs::PointerPhase::File;
                                pending.retry_at = Instant::now();
                            }
                        }
                        Ok(false) => { self.queue_jobs.poison_jobs.pointers.remove(&key); }
                        Err(error) => {
                            tracing::warn!(%error, %key, "could not claim Teams fallback; retrying");
                            if let Some(pending) = self.queue_jobs.poison_jobs.pointers.get_mut(&key) {
                                pending.retry_at = Instant::now() + Duration::from_secs(1);
                            }
                        }
                    },
                    RelayOutput::PointerFiled { key, delivered } => {
                        if delivered { self.queue_jobs.poison_jobs.pointers.remove(&key); }
                        else if let Some(pending) = self.queue_jobs.poison_jobs.pointers.get_mut(&key) {
                            pending.phase = super::super::poison_sweep_jobs::PointerPhase::Release;
                            pending.retry_at = Instant::now();
                        }
                    }
                    RelayOutput::PointerReleased { key, released } => {
                        if released { self.queue_jobs.poison_jobs.pointers.remove(&key); }
                        else if let Some(pending) = self.queue_jobs.poison_jobs.pointers.get_mut(&key) {
                            pending.retry_at = Instant::now() + Duration::from_secs(1);
                        }
                    }
                    RelayOutput::BouncesRead { context, generation, rows } => self.decide_bounces(context, generation, rows),
                    RelayOutput::ProbeWritten => {}
                    RelayOutput::ProgressObserved { at, observation: Some(observation) } => {
                        let (cas_dir, session) = (self.app.cas_dir().to_path_buf(), self.session_name.clone());
                        self.relay_jobs.submit_write(&mut self.queue_jobs, "progress-watchdog", Some(basis), move || {
                            super::super::progress_watchdog::apply(&cas_dir, &session, at, *observation);
                            RelayOutput::ProbeWritten
                        });
                    }
                    RelayOutput::ProgressObserved { observation: None, .. } => {}
                    RelayOutput::EscalationRead {
                        notice_ids,
                        notice_states,
                        candidates,
                    } => self.decide_undelivered_supervisor_relays(basis, notice_ids, notice_states, candidates),
                    RelayOutput::EscalationWritten(alerts) => {
                        for alert in alerts {
                            self.app
                                .notifier()
                                .notify("Supervisor missed an update", &alert.summary);
                            tracing::error!(
                                target: "cas::coordination",
                                stage = "relay_escalated_to_operator",
                                message_id = alert.relay_id,
                                alert_id = alert.alert_id,
                                "GH #894: a supervisor relay went undelivered past the escalation window; operator alerted"
                            );
                        }
                    }
                    RelayOutput::WorkerTaskQueuesReconciled(result) => {
                        if let Err(error) = result {
                            tracing::warn!(%error, "worker queue reconciliation failed; retrying next pass");
                        }
                    }
                    RelayOutput::ExternalWorkReconciled(Ok(count)) if count > 0 => {
                        tracing::debug!(count, "reconciled due external-work journal operation(s)");
                    }
                    RelayOutput::ExternalWorkReconciled(Ok(_)) => {}
                    RelayOutput::ExternalWorkReconciled(Err(error)) => {
                        tracing::warn!(%error, "external-work reconciliation job failed; retrying on a later daemon pass");
                    }
                }
            }
        }
    }

    /// cas-4143: Claude Code re-checks a PreToolUse `allow` against its own
    /// safety rules and, for shapes such as a heredoc, parks the call as a
    /// teammate permission request in `team-lead.json`, a mailbox nobody
    /// reads. Answer a request CAS already allowed for that exact call with
    /// the approval the worker is waiting for. Surface anything else still
    /// pending after [`crate::factory_permission_relay::APPROVAL_WAKE_AFTER_SECS`]
    /// as one supervisor wake per request. The in-flight tool call that hides
    /// this wait from the stall detectors does not suppress it here.
    pub(in super::super) fn relay_worker_permission_requests(&mut self) {
        use crate::factory_permission_relay as relay;
        use super::super::relay_jobs::{PermissionCandidate, Relay, RelayOutput};
        const SCAN_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);
        // cas-4491f: the agent store, Teams mailbox and allow-record reads run
        // as a `RelayRead` job; answers and relays are written on the store
        // worker.
        self.drain_relay_jobs();
        let now = std::time::Instant::now();
        if self.relay_jobs.reading(Relay::Permission)
            || self
                .last_permission_request_scan
                .is_some_and(|last| now.saturating_duration_since(last) < SCAN_INTERVAL)
        {
            return;
        }
        let first_scan = self.last_permission_request_scan.is_none();
        let cas_dir = self.app.cas_dir().to_path_buf();
        let session = self.session_name.clone();
        let mut members: std::collections::HashSet<String> =
            self.app.worker_names().iter().cloned().collect();
        members.insert("supervisor".to_string());

        let submitted = self.relay_jobs.submit_read(&mut self.queue_jobs, Relay::Permission, move || {
            if first_scan {
                relay::prune_hook_allows(&cas_dir);
            }
            // The daemon's own Claude tree, plus each worker's account tree: a
            // worker spawned with `config_dir` writes its request there.
            let mut roots: Vec<std::path::PathBuf> = Vec::new();
            if let Some(root) = super::super::teams::teams_root_dir().parent() {
                roots.push(root.to_path_buf());
            }
            if let Ok(agents) = crate::store::open_agent_store(&cas_dir)
                && let Ok(active) = agents.list(Some(cas_types::AgentStatus::Active))
            {
                for agent in active
                    .iter()
                    .filter(|agent| agent.factory_session.as_deref() == Some(session.as_str()))
                {
                    if let Some(dir) = agent
                        .metadata
                        .get("worker_account_dir")
                        .map(|dir| dir.trim())
                        .filter(|dir| !dir.is_empty())
                    {
                        let dir = match dir.strip_prefix("~/") {
                            Some(suffix) => dirs::home_dir()
                                .map(|home| home.join(suffix))
                                .unwrap_or_else(|| std::path::PathBuf::from(dir)),
                            None => std::path::PathBuf::from(dir),
                        };
                        if !roots.contains(&dir) {
                            roots.push(dir);
                        }
                    }
                }
            }
            let mut candidates = Vec::new();
            for root in roots {
                for request in relay::pending_requests(&root, &session) {
                    if !members.contains(&request.worker) {
                        continue;
                    }
                    let pre_approved = request.tool_use_id.as_deref().is_some_and(|tool_use_id| {
                        relay::hook_allowed(&cas_dir, tool_use_id, &request.tool_name)
                    });
                    candidates.push(PermissionCandidate {
                        root: root.clone(),
                        request,
                        pre_approved,
                    });
                }
            }
            RelayOutput::PermissionRead(candidates)
        });
        // Review L3: a refused scan (and its first-scan prune) is retried on
        // the next pass.
        if submitted {
            self.last_permission_request_scan = Some(now);
        }
        self.drain_relay_jobs();
    }

    /// Decide on a permission-request read (cas-4491f): answer a request CAS
    /// already allowed, and relay one still pending past the wake window,
    /// once per request.
    // gate[W-26 watchdog]: Worker permission approval pending
    fn decide_worker_permission_requests(
        &mut self,
        basis: u64,
        candidates: Vec<super::super::relay_jobs::PermissionCandidate>,
    ) {
        use crate::factory_permission_relay as relay;
        use super::super::relay_jobs::RelayOutput;
        let workers: std::collections::HashSet<String> =
            self.app.worker_names().iter().cloned().collect();
        for candidate in candidates {
            let super::super::relay_jobs::PermissionCandidate {
                root,
                request,
                pre_approved,
            } = candidate;
            if pre_approved {
                let session = self.session_name.clone();
                let key = format!("permission-answer:{}", request.request_id);
                self.relay_jobs.submit_write(&mut self.queue_jobs, &key, Some(basis), move || {
                    let result = relay::answer_request(&root, &session, &request, true, "")
                        .map_err(|error| error.to_string());
                    RelayOutput::PermissionAnswered { request, result }
                });
                continue;
            }
            // The supervisor's own parked request cannot wake itself;
            // only workers go through the attention lane.
            if request.age_secs < relay::APPROVAL_WAKE_AFTER_SECS
                || !workers.contains(&request.worker)
                || self.reported_permission_requests.contains(&request.request_id)
            {
                continue;
            }
            let cas_dir = self.app.cas_dir().to_path_buf();
            let key = format!("permission-relay:{}", request.request_id);
            self.relay_jobs.submit_write(&mut self.queue_jobs, &key, Some(basis), move || {
                let persisted = matches!(
                    super::super::lifecycle::enqueue_worker_approval_pending_relay(&cas_dir, &request),
                    super::super::lifecycle::WorkerAttentionRelayOutcome::Persisted { .. }
                );
                RelayOutput::PermissionRelayed { request, persisted }
            });
        }
    }

    /// Report a worker whose harness refused a turn because of its account,
    /// and give its task back (cas-8a55).
    ///
    /// This failure is worse than a crash because it looks like health: the
    /// harness process stays up and keeps heartbeating, the MCP child stays
    /// registered, and the only evidence is one line in a transcript. In the
    /// incident this exists for, four Codex workers each died on their first
    /// turn with a revoked refresh token and were still listed as live and
    /// "assigned but unstarted" 34 minutes later, with their tasks held.
    ///
    /// One relay per episode, the spawn recorded as failed rather than
    /// registered, and the pre-assigned task released so another worker — or
    /// the same one after `codex login` — can pick it up.
    pub(in super::super) fn relay_auth_failed_workers(&mut self) {
        const AUTH_FAILURE_SCAN_INTERVAL: std::time::Duration = std::time::Duration::from_secs(15);
        use super::super::relay_jobs::{Relay, RelayOutput};
        // cas-4491f: the agent store and transcript reads run as a
        // `RelayRead` job; the decision and its dedupe stay here, and the
        // release, audit and notice are written on the store worker.
        self.drain_relay_jobs();
        let now = std::time::Instant::now();
        if self.relay_jobs.reading(Relay::AuthFailure)
            || self
                .last_auth_failure_scan
                .is_some_and(|last| now.saturating_duration_since(last) < AUTH_FAILURE_SCAN_INTERVAL)
        {
            return;
        }
        let cas_dir = self.app.cas_dir().to_path_buf();
        let session = self.session_name.clone();
        let workers: std::collections::HashSet<String> =
            self.app.worker_names().iter().cloned().collect();
        let submitted = self.relay_jobs.submit_read(&mut self.queue_jobs, Relay::AuthFailure, move || {
            let active = crate::store::open_agent_store(&cas_dir)
                .and_then(|agents| Ok(agents.list(Some(cas_types::AgentStatus::Active))?))
                .unwrap_or_default();
            RelayOutput::AuthRead(
                active
                    .into_iter()
                    .filter(|agent| {
                        agent.role == cas_types::AgentRole::Worker
                            && agent.factory_session.as_deref() == Some(session.as_str())
                            && workers.contains(&agent.name)
                    })
                    .map(|agent| {
                        let evidence =
                            cas_observe::usage_limits::worker_auth_failure_evidence(
                                &cas_dir, &agent,
                            );
                        (agent, evidence)
                    })
                    .collect(),
            )
        });
        // Review L3: a scan the runtime refused is retried on the next pass.
        if submitted {
            self.last_auth_failure_scan = Some(now);
        }
        self.drain_relay_jobs();
    }

    /// Decide on an account-failure read (cas-4491f): one relay per episode.
    // gate[W-25 watchdog]: Harness auth-failure scan (harness_auth)
    pub(super) fn decide_auth_failed_workers(
        &mut self,
        basis: u64,
        observed: Vec<(cas_types::Agent, crate::factory_auth_health::AuthFailureEvidence)>,
    ) {
        use crate::factory_auth_health::AuthFailureEvidence;
        for (agent, evidence) in observed {
            let (message, occurrence) = match evidence {
                // Only affirmative later evidence closes an episode; an
                // unreadable transcript must never reset the dedupe key.
                AuthFailureEvidence::Healthy => {
                    self.reported_auth_failed_workers.remove(&agent.id);
                    continue;
                }
                AuthFailureEvidence::Unavailable => continue,
                AuthFailureEvidence::Failed {
                    message,
                    occurrence,
                } => (message, occurrence),
            };
            let occurrence = format!("{}:{occurrence}", agent.id);
            if self.reported_auth_failed_workers.get(&agent.id) == Some(&occurrence) {
                continue;
            }
            let cas_dir = self.app.cas_dir().to_path_buf();
            let session = self.session_name.clone();
            let supervisor = self.app.supervisor_name().to_string();
            let key = format!("auth-failure:{}", agent.id);
            self.relay_jobs.submit_write(&mut self.queue_jobs, &key, Some(basis), move || {
                let cli = cas_factory_ops::worker_cli::worker_cli_from_agent(&agent);
                let account_dir =
                    cas_observe::transcripts::worker_account_dir(&agent);
                let gateway_enabled = worker_gateway_enabled(&cas_dir, &agent);
                let detail = crate::factory_auth_health::auth_failure_detail(
                    &agent.name,
                    cli,
                    account_dir.as_deref(),
                    &message,
                    gateway_enabled,
                );

                // The task comes back first: a held task is the part of this
                // failure that blocks the epic, and it must not depend on a
                // relay write succeeding.
                let settled = crate::factory::app::render_and_ops::epic_workers::settle_worker_task_bindings_detailed(
                    &cas_dir,
                    &agent.name,
                    std::slice::from_ref(&agent.id),
                );
                let mut detail = match settled.released {
                    0 => detail,
                    1 => format!("{detail} Its assigned task was released back to open."),
                    count => format!("{detail} Its {count} assigned tasks were released back to open."),
                };
                if !settled.preserved_deliveries.is_empty() {
                    detail.push_str(&format!(
                        " Pending deliveries preserved (not released to open): {} — review/merge or run `task action=request_changes`.",
                        settled.preserved_deliveries.join(", "),
                    ));
                }

                crate::telemetry::track(
                    "factory_worker_spawn_result",
                    vec![("success", "false"), ("reason", "harness_unauthorized")],
                );
                append_spawn_audit(
                    &cas_dir,
                    &session,
                    None,
                    Some(&agent.name),
                    "harness_auth",
                    "failed",
                    &detail,
                );
                let result = enqueue_spawn_outcome_notice(
                    &cas_dir,
                    &supervisor,
                    &session,
                    None,
                    &agent.name,
                    None,
                    "harness_auth",
                    false,
                    &detail,
                )
                .map(|_| ())
                .map_err(|error| error.to_string());
                super::super::relay_jobs::RelayOutput::AuthWritten {
                    agent_id: agent.id.clone(),
                    worker: agent.name.clone(),
                    occurrence,
                    cli: format!("{cli:?}"),
                    result,
                }
            });
        }
    }

    /// cas-ddae (GH #1500): open work with no progress wakes the
    /// supervisor, then the operator. cas-e37f: its task scans and git calls
    /// run on the External lane; only `apply`'s writes take the store writer.
    pub fn submit_progress_watchdog(&mut self) {
        let (watchdog_dir, session) = (self.app.cas_dir().to_path_buf(), self.session_name.clone());
        self.relay_jobs.submit_progress_watchdog_read(&mut self.queue_jobs, move || {
            let at = chrono::Utc::now();
            let observation = super::super::progress_watchdog::observe(&watchdog_dir, &session, at).map(Box::new);
            super::super::relay_jobs::RelayOutput::ProgressObserved { at, observation }
        });
    }
}
