//! Worker spawn, shutdown, recycle, standby and hold MCP operations.

use super::*;

impl CasService {
    pub(in crate::tools::service) async fn factory_staff_ready(
        &self,
        mut req: FactoryRequest,
    ) -> Result<CallToolResult, McpError> {
        use cas_workflow::start_advice::staffing_plan;
        use fs2::FileExt;

        let caller = self.inner.resolve_live_supervisor_authority().map_err(|_| {
            Self::error(ErrorCode::INVALID_REQUEST, "staff_ready requires a live registered supervisor")
        })?;
        let mut ctx = mcp_fleet_context();
        ctx.factory_session = caller.factory_session.or(ctx.factory_session);
        let root = &self.inner.cas_root;
        let ids = req.task_ids.take().unwrap_or_default();
        req.isolate = Some(true);
        // In local-only projects the worker binding replaces the implicit
        // frontier lane. Explicit lanes still pass through spawn validation.
        if local_policy(root)?.is_none() {
            req.lane.get_or_insert_with(|| "standard".into());
        }

        // Registration follows enqueue. Serialize overlapping calls across MCP
        // processes so a replay sees the first call's pending reservations.
        let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true)
            .open(root.join("staff_ready.lock"))
            .map_err(|e| Self::error(ErrorCode::INTERNAL_ERROR, e.to_string()))?;
        lock.try_lock_exclusive().map_err(|e| Self::error(ErrorCode::INVALID_REQUEST,
            format!("Cannot reserve staff_ready dispatch ({e}). Retry after the active call finishes.")))?;

        let mut plan = staffing_plan(root, &ids)
            .map_err(|e| Self::error(ErrorCode::INVALID_PARAMS, e.to_string()))?;
        if let Some(session) = ctx.factory_session.as_deref() {
            cas_workflow::state_snapshot::record_approved(root, session, &ids)
                .map_err(|e| Self::error(ErrorCode::INTERNAL_ERROR, e.to_string()))?;
        }

