use crate::tools::core::imports::*;

impl CasCore {
    fn parse_csv_env(value: &str) -> Vec<String> {
        value
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect()
    }

    pub async fn cas_agent_whoami(
        &self,
        Parameters(req): Parameters<IdRequest>,
    ) -> Result<CallToolResult, McpError> {
        let store = self.open_agent_store()?;

        let agent = store.get(&req.id).map_err(|e| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!("Agent not found: {e}")),
            data: None,
        })?;

        let leases = store.list_agent_leases(&req.id).unwrap_or_default();

        let mut output = format!(
            "Agent: {}\n\
             Name: {}\n\
             Type: {}\n\
             Role: {}\n\
             Status: {}\n\
             Active Tasks: {}\n\
             Registered: {}\n\
             Last Heartbeat: {}",
            agent.id,
            agent.name,
            agent.agent_type,
            agent.role,
            agent.status,
            agent.active_tasks,
            agent.registered_at.format("%Y-%m-%d %H:%M:%S"),
            agent.last_heartbeat.format("%Y-%m-%d %H:%M:%S"),
        );

        if let Some(parent) = &agent.parent_id {
            output.push_str(&format!("\nParent: {parent}"));
        }
        if agent.role == cas_types::AgentRole::Supervisor && let Some(session) = agent.factory_session {
            let root = self.cas_root.clone();
            let builds = tokio::task::spawn_blocking(move || {
                supervisor_build(&root, &session, &agent.name)
            }).await.ok().flatten();
            output.push_str("\n\n");
            output.push_str(builds.as_deref().unwrap_or("Supervisor build: unverified (no live factory session)"));
        }
        if self.agent_id.get().and_then(Option::as_deref) == Some(req.id.as_str()) {
            output.push_str("\n\nCaller scope: this MCP connection. Native Codex children share its caller; a native role does not grant independent verifier authority. A verifier must have its own registered sub_agent identity and exact dispatch handoff. Otherwise return review evidence to the supervisor without submitting a verdict, including status=error.");
        }

        if !leases.is_empty() {
            output.push_str("\n\nClaimed Tasks:\n");
            for lease in leases {
                output.push_str(&format!(
                    "  - {} (expires in {}s)\n",
                    lease.task_id,
                    lease.remaining_secs()
                ));
            }
        }

        Ok(Self::success(output))
    }

    /// Send heartbeat to keep agent alive
    pub async fn cas_agent_heartbeat(
        &self,
        Parameters(req): Parameters<IdRequest>,
    ) -> Result<CallToolResult, McpError> {
        let store = self.open_agent_store()?;

        store.heartbeat(&req.id).map_err(|e| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!("Failed to update heartbeat: {e}")),
            data: None,
        })?;

        // Also renew any active worktree leases for this agent
        let renewal_secs = self.load_config().lease().renewal_duration_secs();
        let worktree_leases = store
            .list_agent_worktree_leases(&req.id)
            .unwrap_or_default();
        let mut renewed_count = 0;
        for lease in worktree_leases {
            if store
                .renew_worktree_lease(&lease.worktree_id, &req.id, renewal_secs)
                .is_ok()
            {
                renewed_count += 1;
            }
        }

        let msg = if renewed_count > 0 {
            format!(
                "Heartbeat updated for agent: {} (renewed {} worktree lease(s))",
                req.id, renewed_count
            )
        } else {
            format!("Heartbeat updated for agent: {}", req.id)
        };
        Ok(Self::success(msg))
    }

    /// List all registered agents
    pub async fn cas_agent_list(
        &self,
        Parameters(req): Parameters<LimitRequest>,
    ) -> Result<CallToolResult, McpError> {
        let store = self.open_agent_store()?;

        let all_agents = store.list(None).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to list agents: {e}")),
            data: None,
        })?;

        if all_agents.is_empty() {
            return Ok(Self::success("No agents registered"));
        }

        // In factory supervisor sessions, prefer the canonical per-session roster over global
        // historical agents to avoid stale cross-session confusion.
        let is_supervisor = crate::harness_policy::is_supervisor_from_env();
        let canonical_workers = std::env::var("CAS_FACTORY_WORKER_NAMES")
            .ok()
            .map(|value| Self::parse_csv_env(&value))
            .unwrap_or_default();
        let supervisor_name = std::env::var("CAS_AGENT_NAME").ok();
        let supervisor_session_id = std::env::var("CAS_SESSION_ID").ok();

        let mut using_session_scope = false;
        let agents = if is_supervisor && !canonical_workers.is_empty() {
            let worker_set: std::collections::BTreeSet<&str> =
                canonical_workers.iter().map(String::as_str).collect();
            let session_agents: Vec<_> = all_agents
                .iter()
                .filter(|agent| {
                    worker_set.contains(agent.name.as_str())
                        || supervisor_name
                            .as_ref()
                            .map(|name| name == &agent.name)
                            .unwrap_or(false)
                        || supervisor_session_id
                            .as_ref()
                            .map(|id| id == &agent.id)
                            .unwrap_or(false)
                })
                .cloned()
                .collect();
            if session_agents.is_empty() {
                all_agents.clone()
            } else {
                using_session_scope = true;
                session_agents
            }
        } else {
            all_agents.clone()
        };

        let limit = req.limit.unwrap_or(50);
        let mut output = if using_session_scope {
            format!(
                "Agents (session scope: {} shown, {} total in store):\n\n",
                agents.len(),
                all_agents.len()
            )
        } else {
            format!("Agents ({} total):\n\n", agents.len())
        };

        // cas-e98e: status token comes from authoritative supervision
        // liveness (heartbeat + OS process), not the raw registry row alone
        // — so process-alive mid-turn workers agree with worker_status.
        use crate::tools::service::agent_liveness::{
            agent_list_status_label, is_live_factory_worker,
        };
        for agent in agents.iter().take(limit) {
            let status_label = agent_list_status_label(agent);
            output.push_str(&format!(
                "[{status_label}] {} - {} ({}/{}) - {} tasks\n",
                agent.id,
                agent.name,
                agent.agent_type,
                agent.role,
                agent.active_tasks
            ));
        }
        let live_worker_count = agents.iter().filter(|a| is_live_factory_worker(a)).count();
        if live_worker_count > 0 {
            output.push_str(&format!(
                "\nLive factory workers (authoritative): {live_worker_count}\n"
            ));
        }

        Ok(Self::success(output))
    }

    /// Unregister an agent
    pub async fn cas_agent_unregister(
        &self,
        Parameters(req): Parameters<IdRequest>,
    ) -> Result<CallToolResult, McpError> {
        let store = self.open_agent_store()?;

        // Verify agent exists
        let _agent = store.get(&req.id).map_err(|e| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!("Agent not found: {e}")),
            data: None,
        })?;

        // Unregister (releases all leases and removes agent)
        store.unregister(&req.id).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to unregister agent: {e}")),
            data: None,
        })?;

        Ok(Self::success(format!("Unregistered agent: {}", req.id)))
    }

    /// Mark stale agents as dead and reclaim their leases
    pub async fn cas_agent_cleanup(
        &self,
        Parameters(req): Parameters<AgentCleanupRequest>,
    ) -> Result<CallToolResult, McpError> {
        let store = self.open_agent_store()?;

        let threshold_secs = req.stale_threshold_secs.unwrap_or(120);

        // Find stale agents
        let stale_agents = store.list_stale(threshold_secs).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to list stale agents: {e}")),
            data: None,
        })?;

        let mut marked_stale = 0;
        let mut tasks_recovered = 0usize;
        let mut tasks_preserved = 0usize;
        // cas-2e81: before mark_stale revokes leases, capture held task IDs and
        // park orphaned InProgress work + emit worker_died to supervisors.
        for agent in &stale_agents {
            let held: Vec<String> = store
                .list_agent_leases(&agent.id)
                .unwrap_or_default()
                .into_iter()
                .map(|l| l.task_id)
                .collect();
            if matches!(store.mark_stale_as_listed(agent), Ok(true)) {
                marked_stale += 1;
                let summary = crate::tools::service::orphan_recovery::recover_worker_vanished(
                    &self.cas_root,
                    store.as_ref(),
                    agent,
                    &held,
                    "agent_cleanup stale mark",
                );
                tasks_recovered += summary.recovered_task_ids.len();
                tasks_preserved += summary.preserved_delivery_task_ids.len();
            }
        }

        // Capture expired leases before reclaim so we can recover dead holders.
        let expired: Vec<(String, String)> = store
            .list_active_leases()
            .unwrap_or_default()
            .into_iter()
            .filter(|l| l.is_expired())
            .map(|l| (l.task_id, l.agent_id))
            .collect();

        // Reclaim expired leases
        let reclaimed = store.reclaim_expired_leases().map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to reclaim leases: {e}")),
            data: None,
        })?;

        if !expired.is_empty() {
            let summaries =
                crate::tools::service::orphan_recovery::recover_expired_leases_for_dead_holders(
                    &self.cas_root,
                    store.as_ref(),
                    &expired,
                    threshold_secs,
                );
            for s in summaries {
                tasks_recovered += s.recovered_task_ids.len();
                tasks_preserved += s.preserved_delivery_task_ids.len();
            }
        }

        let preserved_line = if tasks_preserved == 0 {
            String::new()
        } else {
            format!("\n- Pending deliveries preserved (not released Open): {tasks_preserved}")
        };
        Ok(Self::success(format!(
            "Cleanup complete:\n\
             - Stale agents marked: {marked_stale}\n\
             - Expired leases reclaimed: {reclaimed}\n\
             - Orphaned tasks parked Open: {tasks_recovered}{preserved_line}"
        )))
    }

    /// Get lease history for a task
    pub async fn cas_lease_history(
        &self,
        Parameters(req): Parameters<LeaseHistoryRequest>,
    ) -> Result<CallToolResult, McpError> {
        let store = self.open_agent_store()?;

        let history = store
            .get_lease_history(&req.task_id, req.limit)
            .map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to get lease history: {e}")),
                data: None,
            })?;

        if history.is_empty() {
            return Ok(Self::success(format!(
                "No lease history for task: {}",
                req.task_id
            )));
        }

        let mut output = format!(
            "Lease history for {} ({} events):\n\n",
            req.task_id,
            history.len()
        );

        for event in &history {
            output.push_str(&format!(
                "[{}] {} by {} (epoch {}){}{}\n",
                event.timestamp.format("%Y-%m-%d %H:%M:%S"),
                event.event_type,
                event.agent_id,
                event.epoch,
                (event.event_type == "transferred")
                    .then(|| event.previous_agent_id.as_ref())
                    .flatten()
                    .map(|p| format!(" (from {p})"))
                    .unwrap_or_default(),
                event
                    .reason
                    .as_ref()
                    .map(|reason| format!(" (reason: {reason})"))
                    .unwrap_or_default(),
            ));
        }

        Ok(Self::success(output))
    }
}

/// The build a live session's supervisor and its MCP server run.
fn supervisor_build(root: &std::path::Path, session: &str, name: &str) -> Option<String> {
    use crate::factory_binary_skew::{snapshot_with_installed, supervisor_runtime};

    let metadata = cas_sessions::session::SessionManager::new()
        .live_metadata(session)
        .filter(|metadata| metadata.supervisor.name == name)?;
    let snapshot = snapshot_with_installed(root, "unknown", chrono::Utc::now()).ok();
    let matches = snapshot
        .as_ref()
        .map_or_else(Vec::new, |snapshot| snapshot.supervisor_servers(session, name));
    let server = match matches.as_slice() {
        [server] => Some(*server),
        _ => None,
    };
    Some(supervisor_runtime(root, &metadata, server).render())
}