        let dispatched = !plan.start.is_empty();
        let mut rows = Vec::with_capacity(ids.len());
        loop {
            let mut remaining = Vec::new();
            for (id, on, why) in plan.waits {
                match on.as_str() {
                    "capacity" if !plan.start.is_empty() => remaining.push(id),
                    "refused" => rows.push(format!("{id} refused — {why}")),
                    "assignment" => rows.push(format!("{id} {why}")),
                    _ => rows.push(format!("{id} held — {on}: {why}")),
                }
            }
            for (id, note) in plan.start {
                req.task_id = Some(id.clone());
                let result = heap_future(|| self.factory_spawn_workers_in(&ctx, req.clone())).await;
                match result {
                    Ok(reply) => {
                        let receipt = server_handler::first_tool_text(&reply).unwrap_or_default();
                        rows.push(format!("{id} {receipt} — {note}"));
                    }
                    Err(error) => rows.push(format!("{id} refused — {}", error.message)),
                }
            }
            // A refusal or peer route can leave a slot free. Reconsider only
            // capacity waits, never a task already attempted in this call.
            if remaining.is_empty() {
                break;
            }
            match staffing_plan(root, &remaining) {
                Ok(next) => plan = next,
                Err(error) => {
                    rows.extend(remaining.iter().map(|id| format!("{id} held — {error}")));
                    break;
                }
            }
        }
        // Filling the last slot also interrupts waits outside this batch.
        if dispatched && let Some(session) = ctx.factory_session.as_deref() {
            cas_workflow::state_snapshot::record_approved(root, session, &[])
                .map_err(|e| Self::error(ErrorCode::INTERNAL_ERROR, e.to_string()))?;
        }
        Ok(Self::success(rows.join("\n")))
    }

    pub async fn factory_spawn_workers(
        &self,
        req: FactoryRequest,
    ) -> Result<CallToolResult, McpError> {
        self.factory_spawn_workers_in(&mcp_fleet_context(), req).await
    }

    /// [`Self::factory_spawn_workers`] with the factory context passed in rather than read
    /// from this process's environment, so the Commander hub's operator
    /// facade runs the same body (cas-9b08).
    pub async fn factory_spawn_workers_in(
        &self,
        ctx: &FleetContext,
        req: FactoryRequest,
    ) -> Result<CallToolResult, McpError> {
        let task = match req.task_ids.as_deref() {
            Some([id]) => Some(id.clone()),
            Some(_) => None,
            None => req.task_id.clone(),
        };
        let mut result = self.factory_spawn_task_worker(ctx, req).await;
        if let (Some(session), Some(task)) = (ctx.factory_session.as_deref(), task.as_deref()) {
            use cas_workflow::state_snapshot::{clear_spawn_refusal, record_spawn_refusal};
            let root = &self.inner.cas_root;
            let recorded = match &result {
                Ok(_) => clear_spawn_refusal(root, session, task),
                Err(error) => record_spawn_refusal(root, session, task, &error.message),
            };
            if let Err(error) = recorded {
                tracing::warn!(%task, %error, "start outcome not recorded");
            }
        }
        if let (Some(session), Err(error)) = (ctx.factory_session.as_deref(), &mut result) {
            use cas_workflow::state_snapshot::{is_base_refusal, note_refusal};
            // Capacity, peer claims and store errors clear by themselves.
            if error.code == ErrorCode::INVALID_PARAMS || is_base_refusal(&error.message) {
                match note_refusal(&self.inner.cas_root, session, &error.message) {
                    Ok(times) if times > 2 => error.message = format!(
                        "{}\nSTOP: refused {times} times this session for the same cause; nothing was launched. \
                         Do not retry unchanged, and do not alter Git remotes or settings to get past it. Report the cause to the operator: \
                         {}coordination action=message target=operator kind=blocker summary=\"<cause>\" message=\"<what must be fixed>\". \
                         A later request checks again and starts once the cause is fixed. The operator can clear this by spawning from Commander.",
                        error.message, crate::tools::core::guidance::caller_prefix(),
                    ).into(),
                    Ok(_) => {}
                    Err(failure) => tracing::warn!(%failure, "spawn refusal not counted"),
                }
            }
        }
        // A routed task that cannot be staffed here goes back to its requester.
        if let (Err(error), Some(task)) = (&mut result, task) {
            match crate::cloud::peer_mailbox::build_routes::refuse_failed_spawn(&self.inner.cas_root, &task, &error.message) {
                Ok(Some(requester)) => error.message = format!(
                    "{}\nBuild route refused back to {requester}: it re-routes or staffs {task}; do not retry here.",
                    error.message,
                ).into(),
                Ok(None) => {}
                Err(refusal) => tracing::warn!(%task, %refusal, "build route refusal failed"),
            }
        }
        result
    }

    pub(super) async fn factory_spawn_task_worker(
        &self,
        ctx: &FleetContext,
        mut req: FactoryRequest,
    ) -> Result<CallToolResult, McpError> {
        if req.task_ids.as_ref().is_some_and(|ids| ids.len() != 1) {
            return Err(Self::error(ErrorCode::INVALID_PARAMS,
                "Each worker owns one task; spawn a fresh worker with task_id for each task"));
        }
        let tasks = self.inner.open_task_store()?;
        for id in req.task_ids.as_deref().unwrap_or_default().iter().map(String::as_str)
            .chain(req.task_id.as_deref())
        {
            let task = tasks.get(id).map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error.to_string()))?;
            crate::task_assignment::ensure_worker_staffing(&task).map_err(|message| McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: message.into(),
                data: Some(serde_json::json!({"error_code": "host_operations_handoff", "task_id": task.id})),
            })?;
            crate::task_assignment::ensure_review_assignment(task.review_dispatch_id.as_deref(), None)
                .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
            if let Some(branch) = crate::pending_delivery::pending_branch(&self.inner.cas_root, tasks.as_ref(), &task) {
                let mut error = Self::error(ErrorCode::INVALID_REQUEST,
                    format!("Task {id} already has a delivery awaiting merge on `{branch}`; review that delivery instead of spawning a worker."));
                error.data = Some(serde_json::json!({"code": "delivery_awaiting_merge", "task_id": id, "branch": branch}));
                return Err(error);
            }
            if task.status == cas_types::TaskStatus::Open
                && crate::factory_delivery_wake::ready_delivery_contained(&self.inner.cas_root, tasks.as_ref(), &task)
            {
                let mut error = Self::error(ErrorCode::INVALID_REQUEST,
                    format!("Task {id} already has its delivery on the target branch; reconcile it instead of spawning a worker."));
                error.data = Some(serde_json::json!({"code": "delivery_already_merged", "task_id": id}));
                return Err(error);
            }
        }
        if let Some(ids) = req.task_ids.as_ref() {
            let distinct = ids.iter().collect::<std::collections::HashSet<_>>();
            if req.task_id.is_some() || ids.is_empty() || distinct.len() != ids.len()
                || ids.iter().any(|id| id.trim().is_empty()) {
                return Err(Self::error(ErrorCode::INVALID_PARAMS,
                    "spawn_workers requires either task_id or a nonempty ordered list of distinct task_ids"));
            }
            let tasks = self.inner.open_task_store()?;
            for id in ids { tasks.get(id).map_err(|e| Self::error(ErrorCode::INVALID_PARAMS, e.to_string()))?; }
            if req.isolate == Some(false) {
                return Err(Self::error(ErrorCode::INVALID_PARAMS,
                    "Ordered task queues require isolate=true so each task starts in its worker's own checkout"));
            }
            req.isolate = Some(true);
            req.task_id = ids.first().cloned();
        }
        let staffing_tasks: Vec<&str> = req.task_ids.as_ref()
            .map(|ids| ids.iter().map(String::as_str).collect())
            .unwrap_or_else(|| req.task_id.as_deref().into_iter().collect());
        if staffing_tasks.is_empty() {
            if let Some(epic) = ctx.factory_session.as_deref()
                .and_then(read_session_metadata)
                .and_then(|metadata| metadata.pinned_epic_id.or(metadata.epic_id))
            {
                crate::epic_design_review::ensure_staffing_allowed(&self.inner.cas_root, &epic)
                    .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error.to_string()))?;
            }
        } else {
            for task in staffing_tasks {
                crate::epic_design_review::ensure_staffing_allowed(&self.inner.cas_root, task)
                    .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error.to_string()))?;
            }
        }
        let provisioner_build = ctx
            .factory_session
            .as_ref()
            .and_then(|_| cas_sessions::provisioner::installed_provisioner_build_hash().ok());
        self.factory_spawn_workers_in_with_provisioner_build(
            ctx,
            req,
            provisioner_build.as_deref(),
        )
        .await
    }

    pub(super) async fn factory_spawn_workers_in_with_provisioner_build(
        &self,
        ctx: &FleetContext,
        req: FactoryRequest,
        provisioner_build: Option<&str>,
    ) -> Result<CallToolResult, McpError> {
        self.factory_spawn_workers_in_with_name_source(ctx, req, provisioner_build,
            &mut crate::orchestration::names::generate).await
    }

    pub async fn factory_shutdown_workers(
        &self,
        req: FactoryRequest,
    ) -> Result<CallToolResult, McpError> {
        self.factory_shutdown_workers_in(&mcp_fleet_context(), req).await
    }

    /// [`Self::factory_shutdown_workers`] with the factory context passed in rather than read
    /// from this process's environment, so the Commander hub's operator
    /// facade runs the same body (cas-9b08).
    // gate-audit[force]: bypass G-136 Accepts stopping an active worker only after preserving work.
    pub async fn factory_shutdown_workers_in(
        &self,
        ctx: &FleetContext,
        req: FactoryRequest,
    ) -> Result<CallToolResult, McpError> {
        use crate::store::{open_agent_store, open_spawn_queue_store, open_task_store};
        use cas_store::SpawnLifecycleState;
        use cas_types::{AgentRole, AgentStatus};

        let requested_names: Vec<String> = req
            .worker_names
            .as_deref()
            .map(parse_worker_name_list)
            .unwrap_or_default();
        let requested_id = req.id.as_deref().map(str::trim).filter(|id| !id.is_empty());
        if requested_id.is_some() && (!requested_names.is_empty() || req.count.is_some()) {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                "shutdown_workers accepts exactly one target form: id=, worker_names=, or count=. Nothing was queued.",
            ));
        }
        if req.count.is_some_and(|count| count < 0) {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                "shutdown_workers count must be >= 0. Nothing was queued.",
            ));
        }

        let agent_store = open_agent_store(&self.inner.cas_root).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to open agent store: {e}"),
            )
        })?;
        let owned = ctx.owned_workers.clone();
        let factory_session = ctx.factory_session.clone();
        let queue = open_spawn_queue_store(&self.inner.cas_root).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to open spawn queue: {e}"),
            )
        })?;
        // A launched PTY has a durable lifecycle row before it has an Agent
        // row. Keep that control-plane identity available to shutdown instead
        // of making a wedged pre-registration process untargetable.
        let launched_workers = factory_session
            .as_deref()
            .map(|session| queue.recent_spawn_lifecycle(session, 200))
            .transpose()
            .map_err(|e| {
                Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    format!("Failed to list launched workers: {e}"),
                )
            })?
            .unwrap_or_default()
            .into_iter()
            .filter(|spawn| {
                spawn.state == SpawnLifecycleState::Launched && spawn.worker_name.is_some()
            })
            .collect::<Vec<_>>();
        let all_agents = agent_store.list(None).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to list agents: {e}"),
            )
        })?;
        let caller_id = self.inner.get_registered_agent_id_read_only().ok();
        let adopted_workers: std::collections::HashSet<String> = all_agents
            .iter()
            .filter(|worker| {
                ctx.supervisor_authorized
                    && !worker.visible_to_factory_session(factory_session.as_deref())
            })
            .filter(|worker| {
                crate::factory_session_scope::adopted_worker_supervisor(
                    &self.inner.cas_root,
                    worker,
                )
                .is_some_and(|owner| {
                    Some(&owner.id) == caller_id.as_ref()
                        && owner.factory_session == factory_session
                })
            })
            .map(|worker| worker.id.clone())
            .collect();
        let all_registry_workers: Vec<cas_types::Agent> = all_agents
            .iter()
            .filter(|agent| agent.role == AgentRole::Worker)
            .cloned()
            .collect();
        // The durable factory-session registration owns shutdown scope, not
        // the launch-time pane roster or a live-only status filter. Dead and
        // already-shutdown rows remain addressable for notification cleanup.
        // Keep the historical roster/status scope for non-factory callers.
        let (known_workers, _) = dedupe_authoritative_agents(
            all_agents
                .into_iter()
                .filter(|agent| {
                    agent.role == AgentRole::Worker
                        && (agent.visible_to_factory_session(factory_session.as_deref())
                            || adopted_workers.contains(&agent.id))
                        && (factory_session.is_some()
                            || (matches!(
                                agent.status,
                                AgentStatus::Active | AgentStatus::Idle | AgentStatus::Stale
                            ) && owned.as_ref().is_none_or(|names| names.contains(&agent.name))))
                })
                .collect(),
        );

        // Resolve every target now and queue exact names. An omitted/ignored
        // selector can therefore never broaden later inside the daemon.
        let selected: Vec<cas_types::Agent> = if let Some(id) = requested_id {
            known_workers
                .iter()
                .find(|worker| worker_answers_to(worker, id))
                .cloned()
                .into_iter()
                .collect()
        } else if !requested_names.is_empty() {
            requested_names
                .iter()
                .filter_map(|name| {
                    known_workers
                        .iter()
                        .find(|worker| worker_answers_to(worker, name))
                        .cloned()
                })
                .collect()
        } else {
            let limit = req.count.unwrap_or(0) as usize;
            known_workers
                .iter()
                // Already-retired rows are explicit/all cleanup targets, but
                // must not consume a request to stop N nonterminal workers.
                .filter(|worker| limit == 0 || worker.status != AgentStatus::Shutdown)
                .take(if limit == 0 {
                    known_workers.len()
                } else {
                    limit
                })
                .cloned()
                .collect()
        };

        let selected_launched = select_launched_shutdown_targets(
            &launched_workers,
            requested_id,
            &requested_names,
            req.count,
        );
        let selected_launched_names: Vec<String> = selected_launched
            .iter()
            .filter_map(|spawn| spawn.worker_name.clone())
            .filter(|name| !selected.iter().any(|worker| worker.name == *name))
            .collect();

        let missing: Vec<String> = if let Some(id) = requested_id {
            if selected.is_empty() && selected_launched.is_empty() {
                vec![id.to_string()]
            } else {
                Vec::new()
            }
        } else {
            requested_names
                .iter()
                .filter(|name| {
                    !selected.iter().any(|worker| worker_answers_to(worker, name))
                        && !selected_launched_names
                            .iter()
                            .any(|launched| launched.eq_ignore_ascii_case(name))
                })
                .cloned()
                .collect()
        };
        if !missing.is_empty() || (selected.is_empty() && selected_launched_names.is_empty()) {
            let known = known_workers
                .iter()
                .map(|worker| format!("{} ({})", worker.name, worker.id))
                .chain(selected_launched.iter().filter_map(|spawn| {
                    spawn
                        .worker_name
                        .as_ref()
                        .map(|name| format!("{name} (launched; spawn request {})", spawn.id))
                }))
                .collect::<Vec<_>>();
            let refused: Vec<String> = missing
                .iter()
                .filter(|target| {
                    all_registry_workers
                        .iter()
                        .any(|worker| worker_answers_to(worker, target))
                })
                .cloned()
                .collect();
            let genuinely_absent: Vec<String> = missing
                .iter()
                .filter(|target| !refused.contains(target))
                .cloned()
                .collect();
            if !refused.is_empty() {
                let owners: Vec<String> = refused
                    .iter()
                    .map(|target| {
                        let owner = all_registry_workers
                            .iter()
                            .filter(|worker| worker_answers_to(worker, target))
                            .max_by_key(|worker| worker.registered_at)
                            .and_then(|worker| worker.factory_session.clone());
                        match owner {
                            Some(session) => format!("{target} (factory session {session})"),
                            None => format!("{target} (no factory session)"),
                        }
                    })
                    .collect();
                return Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!(
                        "Worker target(s) refused, not unknown: {}. They are registered but \
                         outside this session's shutdown scope (a different factory session \
                         owns them, or they are not workers of yours). Nothing was queued. \
                         Known workers in scope: {}.",
                        owners.join(", "),
                        if known.is_empty() {
                            "(none)".to_string()
                        } else {
                            known.join(", ")
                        }
                    ),
                ));
            }
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                format!(
                    "Worker target(s) not found: {}. Known workers: {}. Nothing was queued.",
                    if genuinely_absent.is_empty() {
                        "(none selected)".to_string()
                    } else {
                        genuinely_absent.join(", ")
                    },
                    if known.is_empty() {
                        "(none)".to_string()
                    } else {
                        known.join(", ")
                    }
                ),
            ));
        }

        let (tasks, task_state_error) = match shutdown_safety_tasks(&self.inner.cas_root) {
            Ok(tasks) => (tasks, None),
            Err(error) => (Vec::new(), Some(error)),
        };
        let local_merge_delivery = factory_session_uses_local_merge(factory_session.as_deref());
        let pinned_epic_branch =
            factory_session_pinned_epic_branch(factory_session.as_deref(), &tasks);
        let snapshots: Vec<ShutdownWorkerSnapshot> = selected
            .iter()
            .map(|worker| {
                let mut snapshot = shutdown_worker_snapshot(
                    &self.inner.cas_root,
                    worker,
                    &tasks,
                    local_merge_delivery,
                    pinned_epic_branch.as_deref(),
                );
                if let Some(error) = task_state_error.as_deref() {
                    snapshot.mark_task_state_unknown(error);
                }
                snapshot
            })
            .collect();
        // Hold through adopted-worker teardown; queued workers acquire again
        // in the daemon immediately before their actual PTY teardown.
        let _close_guards = cas_recovery::close_guards::shutdown_guards(
            &self.inner.cas_root, selected.iter().map(|worker| worker.id.as_str()),
        ).map_err(|error| Self::error(ErrorCode::INVALID_REQUEST, error))?;
        let force = req.force.unwrap_or(false);
        let unsafe_snapshots: Vec<&ShutdownWorkerSnapshot> = snapshots
            .iter()
            .filter(|snapshot| snapshot.unsafe_worktree)
            .collect();
        // gate[G-136 shutdown]: Active worker work must be preserved before forced shutdown
        if !force && !unsafe_snapshots.is_empty() {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                crate::gates::tag("G-136", format!(
                    "shutdown_workers refused: selected worker state requires force=true. Nothing was queued.\n{}",
                    unsafe_snapshots
                        .iter()
                        .map(|snapshot| format!("- {}\n  {}", snapshot.render(), snapshot.remedy()))
                        .collect::<Vec<_>>()
                        .join("\n")
                )),
            ));
        }

        let rescue_lines: Vec<String> = if force {
            unsafe_snapshots
                .iter()
                .filter_map(|snapshot| snapshot.rescue_for_forced_shutdown())
                .collect()
        } else {
            Vec::new()
        };

        // Force was needed and given: that is the intervention, whichever stop
        // path follows. The respawn it causes is paired at the next spawn.
        if force {
            let forced_at = chrono::Utc::now().timestamp();
            for snapshot in &unsafe_snapshots {
                crate::quality_ledger::intervention(
                    &self.inner.cas_root,
                    cas_store::InterventionKind::ForceShutdown,
                    format!("force_shutdown|{}|{forced_at}", snapshot.worker_id),
                    None,
                    None,
                    None,
                );
            }
        }

        // SAFETY: a live worker, or a pending spawn or recycle, under a retired
        // worker's name must still take the queued path, or it keeps running.
        let mut already_retired: Vec<String> = Vec::new();
        for (worker, snapshot) in selected.iter().zip(&snapshots) {
            if worker.status != AgentStatus::Shutdown
                || adopted_workers.contains(&worker.id)
                || snapshot.clone_path.is_some()
                || snapshot.requires_force()
                || queue
                    .has_pending_spawn(&worker.name, factory_session.as_deref())
                    .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?
            {
                continue;
            }
            let (root, name, session) = (
                self.inner.cas_root.clone(), worker.name.clone(), factory_session.clone(),
            );
            let retired = tokio::task::spawn_blocking(move || {
                cas_recovery::dead_workers::retire_dead_worker_for_shutdown(&root, &name, session.as_deref())
            })
            .await
            .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?
            .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
            if retired.is_some() {
                already_retired.push(worker.name.clone());
            }
        }
        let selected: Vec<cas_types::Agent> = selected
            .into_iter()
            .filter(|worker| !already_retired.contains(&worker.name))
            .collect();
        let retired_report = if already_retired.is_empty() {
            String::new()
        } else {
            format!(
                "\nAlready retired (no-op): {}. No worktree on disk; no shutdown was queued for them.",
                already_retired.join(", ")
            )
        };
        if selected.is_empty() && selected_launched_names.is_empty() {
            return Ok(Self::success(retired_report.trim_start()));
        }

        // Orphan PTYs cannot be attached to this daemon. Stop only durable,
        // fingerprinted groups from the proven-dead original session; retain
        // the normal queued pane path for every worker already owned here.
        let groups = if selected
            .iter()
            .any(|worker| adopted_workers.contains(&worker.id))
        {
            process_groups::list(&self.inner.cas_root)
                .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?
        } else {
            Vec::new()
        };
        for worker in selected
            .iter()
            .filter(|worker| adopted_workers.contains(&worker.id))
        {
            let original_groups: Vec<_> = groups
                .iter()
                .filter(|group| {
                    group.worker_name == worker.name
                        && Some(&group.factory_session) == worker.factory_session.as_ref()
                })
                .collect();
            if original_groups.is_empty() {
                let current = agent_store
                    .get(&worker.id)
                    .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
                if current.status == AgentStatus::Shutdown {
                    // The daemon retires the row before killing. Only a retired
                    // worker with no remaining recorded group is already done.
                    continue;
                }
                return Err(Self::error(
                    ErrorCode::INVALID_REQUEST,
                    format!(
                        "Cannot stop adopted worker {}: no recorded process-group identity; no signal was sent to this worker in this request",
                        worker.name
                    ),
                ));
            }
            for group in original_groups {
                let current = agent_store
                    .get(&worker.id)
                    .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
                if current.factory_session != worker.factory_session
                    || current.name != worker.name
                    || !crate::factory_session_scope::adopted_worker_supervisor(
                        &self.inner.cas_root,
                        &current,
                    )
                    .is_some_and(|owner| {
                        Some(&owner.id) == caller_id.as_ref()
                            && owner.factory_session == factory_session
                    })
                {
                    return Err(Self::error(
                        ErrorCode::INVALID_REQUEST,
                        "Adoption authority changed before shutdown; nothing further was signalled",
                    ));
                }
                // Tool children may enter separate process groups. Capture
                // ancestry before stopping the leader; revalidate every PID.
                let (pid, starttime) = (group.pgid, group.pid_starttime);
                let tree_stopped = tokio::task::spawn_blocking(move || {
                    Application::kill_process_tree_fingerprinted(pid, starttime)
                })
                .await
                .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?
                .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
                if tree_stopped && group_is_unverifiable(group) {
                    // macOS may withhold the fingerprint of the just-killed
                    // zombie leader until its parent reaps it. The verified
                    // tree is stopped; preserve the ambiguous group record
                    // for GC rather than signal a numerically identified group.
                    continue;
                }
                let outcome = Application::reap_group(&self.inner.cas_root, group)
                    .await
                    .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
                if outcome == Application::FINGERPRINT_MISMATCH {
                    return Err(Self::error(
                        ErrorCode::INVALID_REQUEST,
                        "Adopted worker process identity changed; registration preserved",
                    ));
                }
            }
            let held = agent_store
                .graceful_shutdown(&worker.id)
                .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
            cas_recovery::worker_deaths::recover_worker_retired_on_request(
                &self.inner.cas_root,
                agent_store.as_ref(),
                worker,
                &held,
                "adopted worker shutdown",
            );
            if !held.is_empty() {
                crate::cloud::peer_claims::release_retired_worker_claims_off_runtime(
                    &self.inner.cas_root, vec![(worker.id.clone(), held)],
                ).await;
            }
            cas_recovery::dead_workers::retire_dead_worker_for_shutdown(
                &self.inner.cas_root,
                &worker.name,
                worker.factory_session.as_deref(),
            )
            .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
        }
        let worker_names: Vec<String> = selected
            .iter()
            .filter(|worker| !adopted_workers.contains(&worker.id))
            .map(|worker| worker.name.clone())
            .chain(selected_launched_names.iter().cloned())
            .collect();

        let rescue_report = if rescue_lines.is_empty() {
            String::new()
        } else {
            format!(
                "\nWork preserved before forced teardown (this is not a delivery; report it as \
                 rescued, not confirmed):\n{}",
                rescue_lines
                    .iter()
                    .map(|line| format!("- {line}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            )
        };

        if worker_names.is_empty() {
            return Ok(Self::success(format!(
                "Shut down adopted workers: {}. Worktrees preserved.{rescue_report}{retired_report}",
                selected
                    .iter()
                    .map(|worker| worker.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }

        // Validation passed: queue only the exact resolved names. `count=None`
        // is intentional — the daemon must not re-expand this decision.

        let request_id = queue
            .enqueue_shutdown(None, &worker_names, force, factory_session.as_deref())
            .map_err(|e| {
                Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    format!("Failed to queue shutdown request: {e}"),
                )
            })?;
        // No daemon pane is needed to retire a confirmed-dead registration.
        // Do this only after selector and force validation, and re-read all
        // same-name identities so a recycled live worker cannot lose its mail.
        for worker in &selected {
            let (root, name, session) = (
                self.inner.cas_root.clone(), worker.name.clone(), factory_session.clone(),
            );
            tokio::task::spawn_blocking(move || {
                cas_recovery::dead_workers::retire_dead_worker_for_shutdown(&root, &name, session.as_deref())
            })
            .await
            .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?
            .map_err(|error| {
                Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    format!(
                        "Shutdown request {request_id} queued, but dead-worker cleanup for {} failed: {error}",
                        worker.name
                    ),
                )
            })?;
        }
        let request_id_text = request_id.to_string();
        let count_text = req.count.map(|value| value.to_string()).unwrap_or_default();
        let worker_names_text = worker_names.join(",");
        let _ = crate::config::operator_policy::append_factory_session_event(
            &self.inner.cas_root,
            "workers_shutdown_queued",
            &[
                ("request_id", &request_id_text),
                ("count", &count_text),
                ("workers", &worker_names_text),
                ("force", if force { "true" } else { "false" }),
            ],
        );

        let request_scope = if requested_id.is_none()
            && requested_names.is_empty()
            && req.count.unwrap_or(0) == 0
        {
            "ALL workers".to_string()
        } else {
            format!("worker(s): {}", worker_names.join(", "))
        };
        let msg = format!(
            "Queued shutdown request for {request_scope} (request ID: {request_id})\nExact affected workers and request-time state:\n{}{rescue_report}{retired_report}",
            snapshots
                .iter()
                .filter(|snapshot| !already_retired.contains(&snapshot.worker_name))
                .map(|snapshot| format!("- {}", snapshot.render()))
                .collect::<Vec<_>>()
                .join("\n")
        );

        Ok(Self::success(if force && !unsafe_snapshots.is_empty() {crate::gates::override_tag("G-136", msg)} else {msg}))
    }

    /// Recycle one idle worker without losing its isolated checkout. The
    /// daemon owns the stop/start sequence so no second spawn can race ahead
    /// of the shutdown, and the durable WorkerSpec keeps provider/account
    /// routing identical across the replacement process.
    pub(in crate::tools::service) async fn factory_recycle_worker(
        &self,
        req: FactoryRequest,
    ) -> Result<CallToolResult, McpError> {
        self.factory_recycle_worker_in(&mcp_fleet_context(), req).await
    }

    /// [`Self::factory_recycle_worker`] with the factory context passed in rather than read
    /// from this process's environment, so the Commander hub's operator
    /// facade runs the same body (cas-9b08).
    pub async fn factory_recycle_worker_in(
        &self,
        ctx: &FleetContext,
        req: FactoryRequest,
    ) -> Result<CallToolResult, McpError> {
        use crate::store::{open_agent_store, open_spawn_queue_store, open_task_store};
        use cas_types::{AgentRole, AgentStatus};

        let worker_name = req
            .target
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| {
                Self::error(
                    ErrorCode::INVALID_PARAMS,
                    "recycle_worker requires target=<worker-name>",
                )
            })?;
        let factory_session = ctx.factory_session.clone();
        let owned = ctx.owned_workers.clone();
        if let Some(owned) = owned.as_ref() {
            if !owned.contains(worker_name) {
                return Err(Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!(
                        "Worker '{worker_name}' is not owned by this supervisor; recycle refused"
                    ),
                ));
            }
        }

        let agent_store = open_agent_store(&self.inner.cas_root).map_err(|error| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to open agent store: {error}"),
            )
        })?;
        let worker = agent_store
            .list(None)
            .map_err(|error| {
                Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    format!("Failed to list workers: {error}"),
                )
            })?
            .into_iter()
            .filter(|agent| {
                agent.role == AgentRole::Worker
                    && agent.name == worker_name
                    && agent.visible_to_factory_session(factory_session.as_deref())
                    // Legacy unscoped requests may be consumed by any daemon.
                    // Only an explicit owner session may recover dead rows.
                    && (factory_session.is_some()
                        || matches!(agent.status, AgentStatus::Active | AgentStatus::Idle))
            })
            .max_by_key(|agent| {
                (
                    cas_runtime::agent_liveness::evaluate_supervision_liveness(agent).is_live(),
                    agent.registered_at,
                )
            })
            .ok_or_else(|| {
                Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!(
                        "Worker '{worker_name}' is not a worker in this factory session; recycle refused"
                    ),
                )
            })?;

        let task_store = open_task_store(&self.inner.cas_root).map_err(|error| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to open task store for recycle safety check: {error}"),
            )
        })?;
        let tasks = task_store.list(None).map_err(|error| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to list tasks for recycle safety check: {error}"),
            )
        })?;
        let local_merge_delivery = factory_session_uses_local_merge(factory_session.as_deref());
        let pinned_epic_branch =
            factory_session_pinned_epic_branch(factory_session.as_deref(), &tasks);
        let snapshot = shutdown_worker_snapshot(
            &self.inner.cas_root,
            &worker,
            &tasks,
            local_merge_delivery,
            pinned_epic_branch.as_deref(),
        );
        let recovering_dead_worker = factory_session.is_some()
            && !cas_runtime::agent_liveness::evaluate_supervision_liveness(&worker).is_live();
        let only_commits_unpushed = snapshot
            .clone_path
            .as_deref()
            .is_some_and(|path| dirty_file_count(path) == Ok(0));
        if snapshot.unsafe_worktree && !only_commits_unpushed && !recovering_dead_worker {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                format!(
                    "recycle_worker refused: {worker_name} has work that is only in its worktree. \
                     Have it commit and push its branch (or get it merged, for local delivery), \
                     then retry; recycling keeps the worktree and task bindings but never \
                     restarts a worker over unsaved work.\n- {}",
                    snapshot.render_state()
                ),
            ));
        }

        let queue = open_spawn_queue_store(&self.inner.cas_root).map_err(|error| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to open spawn queue: {error}"),
            )
        })?;
        let already_queued = queue
            .peek(64)
            .map_err(|error| {
                Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    format!("Failed to inspect spawn queue: {error}"),
                )
            })?
            .into_iter()
            .any(|entry| {
                entry.worker_names.iter().any(|name| name == worker_name)
                    && matches!(
                        entry.action,
                        cas_store::SpawnAction::Shutdown
                            | cas_store::SpawnAction::Spawn
                            | cas_store::SpawnAction::Recycle
                    )
            });
        if already_queued {
            return Err(Self::error(
                ErrorCode::INVALID_REQUEST,
                format!(
                    "Worker '{worker_name}' already has a lifecycle request queued; recycle refused"
                ),
            ));
        }

        let spec = resolve_worker_relaunch_spec(&worker).map_err(|error| {
            Self::error(
                ErrorCode::INVALID_PARAMS,
                format!(
                    "recycle_worker refused: {worker_name}'s recorded recipe would not relaunch: \
                     {error}. Nothing was stopped or queued. \
                     Respawn it explicitly with spawn_workers cli=<harness> model=<model> \
                     effort=<effort> once it is idle."
                ),
            )
        })?;
        let deadline = crate::bounded_process::Deadline::after(ACCOUNT_PREFLIGHT_BUDGET);
        if let Some(local) = local_policy(&self.inner.cas_root)? {
            local.check_spec("worker", &spec).map_err(|e| Self::error(ErrorCode::INVALID_PARAMS, e))?;
        }
        let specs = std::slice::from_ref(&spec);
        let preflight = if cas_mux::gateway::routes_worker_client(&self.inner.cas_root, spec.cli.backend().name()) {
            cas_mux::gateway::verify_worker_route(
                &self.inner.cas_root,
                spec.cli.backend().name(),
                spec.model.as_deref(),
            )
            .map(|_| ())
            .and_then(|()| preflight_codex_exec_host(specs, deadline))
        } else {
            preflight_account_auth_with(
                specs,
                |cli, account_dir| crate::capability::probe_account_auth(cli, account_dir, deadline),
                || installed_codex_version(deadline),
            )
            .and_then(|()| preflight_codex_exec_host(specs, deadline))
        };
        preflight.map_err(|error| {
            Self::error(
                ErrorCode::INVALID_PARAMS,
                format!("recycle_worker refused for {worker_name}: {error} Nothing was stopped or queued."),
            )
        })?;
        let mut spec_payload = serde_json::to_value(&spec).map_err(|error| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to serialize worker recipe: {error}"),
            )
        })?;
        // Keep the recovery-only intent through queueing. A replacement may
        // acquire a live pane before it registers, or even before dequeue.
        // WorkerSpec consumers ignore this compatible metadata field.
        spec_payload["dead_worker_recovery"] = serde_json::Value::Bool(recovering_dead_worker);
        let spec_json = spec_payload.to_string();
        // Keep a fallback checkpoint outside the checkout before replacing a
        // harness. An authored handoff wins; never truncate or overwrite it.
        let handoffs = (|| -> anyhow::Result<()> {
            use std::io::Write;
            let config = crate::config::Config::load(&self.inner.cas_root)?;
            let artifacts = crate::config::resolved_factory_artifact_paths(
                &self.inner.cas_root, config.factory().artifacts_root.as_deref(),
            );
            for task in tasks.iter().filter(|task| {
                cas_types::task_assignee_matches(task.assignee.as_deref(), &worker.id, &worker.name)
                    && matches!(task.status, cas_types::TaskStatus::InProgress | cas_types::TaskStatus::Blocked)
            }) {
                let dir = artifacts.project_root.join(&task.id);
                std::fs::create_dir_all(&dir)?;
                let path = dir.join("HANDOFF.md");
                if path.try_exists()? {
                    continue;
                }
                let mut file = tempfile::NamedTempFile::new_in(&dir)?;
                write!(file, "# Worker handoff: {}\n\n{}\n\n## Task\n{}\n\n{}\n\n## Notes\n{}\n",
                    task.id, snapshot.render_state(), task.title, task.description, task.notes)?;
                match file.persist_noclobber(&path) {
                    Ok(_) => {},
                    Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {},
                    Err(error) => return Err(error.error.into()),
                }
            }
            Ok(())
        })();
        handoffs.map_err(|error| Self::error(
            ErrorCode::INTERNAL_ERROR,
            format!("recycle_worker refused: could not save task-artifact handoff: {error}. Nothing was queued."),
        ))?;
        let request_id = queue
            .enqueue_recycle(worker_name, Some(&spec_json), factory_session.as_deref())
            .map_err(|error| {
                Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    format!("Failed to queue worker recycle: {error}"),
                )
            })?;
        let _ = crate::config::operator_policy::append_factory_session_event(
            &self.inner.cas_root,
            "worker_recycle_queued",
            &[
                ("request_id", &request_id.to_string()),
                ("worker", worker_name),
            ],
        );

        Ok(Self::success(format!(
            "Queued recycle for worker {worker_name} (request ID: {request_id}); the daemon will stop it without reclaiming its worktree and restart the same name with its recorded provider/model/effort/account recipe. Its task bindings are kept and its open work is re-delivered as a resume brief.\n- {}",
            snapshot.render_state()
        )))
    }

    /// `/standby` (cas-94a0): stop every worker of this session without losing
    /// work, then park the session. `status=resume` brings the workers that held
    /// tasks back from their queues. The marker in `factory_standby` is the whole
    /// state; the daemon reads it to keep the supervisor pane quiet.
    // gate-audit[forward]: standby refuses through shutdown_workers' own unsaved-work gate; no waiver is accepted here.
    pub(in crate::tools::service) async fn factory_standby(&self, req: FactoryRequest) -> Result<CallToolResult, McpError> {
        use crate::factory_standby as standby;
        use crate::harness_policy::is_supervisor_from_env;
        use crate::store::{open_agent_store, open_task_store};
        use cas_types::{AgentRole, AgentStatus, TaskStatus};

        // gate[G-159 shutdown]: Only the supervisor parks its session on standby
        if !is_supervisor_from_env() {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                crate::gates::tag("G-159", "standby rejected: only the supervisor may park its session"),
            ));
        }
        let ctx = mcp_fleet_context();
        let Some(session) = ctx.factory_session.clone() else {
            return Err(Self::error(
                ErrorCode::INVALID_REQUEST,
                "standby requires an active factory session (CAS_FACTORY_SESSION is not set)",
            ));
        };
        let root = &self.inner.cas_root;
        let internal = |message: String| Self::error(ErrorCode::INTERNAL_ERROR, message);
        if req.status.as_deref() == Some("resume") {
            return Ok(Self::success(self.standby_resume(&ctx, &session, Some(req)).await?));
        }
        if let Some(parked) = standby::read(root, &session) {
            return Ok(Self::success(format!(
                "Session '{session}' has been on standby since {}. Use status=resume to bring its workers back.",
                parked.since.to_rfc3339(),
            )));
        }
        let workers: Vec<cas_types::Agent> = open_agent_store(root)
            .map_err(|error| internal(format!("Failed to open agent store: {error}")))?
            .list(None)
            .map_err(|error| internal(format!("Failed to list agents: {error}")))?
            .into_iter()
            .filter(|agent| {
                agent.role == AgentRole::Worker
                    && agent.status != AgentStatus::Shutdown
                    && agent.visible_to_factory_session(Some(&session))
            })
            .collect();
        let tasks = open_task_store(root)
            .map_err(|error| internal(format!("Failed to open task store: {error}")))?
            .list(None)
            .map_err(|error| internal(format!("Failed to list tasks: {error}")))?;
        let held: Vec<standby::HeldWorker> = workers
            .iter()
            .filter_map(|worker| {
                let ids: Vec<String> = tasks
                    .iter()
                    .filter(|task| {
                        cas_types::task_assignee_matches(task.assignee.as_deref(), &worker.id, &worker.name)
                            && matches!(task.status, TaskStatus::InProgress | TaskStatus::Open | TaskStatus::Blocked)
                    })
                    .map(|task| task.id.clone())
                    .collect();
                (!ids.is_empty()).then(|| standby::HeldWorker { name: worker.name.clone(), tasks: ids, cli: worker.metadata.get("worker_cli").cloned() })
            })
            .collect();
        // Never forced: a worker with unsaved work refuses here, with its state,
        // and the session stays as it was. A clean, pushed worker may stop while
        // it holds an in-progress task: the task stays as it is and resume restores it.
        let mut shutdown = req.clone();
        shutdown.action = "shutdown_workers".into();
        shutdown.status = None;
        shutdown.force = None;
        shutdown.id = None;
        shutdown.worker_names = None;
        shutdown.count = Some(0);
        // The marker goes first: the daemon's shutdown consumer reads it to keep
        // these workers' tasks (status and assignee) instead of releasing them.
        // A refused shutdown takes it back, so a refusal changes nothing.
        let handoff = standby::current_handoff_id(root);
        standby::enter(
            root,
            &standby::Standby { session: session.clone(), since: chrono::Utc::now(), handoff: handoff.clone(), workers: held.clone() },
        )
        .map_err(|error| internal(format!("Could not write the standby marker: {error}")))?;
        let stopped = if workers.is_empty() {
            String::from("No workers were running.")
        } else {
            let result = match self.factory_shutdown_workers_in(&ctx, shutdown).await {
                Ok(result) => result,
                Err(error) => {
                    let _ = standby::clear(root, &session);
                    return Err(error);
                }
            };
            serde_json::to_value(&result)
                .ok()
                .and_then(|value| {
                    value["content"].as_array().map(|items| {
                        items.iter().filter_map(|item| item["text"].as_str()).collect::<Vec<_>>().join("\n")
                    })
                })
                .unwrap_or_default()
        };
        // The shutdowns are queued; record them now so a resume never meets a
        // worker still marked live by the time the daemon applies the request.
        if !workers.is_empty() {
            let agents = open_agent_store(root).map_err(|error| internal(format!("Failed to open agent store: {error}")))?;
            for mut worker in workers.iter().cloned() {
                worker.status = AgentStatus::Shutdown;
                agents.update(&worker).map_err(|error| internal(format!("Could not record the shutdown of {}: {error}", worker.name)))?;
            }
        }
        Ok(Self::success(format!(
            "Session '{session}' is on standby: {} worker(s) stopped, {} held task(s) kept for resume, handoff {}. The daemon now wakes this pane only for the operator and CAS lifecycle events. Post one line and go silent.\n{stopped}",
            workers.len(),
            held.iter().map(|worker| worker.tasks.len()).sum::<usize>(),
            handoff.as_deref().unwrap_or("none saved"),
        )))
    }

    /// Resume for the supervisor hook: the same body as `status=resume`, with
    /// the fleet context read from the environment.
    pub async fn standby_resume_from_env(&self, session: &str) -> Result<String, McpError> {
        self.standby_resume(&mcp_fleet_context(), session, None).await
    }

    /// Resume from standby (cas-94a0): queue one replacement per held task,
    /// including tasks saved together in legacy markers. Shared by
    /// `status=resume`, the supervisor's operator-message hook and Commander.
    pub async fn standby_resume(
        &self,
        ctx: &FleetContext,
        session: &str,
        base: Option<FactoryRequest>,
    ) -> Result<String, McpError> {
        use crate::factory_standby as standby;
        let root = &self.inner.cas_root;
        let not_parked = || format!("Session '{session}' is not on standby; nothing to resume.");
        if !standby::active(root, session) {
            return Ok(not_parked());
        }
        let internal = |error: std::io::Error| {
            Self::error(ErrorCode::INTERNAL_ERROR, format!("Could not update standby state: {error}"))
        };
        let Some(_resume_lock) = standby::try_resume_lock(root, session).map_err(internal)? else {
            return Ok(format!("Session '{session}' is already resuming."));
        };
        let Some(mut parked) = standby::read(root, session) else {
            return Ok(not_parked());
        };
        let base = match base {
            Some(base) => base,
            None => serde_json::from_value(serde_json::json!({"action": "spawn_workers"}))
                .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?,
        };
        let mut respawned = Vec::new();
        parked.workers.retain(|held| !held.tasks.is_empty());
        while let Some(held) = parked.workers.first_mut() {
            let mut spawn = base.clone();
            spawn.action = "spawn_workers".into();
            spawn.status = None;
            // A stopped worker's branch is preserved, so its name is taken: the
            // replacement is a fresh worker that inherits one held task.
            spawn.count = Some(1);
            spawn.worker_names = None;
            spawn.task_ids = Some(vec![held.tasks[0].clone()]);
            spawn.cli = held.cli.clone().or(spawn.cli);
            self.factory_spawn_workers_in(ctx, spawn).await?;
            let task_id = held.tasks.remove(0);
            respawned.push(format!("{} ({task_id})", held.name));
            // Keep only tasks still waiting if a later spawn is refused.
            if held.tasks.is_empty() {
                parked.workers.remove(0);
            }
            standby::enter(root, &parked).map_err(internal)?;
        }
        standby::clear(root, session).map_err(internal)?;
        Ok(format!(
            "Resumed session '{session}': {} worker(s) queued to respawn from their task queues{}. Reload handoff {} next.",
            respawned.len(),
            if respawned.is_empty() { String::new() } else { format!(": {}", respawned.join("; ")) },
            parked.handoff.as_deref().unwrap_or("(none was saved)"),
        ))
    }

    pub(in crate::tools::service) async fn factory_set_worker_hold(
        &self,
        req: FactoryRequest,
        held: bool,
    ) -> Result<CallToolResult, McpError> {
        self.factory_set_worker_hold_in(&mcp_fleet_context(), req, held).await
    }

    /// [`Self::factory_set_worker_hold`] with the factory context passed in rather than read
    /// from this process's environment, so the Commander hub's operator
    /// facade runs the same body (cas-9b08).
    // gate-audit[held]: selector Chooses hold versus release operation; both enforce the same supervisor authority.
    pub async fn factory_set_worker_hold_in(
        &self,
        ctx: &FleetContext,
        req: FactoryRequest,
        held: bool,
    ) -> Result<CallToolResult, McpError> {
        use crate::store::{open_agent_store, open_reminder_store};
        use cas_types::{AgentRole, AgentStatus};

        let action = if held {
            "hold_worker"
        } else {
            "release_worker"
        };
        worker_hold_role_gate(ctx.supervisor_authorized, action)
            .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;

        let factory_session = ctx.factory_session.clone().ok_or_else(|| {
            Self::error(
                ErrorCode::INVALID_REQUEST,
                format!(
                    "{action} requires an active factory session (CAS_FACTORY_SESSION is not set)"
                ),
            )
        })?;
        let worker_name = req
            .target
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| {
                Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!("{action} requires target=<worker-name>"),
                )
            })?;

        let agent_store = open_agent_store(&self.inner.cas_root).map_err(|error| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to open agent store: {error}"),
            )
        })?;
        let owned = ctx.owned_workers.clone();
        let worker = agent_store
            .list(None)
            .map_err(|error| {
                Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    format!("Failed to list workers: {error}"),
                )
            })?
            .into_iter()
            .find(|agent| {
                agent.role == AgentRole::Worker
                    && matches!(agent.status, AgentStatus::Active | AgentStatus::Idle)
                    && agent.name == worker_name
                    && agent.visible_to_factory_session(Some(&factory_session))
                    && owned
                        .as_ref()
                        .is_none_or(|workers| workers.contains(worker_name))
            });
        let Some(worker) = worker else {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                format!(
                    "Worker {worker_name:?} is not a live member of factory session {factory_session}"
                ),
            ));
        };

        let reminders = open_reminder_store(&self.inner.cas_root).map_err(|error| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to open reminder store: {error}"),
            )
        })?;
        let path = cas_sessions::session::metadata_path(&factory_session);
        cas_sessions::session_metadata::persist_session_metadata_worker_hold_at(&path, worker_name, held).map_err(|error| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to update worker hold state: {error}"),
            )
        })?;
        let updated = if held {
            reminders.suspend_pending_for_target(&worker.id)
        } else {
            reminders.resume_suspended_for_target(&worker.id)
        };
        let reminder_count = match updated {
            Ok(count) => count,
            Err(error) => {
                let rollback = cas_sessions::session_metadata::persist_session_metadata_worker_hold_at(&path, worker_name, !held)
                    .err()
                    .map(|rollback| format!("; restoring the hold state also failed: {rollback}"))
                    .unwrap_or_default();
                return Err(Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    format!("Failed to update the worker's reminders: {error}{rollback}"),
                ));
            }
        };

        let event_type = if held {
            "worker_hold_armed"
        } else {
            "worker_hold_released"
        };
        let _ = crate::config::operator_policy::append_factory_session_event(
            &self.inner.cas_root,
            event_type,
            &[
                ("worker", worker_name),
                ("factory_session", &factory_session),
            ],
        );

        let verb = if held { "Held" } else { "Released" };
        let reminder_summary = if held {
            format!(
                " Suspended {reminder_count} pending reminder(s) targeted to this worker; release_worker re-arms them."
            )
        } else {
            format!(
                " Re-armed {reminder_count} suspended reminder(s); any whose event or time came during the hold fires on the next daemon tick."
            )
        };
        Ok(Self::success(format!(
            "{verb} worker {worker_name} for factory session {factory_session}. Hold state survives a daemon restart of this session and is cleared on worker removal or session shutdown.{reminder_summary}"
        )))
    }

    pub(in crate::tools::service) async fn factory_worker_queue(&self, req: FactoryRequest) -> Result<CallToolResult, McpError> {
        let worker = req.id.as_deref().or(req.target.as_deref()).ok_or_else(|| Self::error(
            ErrorCode::INVALID_PARAMS, "worker_queue requires id=<worker>"))?;
        if req.task_ids.is_some() {
            return Err(Self::error(ErrorCode::INVALID_PARAMS,
                "Worker task queues are retired; spawn a fresh worker with task_id for each task"));
        }
        self.inner.inspect_worker_task_queue(worker).map(Self::success)
    }
}
